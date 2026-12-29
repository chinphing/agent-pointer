//! 连接器运行时（设计文档 docs/zh-CN/design/connector-runtime.md）。
//!
//! 连接器是独立于 Pointer 插件的包类型：直接复用 `mcp.json` / `cli.json` / `skills/`。
//! - [`manifest`]：包解析与分类；
//! - [`registry`]：包目录扫描、用户启用状态（`connector-states.json`）、合并 MCP 配置；
//! - [`market`]：市场目录拉取、远端 zip 安装、本地目录导入（写 `connector.json`）；
//! - [`runtime`]：MCP 连接/工具注册（`mcp__<connector>__<tool>`）、占位符解析；
//! - [`oauth`]：401 发现、PKCE、授权 URL、token 交换/刷新；
//! - [`credentials`]：AES-256-GCM + HKDF-SHA256 凭据文件；
//! - [`cli`]：平台命令选择、版本检查、状态匹配与执行封装。
//!
//! `pointer-admin` 管理端连接器已改为随包系统连接器（`system-connectors/pointer-admin/`），
//! 经 `system` 桶扫描、CLI 授权与 MCP stdio 子进程运行，不再在此处合成包。

pub mod cli;
pub mod credentials;
pub mod manifest;
pub mod market;
pub mod oauth;
pub mod registry;
pub mod runtime;
pub mod sync;

pub use manifest::{ConnectorKind, ConnectorPackage};
pub use market::{ConnectorMarketCatalog, ConnectorMarketItem};
pub use registry::{ConnectorRegistry, ConnectorState, ConnectorStateStore};

