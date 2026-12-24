//! 连接器市场目录缓存与后台同步。
//!
//! 流程：定时拉 `GET /auth/partner/connectors` → 写目录缓存
//! （`{app_data}/connectors-marketplace/.catalog.json`）→ 规划 → 只下载
//! 「已启用（`connector-states.json` 的 `is_active()`）或 `activation=default_on`」
//! 的条目 → 按平台 `scope` 落到对应桶（`org` 共享桶 / `user` 个人桶）。
//!
//! 共享与否只看平台 `scope`：`enabled` / `default_on` 只决定**是否下载/启用**，
//! 不决定落哪个桶。`default_on` 的自动启用沿用市场安装的语义，但尊重用户显式
//! 禁用（`userDisabled`），也不自动做 OAuth / CLI 授权。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use super::market::{
    self, install_zip_bytes, RemoteCatalog, RemoteConnector, DEFAULT_ON_ACTIVATION,
    MARKET_SOURCE,
};
use super::registry::{ConnectorRegistry, ConnectorStatesFile};
use crate::env::Environment;
use crate::platform_auth::PlatformAuthManager;

/// `{app_data}` 下的连接器市场根目录（与包目录 `connectors-marketplace/connectors` 同级）。
pub const MARKETPLACE_DIR: &str = "connectors-marketplace";
/// 市场目录缓存文件名（落在 [`MARKETPLACE_DIR`] 下）。
pub const CATALOG_CACHE_FILE: &str = ".catalog.json";

/// 目录缓存根：`{app_data}/connectors-marketplace`。
pub fn catalog_cache_root() -> Result<PathBuf> {
    Ok(crate::storage::app_data_dir()?.join(MARKETPLACE_DIR))
}

/// 写目录缓存（宿主共享缓存，走 [`super::registry::marketplace_io`]）。
pub fn write_catalog_cache(catalog: &RemoteCatalog) -> Result<()> {
    let root = catalog_cache_root()?;
    let io = super::registry::marketplace_io();
    write_catalog_cache_at(io.as_ref(), &root, catalog)
}

/// 写目录缓存到指定根：先写 `.part` 再 rename，rename 失败退化为直接覆盖写。
pub fn write_catalog_cache_at(
    io: &dyn Environment,
    root: &Path,
    catalog: &RemoteCatalog,
) -> Result<()> {
    io.create_dir_all(root)
        .with_context(|| format!("创建连接器目录缓存目录失败: {}", root.display()))?;
    let path = root.join(CATALOG_CACHE_FILE);
    let body = serde_json::to_vec_pretty(catalog).context("序列化连接器目录缓存失败")?;
    let tmp = root.join(format!("{CATALOG_CACHE_FILE}.part"));
    io.write_file(&tmp, &body)
        .with_context(|| format!("写入 {} 失败", tmp.display()))?;
    if io.rename(&tmp, &path).is_err() {
        io.write_file(&path, &body)
            .with_context(|| format!("写入 {} 失败", path.display()))?;
        let _ = io.remove_file(&tmp);
    }
    Ok(())
}

/// 读目录缓存；缺失 / 解析失败返回 `None`。
pub fn read_catalog_cache() -> Option<RemoteCatalog> {
    let root = catalog_cache_root().ok()?;
    let io = super::registry::marketplace_io();
    read_catalog_cache_at(io.as_ref(), &root)
}

/// 从指定根读目录缓存；缺失 / 解析失败返回 `None`。
pub fn read_catalog_cache_at(io: &dyn Environment, root: &Path) -> Option<RemoteCatalog> {
    let raw = io.read_to_string(&root.join(CATALOG_CACHE_FILE)).ok()?;
    serde_json::from_str::<RemoteCatalog>(&raw).ok()
}

/// 是否触发下载：用户已启用（`is_active`）或平台标记 `activation=default_on`。
pub fn should_download(item: &RemoteConnector, states: &ConnectorStatesFile) -> bool {
    let active = states
        .states
        .get(&item.slug)
        .map(|s| s.is_active())
        .unwrap_or(false);
    active || item.activation.trim() == DEFAULT_ON_ACTIVATION
}

