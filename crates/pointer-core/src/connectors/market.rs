//! 连接器市场：拉取远端目录、下载安装远端 zip、导入本地目录包。
//!
//! 包落盘位置与 [`super::registry`] 的双桶一致：
//! - 市场目录条目带 `scope`：`user` → 个人桶，缺失 / `org` → 企业共享桶；
//! - 本地导入固定写个人桶。
//!
//! 安装/导入都会写 `connector.json`（[`super::manifest::ConnectorMeta`]）并重扫当前用户的双桶：
//! - 远端包：`source = "market"`，按 catalog 的 `hash` 判断是否同版本；
//! - 本地包：`source = "local"`，目录名作连接器 id，目标已存在一律拒绝覆盖。

use super::manifest::{
    self, ConnectorMeta, CLI_CONFIG_FILE, CONNECTOR_META_FILE, MCP_CONFIG_FILE,
};
use super::registry::{ConnectorRegistry, ConnectorScope, ConnectorStatesFile};
use crate::env::Environment;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// 市场安装来源标记。
pub const MARKET_SOURCE: &str = "market";
/// 本地导入来源标记。
pub const LOCAL_SOURCE: &str = "local";
/// 安装后自动启用。
pub const DEFAULT_ON_ACTIVATION: &str = "default_on";
/// 只落盘不启用。
pub const OPTIONAL_ACTIVATION: &str = "optional";

/// zip 文件上限（与插件导入一致：50MB）。
const MAX_ZIP_BYTES: usize = 50 * 1024 * 1024;
/// 单个 zip 条目解压后上限。
const MAX_ENTRY_SIZE: u64 = 20 * 1024 * 1024;
/// 整个 zip 解压后总大小上限（防 zip bomb）。
const MAX_TOTAL_SIZE: u64 = 200 * 1024 * 1024;

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// `GET /auth/partner/connectors` 的响应。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCatalog {
    #[serde(default)]
    pub connectors: Vec<RemoteConnector>,
    #[serde(default)]
    pub catalog_hash: String,
}

/// 市场目录里的单个连接器。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConnector {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub activation: String,
    #[serde(default)]
    pub url: String,
    /// `org` / `user`；缺失按 `org`（兼容旧目录）。
    #[serde(default)]
    pub scope: String,
    /// 市场头像地址（相对控制面，或绝对 URL）；空串表示该连接器没有头像。
    #[serde(default)]
    pub avatar_url: String,
}

/// 市场目录视图（`GET /api/connectors/market`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorMarketCatalog {
    pub connectors: Vec<ConnectorMarketItem>,
    pub catalog_hash: String,
}

/// 市场条目 + 当前用户的安装/启用状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorMarketItem {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub hash: String,
    pub size_bytes: u64,
    pub activation: String,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub installed_hash: Option<String>,
    pub enabled: bool,
    /// 市场头像地址（透传目录里的 `avatarUrl`）；空串表示没有头像。
    #[serde(default)]
    pub avatar_url: String,
}

/// 把远端目录与本地注册表/用户状态合并成前端可展示的目录。
pub fn build_catalog(
    env: &dyn Environment,
    remote: &RemoteCatalog,
    registry: &ConnectorRegistry,
    states: &ConnectorStatesFile,
) -> ConnectorMarketCatalog {
    let connectors = remote
        .connectors
        .iter()
        .map(|item| {
            let pkg = registry.get_for(env, &item.slug);
            let installed = pkg.is_some();
            let installed_version = pkg
                .as_ref()
                .map(|p| p.version.trim().to_string())
                .filter(|v| !v.is_empty());
            let installed_hash = pkg
                .as_ref()
                .map(|p| p.hash.trim().to_string())
                .filter(|h| !h.is_empty());
            let enabled = installed
                && states
                    .states
                    .get(&item.slug)
                    .map(|s| s.is_active())
                    .unwrap_or(false);
            ConnectorMarketItem {
                slug: item.slug.clone(),
                name: item.name.clone(),
                description: item.description.clone(),
                version: item.version.clone(),
                hash: item.hash.clone(),
                size_bytes: item.size_bytes,
                activation: item.activation.clone(),
                installed,
                installed_version,
                installed_hash,
                enabled,
                avatar_url: item.avatar_url.clone(),
            }
        })
        .collect();
    ConnectorMarketCatalog {
        connectors,
        catalog_hash: remote.catalog_hash.clone(),
    }
}