/// 设计文档 §1 的 8 个目标连接器（冒烟测试用）。
pub const TARGET_CONNECTORS: [&str; 8] = [
    "getnote",
    "tencent-map-guide",
    "qcc-company",
    "fbs-connector",
    "cloudbase",
    "zspace-nas",
    "feishu",
    "wecom",
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 目标包目录：`~/.workbuddy/connectors-marketplace/connectors`（可由环境变量覆盖）。
    fn marketplace_dir() -> Option<PathBuf> {
        if let Ok(dir) = std::env::var("POINTER_CONNECTORS_DIR") {
            let p = PathBuf::from(dir);
            return p.is_dir().then_some(p);
        }
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let p = home
            .join(".workbuddy")
            .join("connectors-marketplace")
            .join("connectors");
        p.is_dir().then_some(p)
    }

    #[test]
    fn smoke_parses_and_classifies_eight_target_packages() {
        let Some(dir) = marketplace_dir() else {
            eprintln!(
                "SKIP connectors smoke: 未找到连接器包目录 ~/.workbuddy/connectors-marketplace/connectors"
            );
            return;
        };
        let io = crate::env::host_env();
        let meta = registry::load_marketplace_meta(io.as_ref(), &dir);
        for id in TARGET_CONNECTORS {
            let pkg_dir = dir.join(id);
            if !pkg_dir.is_dir() {
                eprintln!("SKIP connectors smoke: 缺少包 {id}（{}）", pkg_dir.display());
                continue;
            }
            let pkg = manifest::load_package(io.as_ref(), &pkg_dir, id, meta.get(id))
                .unwrap_or_else(|e| panic!("解析连接器包 {id} 失败: {e:#}"));
            match id {
                "getnote" => {
                    assert_eq!(pkg.kind, ConnectorKind::McpOAuth, "getnote 分类");
                    let (_, s) = pkg.mcp_servers()[0];
                    assert!(s.is_http());
                    assert_eq!(s.url.as_deref(), Some("https://openapi.biji.com/mcp"));
                    assert_eq!(s.timeout, Some(30000));
                }
                "tencent-map-guide" => {
                    assert_eq!(pkg.kind, ConnectorKind::McpOAuth, "tencent-map-guide 分类");
                    let (_, s) = pkg.mcp_servers()[0];
                    assert_eq!(s.headers.get("McpGw-Tools-ID").map(String::as_str), Some("500038"));
                }
                "qcc-company" => {
                    assert_eq!(pkg.kind, ConnectorKind::McpServerSide, "qcc-company 分类");
                    assert!(pkg.mcp_servers()[0].1.is_http());
                }
                "fbs-connector" => {
                    assert_eq!(pkg.kind, ConnectorKind::McpServerSide, "fbs-connector 分类");
                    let (_, s) = pkg.mcp_servers()[0];
                    assert_eq!(s.static_headers.len(), 5);
                    assert_eq!(s.disabled_tools, vec!["lebao_drop".to_string()]);
                    assert_eq!(s.timeout, Some(60000));
                }
                "cloudbase" => {
                    assert_eq!(pkg.kind, ConnectorKind::McpStdioCli, "cloudbase 分类");
                    assert!(pkg.needs_cli_pre_auth());
                    let (_, s) = pkg.mcp_servers()[0];
                    assert!(s.is_stdio());
                    assert_eq!(s.command.as_deref(), Some("npx"));
                    let cli = pkg.cli.as_ref().expect("cloudbase cli.json");
                    assert!(cli.init.is_some());
                    assert!(cli.version_check.as_ref().unwrap().min_version.is_some());
                    assert!(cli.status.is_some());
                    assert_eq!(cli.auth_url_domain.as_deref(), Some("tcb.cloud.tencent.com"));
                }
                "zspace-nas" => {
                    assert_eq!(pkg.kind, ConnectorKind::McpStdioCli, "zspace-nas 分类");
                    let (_, s) = pkg.mcp_servers()[0];
                    assert!(s.is_stdio());
                    let cli = pkg.cli.as_ref().expect("zspace-nas cli.json");
                    assert_eq!(cli.status_match.as_deref(), Some("Authenticated"));
                    assert_eq!(cli.auth_url_domain.as_deref(), Some("oauth.zconnect.cn"));
                }
                "feishu" => {
                    assert_eq!(pkg.kind, ConnectorKind::CliOnly, "feishu 分类");
                    assert!(pkg.mcp.is_none());
                    let cli = pkg.cli.as_ref().expect("feishu cli.json");
                    assert_eq!(cli.auth.as_ref().unwrap().steps().len(), 3);
                    assert!(cli.status_match_json.is_some());
                }
                "wecom" => {
                    assert_eq!(pkg.kind, ConnectorKind::CliOnly, "wecom 分类");
                    let cli = pkg.cli.as_ref().expect("wecom cli.json");
                    assert_eq!(cli.status_match.as_deref(), Some("\\bauthorized\\b"));
                    assert_eq!(cli.auth_url_domain.as_deref(), Some("work.weixin.qq.com"));
                    assert_eq!(
                        cli.version_check.as_ref().unwrap().min_version.as_deref(),
                        Some("1.3.4")
                    );
                }
                other => panic!("未覆盖的目标连接器: {other}"),
            }
            // 技能目录存在时应有可加载的 SKILL.md（至少一个）。
            if let Some(skills_dir) = &pkg.skills_dir {
                assert!(skills_dir.is_dir());
            }
        }
    }

    #[test]
    fn itjuzi_package_uses_token_schema_and_resolves_header() {
        let Some(dir) = marketplace_dir() else {
            return;
        };
        let pkg_dir = dir.join("itjuzi-mcp");
        if !pkg_dir.is_dir() {
            eprintln!("SKIP itjuzi token smoke: 缺少包 {}", pkg_dir.display());
            return;
        }
        let io = crate::env::host_env();
        let meta = registry::load_marketplace_meta(io.as_ref(), &dir);
        let pkg = manifest::load_package(io.as_ref(), &pkg_dir, "itjuzi-mcp", meta.get("itjuzi-mcp"))
            .unwrap_or_else(|e| panic!("解析 itjuzi-mcp 失败: {e:#}"));
        assert_eq!(pkg.kind, ConnectorKind::McpToken, "itjuzi 分类");
        let schema = pkg.token_schema.as_ref().expect("itjuzi token-schema.json");
        assert_eq!(schema.title, "IT桔子 MCP 连接配置");
        assert!(
            schema
                .fields
                .iter()
                .any(|f| f.key == "ITJUZI_MCP_API_KEY" && f.required && f.field_type.as_deref() == Some("password")),
            "token schema 应声明必填 ITJUZI_MCP_API_KEY"
        );
        let (_, server) = pkg.mcp_servers()[0];
        assert_eq!(server.url.as_deref(), Some("https://mcp.itjuzi.com/mcp"));
        assert_eq!(
            server.headers.get("Authorization").map(String::as_str),
            Some("Bearer ${ITJUZI_MCP_API_KEY}")
        );

        let missing = runtime::prepare_connector_mcp(
            &pkg.id,
            "itjuzi-mcp",
            server,
            &runtime::PlaceholderMap::default(),
            None,
        );
        assert!(missing.is_err(), "缺少 token 时应 fail closed");

        let resolver = runtime::PlaceholderMap {
            values: [("ITJUZI_MCP_API_KEY".to_string(), "dummy-test-key".to_string())]
                .into_iter()
                .collect(),
        };
        let prepared =
            runtime::prepare_connector_mcp(&pkg.id, "itjuzi-mcp", server, &resolver, None).unwrap();
        assert_eq!(prepared.decl.url.as_deref(), Some("https://mcp.itjuzi.com/mcp"));
        assert_eq!(
            prepared
                .decl
                .headers
                .as_ref()
                .and_then(|h| h.get("Authorization"))
                .map(String::as_str),
            Some("Bearer dummy-test-key")
        );
    }

    #[test]
    fn registry_scan_reads_eight_targets_when_available() {
        let Some(dir) = marketplace_dir() else {
            eprintln!("SKIP connectors registry scan: 未找到连接器包目录");
            return;
        };
        let registry = ConnectorRegistry::with_packages_dir(dir);
        let n = registry.scan().unwrap();
        assert!(n >= 8, "扫描到 {n} 个连接器包，期望至少 8 个");
        for id in TARGET_CONNECTORS {
            assert!(registry.get(id).is_some(), "注册表缺少目标连接器 {id}");
        }
    }
}