/// 本次同步计划。
#[derive(Debug, Default, Clone)]
pub struct SyncPlan {
    /// 需要下载安装（未装 / 版本哈希变化）且触发的条目。
    pub download: Vec<RemoteConnector>,
    /// 已安装且 hash 一致，跳过。
    pub unchanged: Vec<String>,
    /// 未触发（未启用且非 default_on），跳过。
    pub skipped: Vec<String>,
}

/// 本次同步结果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// 本次成功安装 / 升级的 slug。
    pub installed: Vec<String>,
    /// 已是最新，跳过。
    pub unchanged: Vec<String>,
    /// 未触发，跳过。
    pub skipped: Vec<String>,
    /// `default_on` 且当前未生效启用（也未被用户禁用）的 slug，调用方负责写状态并同步会话。
    pub enable: Vec<String>,
    /// (slug, 原因)：安装失败。
    pub failed: Vec<(String, String)>,
}

/// 纯规划：对比远端目录与当前用户的已安装包，决定下载哪些。不碰网络、不写盘。
pub fn plan(
    catalog: &RemoteCatalog,
    states: &ConnectorStatesFile,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
) -> SyncPlan {
    let mut out = SyncPlan::default();
    for item in &catalog.connectors {
        let slug = item.slug.trim();
        if slug.is_empty() {
            continue;
        }
        let existing = registry.get_for(env, slug);
        if let Some(meta) = existing
            .as_ref()
            .and_then(|_| market::installed_meta(env, registry, slug))
        {
            if meta.source == MARKET_SOURCE
                && !item.hash.is_empty()
                && meta.hash == item.hash
            {
                out.unchanged.push(slug.to_string());
                continue;
            }
        }
        if !should_download(item, states) {
            out.skipped.push(slug.to_string());
            continue;
        }
        out.download.push(item.clone());
    }
    out
}

/// 应用计划：把已下载的字节按 `item.scope` 安装到对应桶（org 共享 / user 个人）。
pub fn apply(
    plan: &SyncPlan,
    packages: &HashMap<String, Vec<u8>>,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
) -> SyncReport {
    let mut report = SyncReport {
        unchanged: plan.unchanged.clone(),
        skipped: plan.skipped.clone(),
        ..Default::default()
    };
    for item in &plan.download {
        let Some(bytes) = packages.get(&item.slug) else {
            report
                .failed
                .push((item.slug.clone(), "未下载到连接器包".to_string()));
            continue;
        };
        match install_zip_bytes(bytes, item, env, registry) {
            Ok(_) => report.installed.push(item.slug.clone()),
            Err(err) => report
                .failed
                .push((item.slug.clone(), format!("{err:#}"))),
        }
    }
    report
}

/// `default_on` 且已安装、当前未生效启用、且未被用户显式禁用的连接器。
///
/// 用户禁用（`userDisabled`）优先：后台同步不会把用户关掉的连接器再打开。
pub fn enable_targets(
    catalog: &RemoteCatalog,
    states: &ConnectorStatesFile,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
) -> Vec<String> {
    let mut out = Vec::new();
    for item in &catalog.connectors {
        let slug = item.slug.trim();
        if slug.is_empty() || item.activation.trim() != DEFAULT_ON_ACTIVATION {
            continue;
        }
        if registry.get_for(env, slug).is_none() {
            continue;
        }
        let state = states.states.get(slug);
        let user_disabled = state.map(|s| s.user_disabled).unwrap_or(false);
        let active = state.map(|s| s.is_active()).unwrap_or(false);
        if !user_disabled && !active {
            out.push(slug.to_string());
        }
    }
    out
}

/// 同步一次：拉目录 → 写缓存 → 规划 → 下载 → 按 scope 安装。
pub async fn sync(
    auth: &PlatformAuthManager,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
    states: &ConnectorStatesFile,
) -> Result<SyncReport> {
    let root = catalog_cache_root()?;
    sync_to(auth, env, registry, states, Some(&root)).await
}