/// 拉取连接器市场目录（`GET {api_base}/auth/partner/connectors`）。
pub async fn fetch_catalog(
    auth: &crate::platform_auth::PlatformAuthManager,
) -> Result<RemoteCatalog> {
    let url = format!(
        "{}/auth/partner/connectors",
        auth.request_base().trim_end_matches('/')
    );
    let resp = auth
        .with_token_retry(|token| {
            let url = url.clone();
            async move {
                reqwest::Client::new()
                    .get(&url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .context("拉取连接器市场目录失败")
            }
        })
        .await?;
    if !resp.status().is_success() {
        return Err(anyhow!("拉取连接器市场目录失败：HTTP {}", resp.status()));
    }
    resp.json::<RemoteCatalog>()
        .await
        .context("解析连接器市场目录失败")
}

fn download_url(base: &str, item: &RemoteConnector) -> String {
    if item.url.starts_with("http://") || item.url.starts_with("https://") {
        return item.url.clone();
    }
    let base = base.trim_end_matches('/');
    if !item.url.trim().is_empty() {
        let path = item.url.trim();
        if path.starts_with('/') {
            return format!("{base}{path}");
        }
        return format!("{base}/{path}");
    }
    format!(
        "{base}/auth/partner/connectors/{}/{}/download",
        item.slug, item.version
    )
}

pub(crate) async fn download_bytes(
    auth: &crate::platform_auth::PlatformAuthManager,
    item: &RemoteConnector,
) -> Result<Vec<u8>> {
    let url = download_url(&auth.request_base(), item);
    let resp = auth
        .with_token_retry(|token| {
            let url = url.clone();
            async move {
                reqwest::Client::new()
                    .get(&url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .context("下载连接器包失败")
            }
        })
        .await?;
    if !resp.status().is_success() {
        return Err(anyhow!("下载连接器包失败：HTTP {}", resp.status()));
    }
    Ok(resp.bytes().await?.to_vec())
}

/// 市场头像缓存根：`{app_data}/connectors-marketplace/avatars`。
fn market_avatar_root() -> Result<PathBuf> {
    Ok(crate::storage::app_data_dir()?
        .join(super::sync::MARKETPLACE_DIR)
        .join("avatars"))
}

/// 市场连接器头像：读目录缓存（缺失时拉一次远端目录）→ 取该 slug 的 `avatarUrl` →
/// 带 Bearer 拉取并缓存到 `{app_data}/connectors-marketplace/avatars/<slug>/<version>.<ext>`。
///
/// 拉取 / 缓存逻辑与技能、插件共用 [`crate::marketplace_avatar::cached_avatar_path`]。
/// - 目录里没有该 slug，或条目没有 `avatarUrl` → `Ok(None)`（前端回退首字占位）。
/// - 拉取失败 / 404 → `Ok(None)`，不写负缓存（下次调用会重试）。
pub async fn connector_market_avatar_path(
    auth: &crate::platform_auth::PlatformAuthManager,
    slug: &str,
) -> Result<Option<PathBuf>> {
    if validate_id(slug).is_err() {
        return Ok(None);
    }
    let catalog = match super::sync::read_catalog_cache() {
        Some(catalog) => catalog,
        None => {
            let catalog = fetch_catalog(auth).await?;
            if let Err(err) = super::sync::write_catalog_cache(&catalog) {
                log::warn!("写入连接器市场目录缓存失败: {err:#}");
            }
            catalog
        }
    };
    let Some(item) = catalog.connectors.iter().find(|c| c.slug == slug) else {
        return Ok(None);
    };
    if item.avatar_url.trim().is_empty() {
        return Ok(None);
    }
    crate::marketplace_avatar::cached_avatar_path(
        auth,
        &market_avatar_root()?,
        crate::marketplace_avatar::RemoteAvatar {
            slug: &item.slug,
            version: &item.version,
            avatar_url: &item.avatar_url,
        },
    )
    .await
}

/// 从市场安装一个连接器：拉目录 → 找到 slug → 下载 zip → 落盘 + 写元数据 + 重扫。
///
/// 已安装且同为市场来源、hash 一致时直接返回现有元数据（不重复下载）。
pub async fn install_remote(
    auth: &crate::platform_auth::PlatformAuthManager,
    slug: &str,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
) -> Result<ConnectorMeta> {
    let catalog = fetch_catalog(auth).await?;
    let item = catalog
        .connectors
        .iter()
        .find(|c| c.slug == slug)
        .ok_or_else(|| anyhow!("连接器市场中没有 `{slug}`"))?;
    if let Some(existing) = installed_meta(env, registry, slug) {
        if existing.source == MARKET_SOURCE && !item.hash.is_empty() && existing.hash == item.hash
        {
            registry.scan_for(env)?;
            return Ok(existing);
        }
    }
    let bytes = download_bytes(auth, item).await?;
    install_zip_bytes(&bytes, item, env, registry)
}

/// 安装目标：覆盖目录模式（测试 / 配置）走宿主 IO；否则按 `scope` 落当前环境的包桶。
fn install_target(
    env: &dyn Environment,
    registry: &ConnectorRegistry,
    scope: ConnectorScope,
) -> (Option<Arc<dyn Environment>>, PathBuf) {
    match registry.packages_dir() {
        Some(dir) => (Some(crate::connectors::registry::marketplace_io()), dir),
        None => (None, super::registry::packages_dir_for(env, scope)),
    }
}

/// 从已下载的 zip 字节安装市场连接器（纯函数，便于单测）。
///
/// `scope == User` 落个人桶，否则落企业共享桶（缺失 scope 默认 org）。
pub fn install_zip_bytes(
    bytes: &[u8],
    item: &RemoteConnector,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
) -> Result<ConnectorMeta> {
    validate_id(&item.slug)?;
    let scope = ConnectorScope::parse(&item.scope);
    let (override_io, packages_dir) = install_target(env, registry, scope);
    let io: &dyn Environment = override_io.as_deref().unwrap_or(env);
    io.create_dir_all(&packages_dir)
        .with_context(|| format!("创建连接器包目录失败: {}", packages_dir.display()))?;
    let target = packages_dir.join(&item.slug);
    if io.exists(&target) {
        match manifest::load_connector_meta(io, &target) {
            Some(meta) if meta.source == MARKET_SOURCE => {
                if !item.hash.is_empty() && meta.hash == item.hash {
                    // 同 hash 幂等：不重复解压。
                    registry.scan_for(env)?;
                    return Ok(meta);
                }
            }
            _ => {
                return Err(anyhow!(
                    "连接器 {} 已存在且不是市场安装，拒绝覆盖",
                    item.slug
                ))
            }
        }
    }
    if bytes.len() > MAX_ZIP_BYTES {
        return Err(anyhow!(
            "连接器包过大（{} 字节），最大支持 50MB",
            bytes.len()
        ));
    }
    let staging = staging_dir(&packages_dir, &item.slug);
    let outcome = (|| -> Result<ConnectorMeta> {
        extract_zip(io, bytes, &staging)?;
        if !io.exists(&staging.join(MCP_CONFIG_FILE)) && !io.exists(&staging.join(CLI_CONFIG_FILE)) {
            return Err(anyhow!(
                "连接器包根目录缺少 {MCP_CONFIG_FILE} 或 {CLI_CONFIG_FILE}"
            ));
        }
        let pkg = manifest::load_package(io, &staging, &item.slug, None)?;
        let meta = ConnectorMeta {
            id: item.slug.clone(),
            name: pick_text(&item.name).unwrap_or_else(|| pkg.name.clone()),
            description: pick_text(&item.description).unwrap_or_else(|| pkg.description.clone()),
            version: item.version.clone(),
            hash: item.hash.clone(),
            activation: pick_text(&item.activation)
                .unwrap_or_else(|| OPTIONAL_ACTIVATION.to_string()),
            source: MARKET_SOURCE.to_string(),
            auth_mode: None,
        };
        write_connector_meta(io, &staging, &meta)?;
        if io.exists(&target) {
            io.remove_dir_all(&target)
                .with_context(|| format!("移除旧连接器包失败: {}", target.display()))?;
        }
        io.rename(&staging, &target)
            .with_context(|| format!("安装连接器包失败: {}", target.display()))?;
        Ok(meta)
    })();
    let meta = match outcome {
        Ok(meta) => meta,
        Err(err) => {
            let _ = io.remove_dir_all(&staging);
            return Err(err);
        }
    };
    registry.scan_for(env)?;
    Ok(meta)
}

/// 导入本地目录连接器：目录名作 id，复制到个人桶并写 `connector.json`（source=local）。
///
/// 目标已存在一律拒绝（不覆盖本地包）；成功后重扫当前用户的双桶。
/// 源目录来自宿主文件选择器（可能在用户 home 之外），走 `marketplace_io()` 读取。
pub fn import_local_dir(
    src: &Path,
    env: &dyn Environment,
    registry: &ConnectorRegistry,
) -> Result<ConnectorMeta> {
    let src_io = crate::connectors::registry::marketplace_io();
    let src = src_io
        .canonicalize(src)
        .with_context(|| format!("连接器目录不存在: {}", src.display()))?;
    if !src_io.metadata(&src).map(|m| m.is_dir).unwrap_or(false) {
        return Err(anyhow!("不是目录: {}", src.display()));
    }
    let id = src
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("无法从目录名确定连接器 id: {}", src.display()))?
        .to_string();
    validate_id(&id)?;
    if !src_io.exists(&src.join(MCP_CONFIG_FILE)) && !src_io.exists(&src.join(CLI_CONFIG_FILE)) {
        return Err(anyhow!(
            "连接器目录 {id} 缺少 {MCP_CONFIG_FILE} 或 {CLI_CONFIG_FILE}"
        ));
    }
    let pkg = manifest::load_package(src_io.as_ref(), &src, &id, None)?;
    // 本地导入固定写个人桶（覆盖目录模式仍写覆盖目录）。
    let (override_io, packages_dir) = install_target(env, registry, ConnectorScope::User);
    let dst_io: &dyn Environment = override_io.as_deref().unwrap_or(env);
    dst_io
        .create_dir_all(&packages_dir)
        .with_context(|| format!("创建连接器包目录失败: {}", packages_dir.display()))?;
    let target = packages_dir.join(&id);
    if dst_io.exists(&target) {
        return Err(anyhow!("连接器 {id} 已存在，拒绝覆盖"));
    }
    let existing_meta = manifest::load_connector_meta(src_io.as_ref(), &src);
    let meta = ConnectorMeta {
        id: id.clone(),
        name: existing_meta
            .as_ref()
            .and_then(|m| pick_text(&m.name))
            .unwrap_or_else(|| pkg.name.clone()),
        description: existing_meta
            .as_ref()
            .and_then(|m| pick_text(&m.description))
            .unwrap_or_else(|| pkg.description.clone()),
        version: existing_meta
            .as_ref()
            .map(|m| m.version.clone())
            .unwrap_or_default(),
        hash: existing_meta
            .as_ref()
            .map(|m| m.hash.clone())
            .unwrap_or_default(),
        activation: existing_meta
            .as_ref()
            .and_then(|m| pick_text(&m.activation))
            .unwrap_or_else(|| OPTIONAL_ACTIVATION.to_string()),
        source: LOCAL_SOURCE.to_string(),
        auth_mode: existing_meta.as_ref().and_then(|m| m.auth_mode.clone()),
    };
    let outcome = (|| -> Result<()> {
        copy_dir_recursive(src_io.as_ref(), dst_io, &src, &target)?;
        import_sibling_icon_avatar(src_io.as_ref(), dst_io, &src, &id, &target)?;
        write_connector_meta(dst_io, &target, &meta)?;
        Ok(())
    })();
    if let Err(err) = outcome {
        let _ = dst_io.remove_dir_all(&target);
        return Err(err);
    }
    registry.scan_for(env)?;
    Ok(meta)
}

/// 读取已安装包的 `connector.json`。
pub fn installed_meta(
    env: &dyn Environment,
    registry: &ConnectorRegistry,
    id: &str,
) -> Option<ConnectorMeta> {
    let pkg = registry.get_for(env, id)?;
    let override_io = registry
        .packages_dir()
        .map(|_| crate::connectors::registry::marketplace_io());
    let io: &dyn Environment = override_io.as_deref().unwrap_or(env);
    manifest::load_connector_meta(io, &pkg.dir)
}

/// 写 `connector.json`（覆盖）。
pub fn write_connector_meta(
    io: &dyn crate::env::Environment,
    dir: &Path,
    meta: &ConnectorMeta,
) -> Result<()> {
    let path = dir.join(CONNECTOR_META_FILE);
    let json = serde_json::to_string_pretty(meta).context("序列化 connector.json 失败")?;
    io.write_file(&path, json.as_bytes())
        .with_context(|| format!("写入 {} 失败", path.display()))?;
    Ok(())
}

fn pick_text(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn validate_id(id: &str) -> Result<()> {
    let t = id.trim();
    if t.is_empty()
        || t == "."
        || t == ".."
        || t.contains(['/', '\\'])
        || t.contains("..")
        || t.starts_with('.')
    {
        return Err(anyhow!("非法连接器 id: `{id}`"));
    }
    Ok(())
}

fn staging_dir(packages_dir: &Path, id: &str) -> PathBuf {
    packages_dir.join(format!(
        ".install-{id}-{}-{}",
        std::process::id(),
        STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// zip 条目路径归一化：拒绝绝对路径与 `..` 逃逸；返回相对路径。
fn normalize_zip_entry_path(name: &str) -> Option<PathBuf> {
    let raw = name.replace('\\', "/");
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\0') {
        return None;
    }
    // 盘符路径（如 C:/...）也算绝对路径。
    if raw.as_bytes().get(1) == Some(&b':') {
        return None;
    }
    if raw.split('/').any(|p| p == "..") {
        return None;
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

/// 解压到 `dest`：拒绝绝对路径 / `..` / 超大条目。
fn extract_zip(io: &dyn crate::env::Environment, bytes: &[u8], dest: &Path) -> Result<()> {
    use std::io::{Cursor, Read as _};
    let mut archive =
        zip::ZipArchive::new(Cursor::new(bytes)).context("无法读取连接器 zip 文件")?;
    io.create_dir_all(dest)
        .with_context(|| format!("创建连接器暂存目录失败: {}", dest.display()))?;
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let name = file
            .name()
            .map_err(|e| anyhow!("读取 zip 条目名失败: {e}"))?
            .to_string();
        let Some(relative) = normalize_zip_entry_path(&name) else {
            return Err(anyhow!("连接器 zip 包含非法路径: {name}"));
        };
        let is_dir = name.ends_with('/');
        let out = dest.join(&relative);
        if is_dir {
            io.create_dir_all(&out)
                .with_context(|| format!("创建 zip 目录失败: {}", out.display()))?;
            continue;
        }
        if file.size() > MAX_ENTRY_SIZE {
            return Err(anyhow!("连接器 zip 单文件过大: {name}"));
        }
        if let Some(parent) = out.parent() {
            io.create_dir_all(parent)
                .with_context(|| format!("创建 zip 目录失败: {}", parent.display()))?;
        }
        // 声明大小不可信：按实际读出的字节数再卡一次，防「声明 1KB、解出 1GB」的 zip 炸弹。
        let mut body = Vec::new();
        let mut limited = (&mut file).take(MAX_ENTRY_SIZE + 1);
        limited
            .read_to_end(&mut body)
            .with_context(|| format!("读取 zip 条目失败: {name}"))?;
        if body.len() as u64 > MAX_ENTRY_SIZE {
            return Err(anyhow!("连接器 zip 单文件解压后过大: {name}"));
        }
        total = total.saturating_add(body.len() as u64);
        if total > MAX_TOTAL_SIZE {
            return Err(anyhow!("连接器 zip 解压后过大"));
        }
        io.write_file(&out, &body)
            .with_context(|| format!("写入 zip 条目失败: {}", out.display()))?;
    }
    Ok(())
}

/// 包内是否已有头像（与 `connector_avatar_path` 同一规则：`avatars/*` 图片或
/// `assets/avatar.png`），但走调用方的 `io`，兼容容器环境。
fn has_package_avatar(io: &dyn crate::env::Environment, dir: &Path) -> bool {
    let is_image = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                matches!(
                    e.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "svg"
                )
            })
            .unwrap_or(false)
    };
    if let Ok(entries) = io.list_dir(&dir.join("avatars")) {
        if entries
            .iter()
            .any(|e| !e.is_dir && is_image(&e.path))
        {
            return true;
        }
    }
    io.metadata(&dir.join("assets").join("avatar.png"))
        .map(|m| m.is_file)
        .unwrap_or(false)
}

/// 源包内没有头像时，从源目录外部的 `icons/<id>.<ext>` 补一张到目标包
/// `avatars/<id>.<ext>`。依次查：
/// 1. `src.parent()/icons`（扁平布局 `<root>/<id>/`）；
/// 2. `src.parent().parent()/icons`（WorkBuddy 布局 `<root>/connectors/<id>/`，
///    图标在 `<root>/icons/`）。
fn import_sibling_icon_avatar(
    src_io: &dyn crate::env::Environment,
    dst_io: &dyn crate::env::Environment,
    src: &Path,
    id: &str,
    target: &Path,
) -> Result<()> {
    if has_package_avatar(src_io, src) {
        return Ok(());
    }
    let Some(parent) = src.parent() else {
        return Ok(());
    };
    let mut icon_dirs = vec![parent.join("icons")];
    if let Some(grandparent) = parent.parent() {
        let nested = grandparent.join("icons");
        if nested != icon_dirs[0] {
            icon_dirs.push(nested);
        }
    }
    for icons_dir in icon_dirs {
        for ext in ["png", "jpg", "jpeg", "webp", "svg"] {
            let candidate = icons_dir.join(format!("{id}.{ext}"));
            if !src_io.metadata(&candidate).map(|m| m.is_file).unwrap_or(false) {
                continue;
            }
            let bytes = src_io
                .read_file(&candidate)
                .with_context(|| format!("读取连接器图标 {} 失败", candidate.display()))?;
            let dest = target.join("avatars").join(format!("{id}.{ext}"));
            dst_io
                .write_file(&dest, &bytes)
                .with_context(|| format!("写入连接器头像 {} 失败", dest.display()))?;
            return Ok(());
        }
    }
    Ok(())
}

/// 递归复制目录（跳过符号链接，避免把目录外内容带进包目录）。
fn copy_dir_recursive(
    src_io: &dyn crate::env::Environment,
    dst_io: &dyn crate::env::Environment,
    src: &Path,
    dst: &Path,
) -> Result<()> {
    dst_io
        .create_dir_all(dst)
        .with_context(|| format!("创建目录失败: {}", dst.display()))?;
    let entries = src_io
        .list_dir(src)
        .with_context(|| format!("读取目录失败: {}", src.display()))?;
    for entry in entries {
        let from = entry.path;
        let Some(name) = from.file_name() else {
            continue;
        };
        let to = dst.join(name);
        if entry.is_dir {
            copy_dir_recursive(src_io, dst_io, &from, &to)?;
        } else if entry.is_symlink {
            log::warn!("connector import: 跳过符号链接 {}", from.display());
        } else if src_io.metadata(&from).map(|m| m.is_file).unwrap_or(false) {
            let bytes = src_io.read_file(&from).with_context(|| {
                format!("读取 {} 失败", from.display())
            })?;
            dst_io.write_file(&to, &bytes).with_context(|| {
                format!("复制 {} 到 {} 失败", from.display(), to.display())
            })?;
        } else {
            log::warn!("connector import: 跳过非常规文件 {}", from.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::registry::ConnectorRegistry;
    use crate::marketplace_avatar::{avatar_cache_key, resolve_avatar_url};
    use std::io::Write as _;

    fn build_zip(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut buffer = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
            let options = zip::write::SimpleFileOptions::default();
            for (name, body) in entries {
                writer.start_file(*name, options).expect("start");
                writer.write_all(body.as_bytes()).expect("write");
            }
            writer.finish().expect("finish");
        }
        buffer
    }

    fn demo_zip() -> Vec<u8> {
        build_zip(&[(
            "mcp.json",
            r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.test/mcp"}}}"#,
        )])
    }

    fn remote(slug: &str, version: &str, hash: &str, activation: &str) -> RemoteConnector {
        RemoteConnector {
            slug: slug.to_string(),
            name: "市场演示".to_string(),
            description: "市场描述".to_string(),
            version: version.to_string(),
            hash: hash.to_string(),
            size_bytes: 10,
            activation: activation.to_string(),
            url: format!("/auth/partner/connectors/{slug}/{version}/download"),
            scope: String::new(),
            avatar_url: String::new(),
        }
    }

    fn test_env(home: &Path) -> Arc<dyn crate::env::Environment> {
        Arc::new(crate::env::LocalEnv::with_roots(
            home.join("workspace"),
            home.join(".pointer/skills"),
            home,
        ))
    }

    fn registry_with_temp() -> (tempfile::TempDir, Arc<dyn crate::env::Environment>, ConnectorRegistry) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("connectors-marketplace/connectors");
        std::fs::create_dir_all(&root).unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::with_packages_dir(root);
        (temp, env, registry)
    }

    fn write_local_src(temp: &tempfile::TempDir, name: &str) -> PathBuf {
        let dir = temp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("mcp.json"),
            r#"{"mcpServers":{"local":{"type":"streamableHttp","url":"https://local.test/mcp"}}}"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn imports_local_dir_and_writes_meta() {
        let (temp, env, registry) = registry_with_temp();
        let src = write_local_src(&temp, "local-demo");
        let meta = import_local_dir(&src, env.as_ref(), &registry).unwrap();
        assert_eq!(meta.id, "local-demo");
        assert_eq!(meta.source, LOCAL_SOURCE);
        assert_eq!(meta.name, "local-demo");
        let installed = registry.packages_dir().unwrap().join("local-demo");
        let io = crate::connectors::registry::marketplace_io();
        let saved = manifest::load_connector_meta(io.as_ref(), &installed).expect("connector.json");
        assert_eq!(saved.source, LOCAL_SOURCE);
        assert!(installed.join("mcp.json").is_file());
        assert_eq!(registry.get("local-demo").unwrap().source, LOCAL_SOURCE);
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn local_import_rejects_duplicate_id() {
        let (temp, env, registry) = registry_with_temp();
        let src = write_local_src(&temp, "dup-demo");
        import_local_dir(&src, env.as_ref(), &registry).unwrap();
        let err = import_local_dir(&src, env.as_ref(), &registry).unwrap_err();
        assert!(format!("{err:#}").contains("已存在"), "{err:#}");
    }

    #[test]
    fn local_import_rejects_missing_manifest() {
        let (temp, env, registry) = registry_with_temp();
        let src = temp.path().join("empty-demo");
        std::fs::create_dir_all(&src).unwrap();
        let err = import_local_dir(&src, env.as_ref(), &registry).unwrap_err();
        assert!(format!("{err:#}").contains("mcp.json"), "{err:#}");
        assert!(!registry.packages_dir().unwrap().join("empty-demo").exists());
    }

    #[test]
    fn local_import_copies_sibling_icon_as_avatar() {
        let (temp, env, registry) = registry_with_temp();
        let src = write_local_src(&temp, "icon-demo");
        let icons = temp.path().join("icons");
        std::fs::create_dir_all(&icons).unwrap();
        std::fs::write(icons.join("icon-demo.png"), b"icon-bytes").unwrap();

        import_local_dir(&src, env.as_ref(), &registry).unwrap();
        let installed = registry.packages_dir().unwrap().join("icon-demo");
        assert_eq!(
            std::fs::read(installed.join("avatars/icon-demo.png")).unwrap(),
            b"icon-bytes"
        );
        assert_eq!(
            crate::connectors::registry::connector_avatar_path(&installed),
            Some(installed.join("avatars/icon-demo.png"))
        );
    }

    #[test]
    fn local_import_copies_workbuddy_parent_icons_for_nested_layout() {
        let (temp, env, registry) = registry_with_temp();
        let src = temp.path().join("connectors/icon-demo");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("mcp.json"),
            r#"{"mcpServers":{"local":{"type":"streamableHttp","url":"https://local.test/mcp"}}}"#,
        )
        .unwrap();
        let icons = temp.path().join("icons");
        std::fs::create_dir_all(&icons).unwrap();
        std::fs::write(icons.join("icon-demo.png"), b"workbuddy-icon").unwrap();

        import_local_dir(&src, env.as_ref(), &registry).unwrap();
        let installed = registry.packages_dir().unwrap().join("icon-demo");
        assert_eq!(
            std::fs::read(installed.join("avatars/icon-demo.png")).unwrap(),
            b"workbuddy-icon"
        );
        assert_eq!(
            crate::connectors::registry::connector_avatar_path(&installed),
            Some(installed.join("avatars/icon-demo.png"))
        );
    }

    #[test]
    fn local_import_keeps_package_avatar_over_sibling_icon() {
        let (temp, env, registry) = registry_with_temp();
        let src = write_local_src(&temp, "own-avatar");
        std::fs::create_dir_all(src.join("avatars")).unwrap();
        std::fs::write(src.join("avatars/own.png"), b"own").unwrap();
        let icons = temp.path().join("icons");
        std::fs::create_dir_all(&icons).unwrap();
        std::fs::write(icons.join("own-avatar.png"), b"sibling").unwrap();

        import_local_dir(&src, env.as_ref(), &registry).unwrap();
        let installed = registry.packages_dir().unwrap().join("own-avatar");
        assert_eq!(
            std::fs::read(installed.join("avatars/own.png")).unwrap(),
            b"own"
        );
        assert!(!installed.join("avatars/own-avatar.png").exists());
    }

    #[test]
    fn remote_zip_install_keeps_package_avatar() {
        let (_temp, env, registry) = registry_with_temp();
        let zip = build_zip(&[
            (
                "mcp.json",
                r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.test/mcp"}}}"#,
            ),
            ("avatars/icon.png", "png-bytes"),
        ]);
        let item = remote("market-avatar", "1.0.0", "hash-1", "optional");
        install_zip_bytes(&zip, &item, env.as_ref(), &registry).unwrap();
        let installed = registry.packages_dir().unwrap().join("market-avatar");
        assert_eq!(
            crate::connectors::registry::connector_avatar_path(&installed),
            Some(installed.join("avatars/icon.png"))
        );
    }

    #[test]
    fn installs_remote_zip_and_writes_market_meta() {
        let (_temp, env, registry) = registry_with_temp();
        let item = remote("market-demo", "1.0.0", "hash-1", "default_on");
        let meta = install_zip_bytes(&demo_zip(), &item, env.as_ref(), &registry).unwrap();
        assert_eq!(meta.id, "market-demo");
        assert_eq!(meta.source, MARKET_SOURCE);
        assert_eq!(meta.version, "1.0.0");
        assert_eq!(meta.hash, "hash-1");
        assert_eq!(meta.activation, "default_on");
        assert_eq!(meta.name, "市场演示");
        assert_eq!(meta.description, "市场描述");
        let dir = registry.packages_dir().unwrap().join("market-demo");
        assert!(dir.join("mcp.json").is_file());
        let io = crate::connectors::registry::marketplace_io();
        let saved = manifest::load_connector_meta(io.as_ref(), &dir).expect("connector.json");
        assert_eq!(saved.source, MARKET_SOURCE);
        let pkg = registry.get("market-demo").unwrap();
        assert_eq!(pkg.name, "市场演示");
        assert_eq!(pkg.version, "1.0.0");
        assert_eq!(pkg.source, MARKET_SOURCE);
    }

    #[test]
    fn same_hash_install_is_idempotent_and_keeps_files() {
        let (_temp, env, registry) = registry_with_temp();
        let item = remote("market-demo", "1.0.0", "hash-1", "optional");
        install_zip_bytes(&demo_zip(), &item, env.as_ref(), &registry).unwrap();
        let marker = registry.packages_dir().unwrap().join("market-demo/keep.txt");
        std::fs::write(&marker, "kept").unwrap();
        let meta = install_zip_bytes(&demo_zip(), &item, env.as_ref(), &registry).unwrap();
        assert_eq!(meta.hash, "hash-1");
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "kept");
    }

    #[test]
    fn different_hash_replaces_market_package() {
        let (_temp, env, registry) = registry_with_temp();
        let old = remote("market-demo", "1.0.0", "hash-1", "optional");
        install_zip_bytes(&demo_zip(), &old, env.as_ref(), &registry).unwrap();
        let marker = registry.packages_dir().unwrap().join("market-demo/keep.txt");
        std::fs::write(&marker, "old").unwrap();
        let new = remote("market-demo", "2.0.0", "hash-2", "default_on");
        let meta = install_zip_bytes(&demo_zip(), &new, env.as_ref(), &registry).unwrap();
        assert_eq!(meta.version, "2.0.0");
        assert_eq!(meta.hash, "hash-2");
        assert!(!marker.exists(), "升级应替换旧目录");
    }

    #[test]
    fn remote_install_rejects_local_package() {
        let (temp, env, registry) = registry_with_temp();
        let src = write_local_src(&temp, "market-demo");
        import_local_dir(&src, env.as_ref(), &registry).unwrap();
        let item = remote("market-demo", "1.0.0", "hash-1", "optional");
        let err = install_zip_bytes(&demo_zip(), &item, env.as_ref(), &registry).unwrap_err();
        assert!(format!("{err:#}").contains("拒绝覆盖"), "{err:#}");
    }

    #[test]
    fn rejects_bad_zip_and_unsafe_paths() {
        let (_temp, env, registry) = registry_with_temp();
        let item = remote("bad-demo", "1.0.0", "h", "optional");
        assert!(install_zip_bytes(b"not a zip", &item, env.as_ref(), &registry).is_err());

        let escape = build_zip(&[
            ("mcp.json", r#"{"mcpServers":{"bad":{"url":"https://x.test/mcp"}}}"#),
            ("../evil.txt", "boom"),
        ]);
        let err = install_zip_bytes(&escape, &item, env.as_ref(), &registry).unwrap_err();
        assert!(format!("{err:#}").contains("非法路径"), "{err:#}");

        let absolute = build_zip(&[
            ("mcp.json", r#"{"mcpServers":{"bad":{"url":"https://x.test/mcp"}}}"#),
            ("/abs.txt", "boom"),
        ]);
        assert!(install_zip_bytes(&absolute, &item, env.as_ref(), &registry).is_err());
    }

    #[test]
    fn rejects_zip_without_root_manifest() {
        let (_temp, env, registry) = registry_with_temp();
        let item = remote("nested-demo", "1.0.0", "h", "optional");
        let zip = build_zip(&[(
            "nested-demo/mcp.json",
            r#"{"mcpServers":{"nested":{"url":"https://x.test/mcp"}}}"#,
        )]);
        let err = install_zip_bytes(&zip, &item, env.as_ref(), &registry).unwrap_err();
        assert!(format!("{err:#}").contains("根目录"), "{err:#}");
        assert!(!registry.packages_dir().unwrap().join("nested-demo").exists());
    }

    #[test]
    fn catalog_merges_installed_and_enabled_state() {
        let (_temp, env, registry) = registry_with_temp();
        let item = remote("market-demo", "1.0.0", "hash-1", "default_on");
        install_zip_bytes(&demo_zip(), &item, env.as_ref(), &registry).unwrap();
        let mut states = ConnectorStatesFile::default();
        states
            .states
            .insert("market-demo".into(), crate::connectors::registry::ConnectorState {
                enabled: true,
                ..Default::default()
            });
        let remote_catalog = RemoteCatalog {
            connectors: vec![
                item,
                remote("missing-demo", "1.0.0", "hash-2", "optional"),
            ],
            catalog_hash: "cat-1".into(),
        };
        let catalog = build_catalog(env.as_ref(), &remote_catalog, &registry, &states);
        assert_eq!(catalog.catalog_hash, "cat-1");
        assert_eq!(catalog.connectors.len(), 2);
        let installed = &catalog.connectors[0];
        assert!(installed.installed);
        assert_eq!(installed.installed_version.as_deref(), Some("1.0.0"));
        assert_eq!(installed.installed_hash.as_deref(), Some("hash-1"));
        assert!(installed.enabled);
        let missing = &catalog.connectors[1];
        assert!(!missing.installed);
        assert!(missing.installed_version.is_none());
        assert!(!missing.enabled);
    }

    #[test]
    fn download_url_prefers_item_url_and_falls_back() {
        let item = remote("demo", "1.0.0", "h", "optional");
        assert_eq!(
            download_url("https://api.test/", &item),
            "https://api.test/auth/partner/connectors/demo/1.0.0/download"
        );
        let mut abs = item.clone();
        abs.url = "https://cdn.test/demo.zip".into();
        assert_eq!(download_url("https://api.test", &abs), "https://cdn.test/demo.zip");
        let mut empty = item;
        empty.url = String::new();
        assert_eq!(
            download_url("https://api.test", &empty),
            "https://api.test/auth/partner/connectors/demo/1.0.0/download"
        );
    }

    #[test]
    fn market_install_routes_scope_to_user_or_org_bucket() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();

        let org_item = remote("org-demo", "1.0.0", "h-org", "optional");
        assert_eq!(org_item.scope, "", "缺省 scope 必须按 org 处理");
        let meta = install_zip_bytes(&demo_zip(), &org_item, env.as_ref(), &registry).unwrap();
        assert_eq!(meta.id, "org-demo");
        let org_bucket = super::super::registry::org_packages_dir(env.as_ref());
        let user_bucket = super::super::registry::user_packages_dir(env.as_ref());
        assert!(env.exists(&org_bucket.join("org-demo/mcp.json")));
        assert!(!env.exists(&user_bucket.join("org-demo/mcp.json")));
        assert!(registry.get_for(env.as_ref(), "org-demo").is_some());
        assert!(installed_meta(env.as_ref(), &registry, "org-demo").is_some());

        let mut user_item = remote("user-demo", "1.0.0", "h-user", "optional");
        user_item.scope = "user".into();
        install_zip_bytes(&demo_zip(), &user_item, env.as_ref(), &registry).unwrap();
        assert!(env.exists(&user_bucket.join("user-demo/mcp.json")));
        assert!(!env.exists(&org_bucket.join("user-demo/mcp.json")));
        assert!(registry.get_for(env.as_ref(), "user-demo").is_some());
        let loaded = installed_meta(env.as_ref(), &registry, "user-demo").unwrap();
        assert_eq!(loaded.source, MARKET_SOURCE);
        assert_eq!(loaded.version, "1.0.0");
    }

    #[test]
    fn local_import_writes_user_bucket() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(&temp.path().join("home"));
        let registry = ConnectorRegistry::new();
        let src = write_local_src(&temp, "local-demo");
        let meta = import_local_dir(&src, env.as_ref(), &registry).unwrap();
        assert_eq!(meta.source, LOCAL_SOURCE);
        let user_bucket = super::super::registry::user_packages_dir(env.as_ref());
        let org_bucket = super::super::registry::org_packages_dir(env.as_ref());
        assert!(env.exists(&user_bucket.join("local-demo/connector.json")));
        assert!(!env.exists(&org_bucket.join("local-demo")));
        let pkg = registry.get_for(env.as_ref(), "local-demo").expect("导入后应出现在当前用户");
        assert!(pkg.dir.starts_with(&user_bucket));
        assert_eq!(installed_meta(env.as_ref(), &registry, "local-demo").unwrap().source, LOCAL_SOURCE);
    }

    #[test]
    fn catalog_passes_through_avatar_url() {
        let (_temp, env, registry) = registry_with_temp();
        let mut item = remote("demo", "1.0.0", "h", "optional");
        item.avatar_url = "/auth/partner/connectors/demo/1.0.0/avatar".into();
        let remote_catalog = RemoteCatalog {
            connectors: vec![item, remote("no-avatar", "1.0.0", "h2", "optional")],
            catalog_hash: "cat-avatar".into(),
        };
        let catalog = build_catalog(
            env.as_ref(),
            &remote_catalog,
            &registry,
            &ConnectorStatesFile::default(),
        );
        assert_eq!(
            catalog.connectors[0].avatar_url,
            "/auth/partner/connectors/demo/1.0.0/avatar"
        );
        assert_eq!(catalog.connectors[1].avatar_url, "");
        // 序列化后字段名是 camelCase 的 avatarUrl。
        let value = serde_json::to_value(&catalog.connectors[0]).unwrap();
        assert_eq!(value["avatarUrl"], "/auth/partner/connectors/demo/1.0.0/avatar");
    }

    #[test]
    fn avatar_url_and_cache_key_helpers() {
        assert_eq!(
            resolve_avatar_url("https://api.test/", "/auth/partner/connectors/a/1/avatar"),
            "https://api.test/auth/partner/connectors/a/1/avatar"
        );
        assert_eq!(
            resolve_avatar_url("https://api.test", "auth/x.png"),
            "https://api.test/auth/x.png"
        );
        assert_eq!(
            resolve_avatar_url("https://api.test", "https://cdn.test/a.png"),
            "https://cdn.test/a.png"
        );
        assert_eq!(avatar_cache_key("1.0.0").as_deref(), Some("1.0.0"));
        assert!(avatar_cache_key("..").is_none());
        assert!(avatar_cache_key("").is_none());
        assert!(avatar_cache_key("a/b").is_none());
    }

    fn test_auth(server_uri: &str) -> crate::platform_auth::PlatformAuthManager {
        let auth = crate::platform_auth::PlatformAuthManager::new();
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
        auth.set_request_base_for_test(server_uri);
        auth
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // 用例全程持有 app data 覆盖锁（进程全局），否则并行测试会改写同一目录。
    async fn market_avatar_downloads_with_bearer_caches_and_skips_missing() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _guard = crate::storage::test_app_data_dir_lock();
        let app_data = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(app_data.path().to_path_buf());

        let server = MockServer::start().await;
        let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
        Mock::given(method("GET"))
            .and(path("/auth/partner/connectors/demo/1.0.0/avatar"))
            .and(header("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(png.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/auth/partner/connectors/gone/1.0.0/avatar"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let mut demo = remote("demo", "1.0.0", "h", "optional");
        demo.avatar_url = "/auth/partner/connectors/demo/1.0.0/avatar".into();
        let mut gone = remote("gone", "1.0.0", "h2", "optional");
        gone.avatar_url = "/auth/partner/connectors/gone/1.0.0/avatar".into();
        let catalog = RemoteCatalog {
            connectors: vec![demo, gone, remote("plain", "1.0.0", "h3", "optional")],
            catalog_hash: "cat".into(),
        };
        crate::connectors::sync::write_catalog_cache(&catalog).expect("cache");

        let auth = test_auth(&server.uri());
        let path = connector_market_avatar_path(&auth, "demo")
            .await
            .expect("avatar")
            .expect("present");
        assert_eq!(
            path,
            app_data
                .path()
                .join("connectors-marketplace/avatars/demo/1.0.0.png")
        );
        assert_eq!(std::fs::read(&path).unwrap(), png);

        // 第二次命中本地缓存：mock 的 expect(1) 保证不会再次请求。
        let again = connector_market_avatar_path(&auth, "demo")
            .await
            .expect("again")
            .expect("present");
        assert_eq!(again, path);

        // 404：返回 None，且不写负缓存（不留文件）。
        assert!(connector_market_avatar_path(&auth, "gone")
            .await
            .expect("gone")
            .is_none());
        assert!(!app_data
            .path()
            .join("connectors-marketplace/avatars/gone/1.0.0.png")
            .exists());
        // 没有 avatarUrl 的条目 / 目录里没有的 slug：直接 None，不发请求。
        assert!(connector_market_avatar_path(&auth, "plain")
            .await
            .expect("plain")
            .is_none());
        assert!(connector_market_avatar_path(&auth, "missing")
            .await
            .expect("missing")
            .is_none());
        assert!(connector_market_avatar_path(&auth, "../escape")
            .await
            .expect("bad slug")
            .is_none());

        crate::storage::clear_test_app_data_dir();
        drop(_guard);
    }
}