/// 同步一次（可指定缓存根；`None` 不写缓存，便于测试）。
pub(crate) async fn sync_to(
    auth: &PlatformAuthManager,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
    states: &ConnectorStatesFile,
    cache_root: Option<&Path>,
) -> Result<SyncReport> {
    let catalog = market::fetch_catalog(auth).await?;
    if let Some(root) = cache_root {
        let io = super::registry::marketplace_io();
        if let Err(err) = write_catalog_cache_at(io.as_ref(), root, &catalog) {
            log::warn!("connector sync: 写目录缓存失败: {err:#}");
        }
    }
    sync_catalog(auth, &catalog, env, registry, states).await
}

/// 用给定目录同步（不再拉目录）。
pub(crate) async fn sync_catalog(
    auth: &PlatformAuthManager,
    catalog: &RemoteCatalog,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
    states: &ConnectorStatesFile,
) -> Result<SyncReport> {
    let plan = plan(catalog, states, env, registry);
    let mut packages: HashMap<String, Vec<u8>> = HashMap::new();
    for item in &plan.download {
        match market::download_bytes(auth, item).await {
            Ok(bytes) => {
                packages.insert(item.slug.clone(), bytes);
            }
            Err(err) => log::warn!("connector sync: {} 下载失败: {err:#}", item.slug),
        }
    }
    let mut report = apply(&plan, &packages, env, registry);
    report.enable = enable_targets(catalog, states, env, registry);
    if !report.installed.is_empty() || !report.failed.is_empty() {
        log::info!(
            "connector sync: +{} failed {} skipped {}",
            report.installed.len(),
            report.failed.len(),
            report.skipped.len()
        );
    }
    Ok(report)
}

/// 同步真失败（网络 / 解析 / 5xx）后的重试间隔（与技能/插件后台同步同一节奏）。
const SYNC_RETRY_FAILED: Duration = Duration::from_secs(120);

/// 正常（同步成功）时的周期。
const SYNC_INTERVAL_OK: Duration = Duration::from_secs(6 * 3600);

/// 未登录时的退避阶梯（2 → 5 → 10 分钟封顶）。
const LOGIN_REQUIRED_BACKOFF: [Duration; 3] = [
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(10 * 60),
];

/// 下一轮等多久：真失败 > 未登录 > 正常。
fn next_sync_delay(failed: bool, login_required_streak: usize) -> Duration {
    if failed {
        return SYNC_RETRY_FAILED;
    }
    if login_required_streak == 0 {
        return SYNC_INTERVAL_OK;
    }
    let step = (login_required_streak - 1).min(LOGIN_REQUIRED_BACKOFF.len() - 1);
    LOGIN_REQUIRED_BACKOFF[step]
}

/// 启动后台同步：首次延迟 15s，之后按 [`next_sync_delay`] 节奏。
///
/// 与技能 / 插件后台同步同一节奏；只在目录有新增 / 升级 / 需要启用时才会
/// 触发会话重建（由 `AppState::connector_sync_once` 按需处理）。
pub fn start_background_loop(state: Arc<crate::chat_service::AppState>) {
    if !crate::platform_endpoints::control_plane_bound() {
        log::debug!("connector sync: control plane not bound, skip sync loop");
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let mut login_required_streak: usize = 0;
        loop {
            let mut failed = false;
            let mut login_required = false;
            match state.connector_sync_once().await {
                Ok(report) => {
                    for (slug, reason) in &report.failed {
                        log::warn!("connector sync: {slug} 未处理: {reason}");
                    }
                }
                Err(err) if crate::platform_auth::PlatformLoginRequired::matches(&err) => {
                    login_required = true;
                }
                Err(err) => {
                    failed = true;
                    log::warn!("connector sync failed: {err:#}");
                }
            }
            if login_required {
                crate::log_once::log_when_changed(
                    crate::log_once::CHANNEL_CONNECTOR_SYNC,
                    "connector sync: 需要登录平台，暂不同步（未登录时按 2 → 5 → 10 分钟退避，登录后自动恢复）"
                        .to_string(),
                );
            }
            if failed {
                login_required_streak = 0;
            } else if login_required {
                login_required_streak += 1;
            } else {
                login_required_streak = 0;
            }
            tokio::time::sleep(next_sync_delay(failed, login_required_streak)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use crate::connectors::registry::{
        org_packages_dir, user_packages_dir, ConnectorState,
    };
    use std::io::Write as _;

    fn build_zip() -> Vec<u8> {
        let mut buffer = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("mcp.json", options).expect("start");
            writer
                .write_all(
                    br#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.test/mcp"}}}"#,
                )
                .expect("write");
            writer.finish().expect("finish");
        }
        buffer
    }

    fn remote(slug: &str, hash: &str, activation: &str, scope: &str) -> RemoteConnector {
        RemoteConnector {
            slug: slug.to_string(),
            name: format!("{slug} 名称"),
            description: String::new(),
            version: "1.0.0".to_string(),
            hash: hash.to_string(),
            size_bytes: 10,
            activation: activation.to_string(),
            url: format!("/auth/partner/connectors/{slug}/1.0.0/download"),
            scope: scope.to_string(),
        }
    }

    fn catalog_of(items: Vec<RemoteConnector>) -> RemoteCatalog {
        RemoteCatalog {
            connectors: items,
            catalog_hash: "cat-1".into(),
        }
    }

    fn test_env(home: &Path) -> Arc<dyn Environment> {
        Arc::new(crate::env::LocalEnv::with_roots(
            home.join("workspace"),
            home.join(".pointer/skills"),
            home,
        ))
    }

    fn states_with(entries: &[(&str, bool, bool)]) -> ConnectorStatesFile {
        let mut file = ConnectorStatesFile::default();
        for (id, enabled, user_disabled) in entries {
            file.states.insert(
                (*id).to_string(),
                ConnectorState {
                    enabled: *enabled,
                    user_disabled: *user_disabled,
                    ..Default::default()
                },
            );
        }
        file
    }

    #[test]
    fn catalog_cache_round_trips_and_tolerates_missing_or_corrupt() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace");
        let env = test_env(&temp.path().join("home"));
        assert!(read_catalog_cache_at(env.as_ref(), &root).is_none());

        let catalog = catalog_of(vec![remote("demo", "h1", "optional", "org")]);
        write_catalog_cache_at(env.as_ref(), &root, &catalog).unwrap();
        assert!(env.exists(&root.join(CATALOG_CACHE_FILE)));
        let loaded = read_catalog_cache_at(env.as_ref(), &root).expect("cache");
        assert_eq!(loaded.catalog_hash, "cat-1");
        assert_eq!(loaded.connectors.len(), 1);
        assert_eq!(loaded.connectors[0].slug, "demo");
        assert_eq!(loaded.connectors[0].scope, "org");

        // 覆盖写
        let catalog2 = catalog_of(vec![remote("demo2", "h2", "default_on", "user")]);
        write_catalog_cache_at(env.as_ref(), &root, &catalog2).unwrap();
        let loaded = read_catalog_cache_at(env.as_ref(), &root).expect("cache2");
        assert_eq!(loaded.connectors[0].slug, "demo2");

        // 损坏缓存按缺失处理
        std::fs::write(root.join(CATALOG_CACHE_FILE), "{not json").unwrap();
        assert!(read_catalog_cache_at(env.as_ref(), &root).is_none());
    }

    #[test]
    fn plan_downloads_only_enabled_or_default_on() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();
        let catalog = catalog_of(vec![
            remote("enabled-demo", "h1", "optional", "org"),
            remote("default-demo", "h2", "default_on", "org"),
            remote("optional-demo", "h3", "optional", "user"),
            remote("disabled-demo", "h4", "optional", "user"),
        ]);
        let states = states_with(&[
            ("enabled-demo", true, false),
            ("disabled-demo", true, true),
        ]);
        let plan = plan(&catalog, &states, env.as_ref(), &registry);
        let mut slugs: Vec<&str> = plan.download.iter().map(|i| i.slug.as_str()).collect();
        slugs.sort_unstable();
        assert_eq!(slugs, vec!["default-demo", "enabled-demo"]);
        let mut skipped = plan.skipped.clone();
        skipped.sort();
        assert_eq!(skipped, vec!["disabled-demo", "optional-demo"]);
        assert!(plan.unchanged.is_empty());
    }

    #[test]
    fn plan_marks_same_hash_unchanged_and_redownloads_changed_hash() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();
        let states = states_with(&[("enabled-demo", true, false)]);

        let first = catalog_of(vec![remote("enabled-demo", "h1", "optional", "org")]);
        let plan1 = plan(&first, &states, env.as_ref(), &registry);
        assert_eq!(plan1.download.len(), 1);
        let mut packages = HashMap::new();
        packages.insert("enabled-demo".to_string(), build_zip());
        let report = apply(&plan1, &packages, env.as_ref(), &registry);
        assert_eq!(report.installed, vec!["enabled-demo"]);

        let plan2 = plan(&first, &states, env.as_ref(), &registry);
        assert!(plan2.download.is_empty());
        assert_eq!(plan2.unchanged, vec!["enabled-demo"]);

        let upgraded = catalog_of(vec![remote("enabled-demo", "h2", "optional", "org")]);
        let plan3 = plan(&upgraded, &states, env.as_ref(), &registry);
        assert_eq!(plan3.download.len(), 1);
        assert_eq!(plan3.download[0].hash, "h2");
    }

    #[test]
    fn apply_routes_scope_to_org_or_user_bucket() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();
        let states = states_with(&[]);
        let catalog = catalog_of(vec![
            remote("org-demo", "h-org", "default_on", "org"),
            remote("user-demo", "h-user", "default_on", "user"),
            remote("legacy-demo", "h-legacy", "default_on", ""),
        ]);
        let plan = plan(&catalog, &states, env.as_ref(), &registry);
        assert_eq!(plan.download.len(), 3);
        let mut packages = HashMap::new();
        for slug in ["org-demo", "user-demo", "legacy-demo"] {
            packages.insert(slug.to_string(), build_zip());
        }
        let report = apply(&plan, &packages, env.as_ref(), &registry);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.installed.len(), 3);

        let org_bucket = org_packages_dir(env.as_ref());
        let user_bucket = user_packages_dir(env.as_ref());
        assert!(env.exists(&org_bucket.join("org-demo/mcp.json")));
        assert!(!env.exists(&user_bucket.join("org-demo")));
        assert!(env.exists(&user_bucket.join("user-demo/mcp.json")));
        assert!(!env.exists(&org_bucket.join("user-demo")));
        // 缺失 scope 按 org。
        assert!(env.exists(&org_bucket.join("legacy-demo/mcp.json")));
        assert!(!env.exists(&user_bucket.join("legacy-demo")));

        // default_on 且未启用 → 进入启用名单
        let mut enable = enable_targets(&catalog, &states, env.as_ref(), &registry);
        enable.sort();
        assert_eq!(enable, vec!["legacy-demo", "org-demo", "user-demo"]);
    }

    #[test]
    fn enable_targets_respects_user_disabled_and_active_state() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();
        let states = states_with(&[]);
        let catalog = catalog_of(vec![
            remote("default-demo", "h1", "default_on", "org"),
            remote("user-off-demo", "h2", "default_on", "org"),
            remote("optional-demo", "h3", "optional", "org"),
        ]);
        let plan = plan(&catalog, &states, env.as_ref(), &registry);
        let mut packages = HashMap::new();
        for item in &plan.download {
            packages.insert(item.slug.clone(), build_zip());
        }
        apply(&plan, &packages, env.as_ref(), &registry);

        let states = states_with(&[
            ("user-off-demo", false, true),
            ("default-demo", true, false),
        ]);
        // 目录里多出一个未安装的 default_on 条目：不该进入启用名单。
        let mut with_missing = catalog.clone();
        with_missing
            .connectors
            .push(remote("missing-demo", "h4", "default_on", "org"));
        let enable = enable_targets(&with_missing, &states, env.as_ref(), &registry);
        assert!(
            enable.is_empty(),
            "已启用 / 用户禁用 / 未安装都不该再启用: {enable:?}"
        );
    }

    #[test]
    fn apply_reports_missing_download_as_failed() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();
        let states = states_with(&[("demo", true, false)]);
        let catalog = catalog_of(vec![remote("demo", "h1", "optional", "org")]);
        let plan = plan(&catalog, &states, env.as_ref(), &registry);
        let report = apply(&plan, &HashMap::new(), env.as_ref(), &registry);
        assert!(report.installed.is_empty());
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "demo");
        assert!(report.failed[0].1.contains("未下载"));
    }

    #[test]
    fn sync_delay_backs_off_on_failure_and_login_required() {
        // 真失败：保持 120s 快重试。
        assert_eq!(next_sync_delay(true, 0), Duration::from_secs(120));
        assert_eq!(next_sync_delay(true, 3), Duration::from_secs(120));

        // 未登录：2 → 5 → 10 分钟封顶。
        assert_eq!(next_sync_delay(false, 1), Duration::from_secs(2 * 60));
        assert_eq!(next_sync_delay(false, 2), Duration::from_secs(5 * 60));
        assert_eq!(next_sync_delay(false, 3), Duration::from_secs(10 * 60));
        assert_eq!(next_sync_delay(false, 99), Duration::from_secs(10 * 60));

        // 成功：6 小时。
        assert_eq!(next_sync_delay(false, 0), Duration::from_secs(6 * 3600));
    }

    #[tokio::test]
    async fn sync_to_fetches_catalog_writes_cache_and_installs_by_scope() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let temp = tempfile::tempdir().unwrap();
        let cache_root = temp.path().join("connectors-marketplace");
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();
        let zip = build_zip();

        Mock::given(method("GET"))
            .and(path("/auth/partner/connectors"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "connectors": [
                    {
                        "slug": "org-demo",
                        "name": "企业连接器",
                        "version": "1.0.0",
                        "hash": "hash-org",
                        "activation": "default_on",
                        "scope": "org",
                        "url": "/auth/partner/connectors/org-demo/1.0.0/download"
                    },
                    {
                        "slug": "user-demo",
                        "name": "个人连接器",
                        "version": "1.0.0",
                        "hash": "hash-user",
                        "activation": "optional",
                        "scope": "user",
                        "url": "/auth/partner/connectors/user-demo/1.0.0/download"
                    }
                ],
                "catalogHash": "cat-live"
            })))
            .mount(&server)
            .await;
        for slug in ["org-demo", "user-demo"] {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/auth/partner/connectors/{slug}/1.0.0/download"
                )))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(zip.clone()))
                .mount(&server)
                .await;
        }

        let auth = PlatformAuthManager::new();
        auth.set_session(crate::platform_auth::PlatformSession {
            access_token: "test-token".into(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: crate::platform_auth::PlatformUserSummary {
                id: "tester".into(),
                nickname: Some("tester".into()),
                is_platform_admin: false,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        auth.set_request_base_for_test(server.uri());

        let states = states_with(&[]);
        let report = sync_to(
            &auth,
            env.as_ref(),
            &registry,
            &states,
            Some(&cache_root),
        )
        .await
        .unwrap();

        // 目录缓存已写
        let cached = read_catalog_cache_at(env.as_ref(), &cache_root).expect("cache");
        assert_eq!(cached.catalog_hash, "cat-live");
        assert_eq!(cached.connectors.len(), 2);

        // 只下载 default_on；optional 未启用跳过
        assert_eq!(report.installed, vec!["org-demo"]);
        assert_eq!(report.skipped, vec!["user-demo"]);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.enable, vec!["org-demo"]);

        let org_bucket = org_packages_dir(env.as_ref());
        let user_bucket = user_packages_dir(env.as_ref());
        assert!(env.exists(&org_bucket.join("org-demo/mcp.json")));
        assert!(!env.exists(&user_bucket.join("org-demo")));
        assert!(!env.exists(&user_bucket.join("user-demo")));
    }
}
