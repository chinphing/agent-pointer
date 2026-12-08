//! Pointer 原生插件机制（设计稿 docs/zh-CN/plans/plugin-system-plan.md P1）。
//!
//! - [`manifest`]：`pointer-plugin.toml` 解析与校验（唯一运行时格式）。
//! - [`registry`]：发现 / 授权 / 状态机（P1）。
//! - [`tool_provider`]：进程外工具执行载体（sidecar，stdio + JSON 协议）。
//! - [`importer`]：Codex / Claude 插件目录 → 原生格式的一次性导入转换。
//! - [`agents_md`]：`~/.pointer/AGENTS.md` + git 根沿工作区路径拼接（不扫旁支），
//!   每轮写入 system cacheable `# Project Context`。
//!
//! 设计铁律：发现 ≠ 执行；授权留痕（manifest + 能力单元文件清单哈希）；
//! 插件工具与内置工具走同一审批链路。

// 宿主访问门禁（docs/zh-CN/design/session-environment-context.md 阶段 1）：
// 插件层子树禁止裸碰宿主 fs / Path 判定 / dirs / tempfile，一律走 host:: 具名资源
// 或持有 Environment。合法例外必须在使用点 #[allow] 并写清用的是哪个资源。
#![deny(clippy::disallowed_methods, clippy::disallowed_types)]

pub mod activation;
pub mod agents_md;
pub mod external_probe;
pub mod hooks;
pub mod importer;
pub mod manifest;
pub mod mcp;
pub mod registry;
pub mod tool_provider;

#[cfg(test)]
pub mod e2e_tests;

/// `pointer-plugin.toml` 文件名。
pub const PLUGIN_MANIFEST_FILE: &str = "pointer-plugin.toml";
/// `~/.pointer/plugins`（用户级原生插件）。
pub const USER_PLUGINS_DIR_NAME: &str = "plugins";
/// 工作区级插件目录 `.pointer/plugins`（随仓库分发，需项目显式启用）。
pub const WORKSPACE_PLUGINS_DIR_NAME: &str = ".pointer/plugins";
/// 服务端作用域插件目录名（`{app_data}/server-plugins`）。
pub const SERVER_PLUGINS_DIR_NAME: &str = "server-plugins";

/// 插件作用域：插件目录归属哪一层，决定它「谁能看见」与「能做什么」。
///
/// - [`PluginScope::User`]：`{home}/.pointer/plugins/{user,org,system}`，属于某个用户，
///   随用户树进沙箱、可授权/启停。
/// - [`PluginScope::Workspace`]：`<workspace>/.pointer/plugins`，属于某个工作区。
/// - [`PluginScope::Server`]：`{app_data}/server-plugins`，属于**服务进程**。
///   不进任何用户树、不进挂载表、不参与用户级扫描；普通用户的插件列表里看不到，
///   管理员只读可见；唯一对外行为是 [`crate::login_hooks`] 的 `PostUserLogin`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluginScope {
    User,
    Workspace,
    Server,
}

impl PluginScope {
    /// 稳定字符串（`PluginView.scope` / 日志 / 文档共用）。
    pub fn as_str(self) -> &'static str {
        match self {
            PluginScope::User => "user",
            PluginScope::Workspace => "workspace",
            PluginScope::Server => "server",
        }
    }

    /// 是否属于「用户级」三桶（`user` / `org` / `system`）。
    ///
    /// 保留这个语义是因为 `PluginView.is_user_level` 已经在前端与 Tauri 命令里
    /// 使用；作用域枚举落地后它只是一个派生视图，不再是真相来源。
    pub fn is_user_level(self) -> bool {
        matches!(self, PluginScope::User)
    }

    /// 是否由用户授权 / 启停。服务端作用域插件由运维投放，只读。
    pub fn is_user_controllable(self) -> bool {
        matches!(self, PluginScope::User | PluginScope::Workspace)
    }
}

use anyhow::{anyhow, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// `~/.pointer` 共享主目录（与 skills 同一 home）。
/// 统一走 [`crate::storage::pointer_home_dir`]——`POINTER_HOME` 只在那里解析一次。
pub fn pointer_home_dir() -> Result<PathBuf> {
    crate::storage::pointer_home_dir()
}

/// 当前用户环境里的插件根 `home/.pointer/plugins`。
///
/// 还没有用户环境时返回错误，避免把进程家目录里的插件装进所有会话。
pub fn user_plugins_dir(env: &dyn crate::env::Environment) -> Result<PathBuf> {
    if env.path_map().is_host_passthrough() {
        anyhow::bail!("插件目录需要当前用户的执行环境");
    }
    let dir = env.home_root().join(".pointer").join(USER_PLUGINS_DIR_NAME);
    env.create_dir_all(&dir.join("system"))?;
    env.create_dir_all(&dir.join("org"))?;
    let user = dir.join("user");
    env.create_dir_all(&user)?;
    Ok(user)
}

/// Bound-session org plugins bucket: `{home_root}/.pointer/plugins/org`.
pub fn org_plugins_dir(env: &dyn crate::env::Environment) -> Result<PathBuf> {
    if env.path_map().is_host_passthrough() {
        anyhow::bail!("企业插件目录需要当前用户的执行环境");
    }
    let dir = env
        .home_root()
        .join(".pointer")
        .join(USER_PLUGINS_DIR_NAME)
        .join("org");
    env.create_dir_all(&dir)?;
    Ok(dir)
}

/// 工作区级插件根目录 `<workspace>/.pointer/plugins`。
///
/// **只解析路径，不创建目录**：发现是只读的，没有插件的仓库不该凭空长出
/// `.pointer/plugins`。目录是否存在由调用方判定（见 [`discover_plugin_dirs`]）；
/// 将来「安装工作区插件」的入口自己负责建目录。
pub fn workspace_plugins_dir(ctx: &crate::session_ctx::SessionCtx) -> Result<PathBuf> {
    let root = crate::tools::file::resolve_tool_workspace_root(ctx)?;
    Ok(root.join(WORKSPACE_PLUGINS_DIR_NAME))
}

/// 把插件记录里的路径翻到当前环境自己的一侧。
///
/// 注册表的桶按用户作用域共享：`record.dir` 可能来自宿主视图（设置页用 `LocalEnv`
/// 扫描），也可能来自环境视图（回合内用容器环境扫描）。读文件 / 起进程必须用**当前
/// 环境**那一侧——容器环境只接受 guest 路径，宿主视图的路径会被判 `PATH_NOT_MAPPED`。
pub(crate) fn env_view_path(
    env: &dyn crate::env::Environment,
    path: &Path,
) -> PathBuf {
    if env.kind() == crate::env::EnvKind::Local || env.path_map().is_host_passthrough() {
        return path.to_path_buf();
    }
    if env.path_map().contains_guest(path) {
        return path.to_path_buf();
    }
    match env.path_map().to_agent(path) {
        Ok(mapped) => mapped,
        Err(error) => {
            log::warn!(
                "plugins: 路径不在当前环境可见范围内 {}: {error:#}",
                path.display()
            );
            path.to_path_buf()
        }
    }
}

/// 插件目录在用户级 / 工作区级根目录下的直接子目录（kebab-case 反向域名 id）。
///
/// **只扫用户级与工作区级**。服务端作用域插件走 [`discover_server_plugin_dirs`]，
/// 两条链路刻意分开：服务端目录既不在用户树里，也不该被「每回合按用户扫描」看到。
pub fn discover_plugin_dirs(
    ctx: &crate::session_ctx::SessionCtx,
) -> Result<Vec<(PathBuf, PluginScope)>> {
    let io = ctx.io();
    let mut out: Vec<(PathBuf, PluginScope)> = Vec::new();
    let Ok(user) = user_plugins_dir(io) else {
        log::info!("plugins: skip discovery before a user environment is bound");
        return Ok(out);
    };
    let Some(plugins) = user.parent() else {
        log::warn!("plugins: user plugin dir {} has no parent", user.display());
        return Ok(out);
    };
    for bucket in ["user", "org", "system"] {
        let root = plugins.join(bucket);
        if !path_is_dir(io, &root) {
            continue;
        }
        for path in list_child_paths(io, &root)? {
            if path_is_dir(io, &path) && path_is_file(io, &path.join(PLUGIN_MANIFEST_FILE)) {
                out.push((path, PluginScope::User));
            }
        }
    }
    // 工作区级与用户级三桶同一口径：**先判存在再扫**，扫描不创建目录。
    if let Ok(workspace) = workspace_plugins_dir(ctx) {
        if path_is_dir(io, &workspace) {
            for path in list_child_paths(io, &workspace)? {
                if path_is_dir(io, &path) && path_is_file(io, &path.join(PLUGIN_MANIFEST_FILE)) {
                    out.push((path, PluginScope::Workspace));
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 服务端作用域插件根：`[plugins] server_dir` → `{app_data}/server-plugins`。
///
/// 这个目录**不属于任何用户**：不复制进用户 home、不进挂载表、不参与用户级扫描。
pub fn server_plugins_dir() -> Result<PathBuf> {
    if let Some(dir) = crate::server_config::plugins_server_dir_config() {
        return Ok(dir);
    }
    Ok(crate::storage::app_data_dir()?.join(SERVER_PLUGINS_DIR_NAME))
}

// 宿主访问例外：服务端插件目录扫描（`{app_data}/server-plugins`，`host::app_data()`）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// 服务端作用域插件目录（直接子目录 + `pointer-plugin.toml`）。
///
/// 与用户级发现不同，这里用 `std::fs` 直接读宿主目录：该目录不在任何挂载点内，
/// 也没有「当前用户执行环境」可依赖。
pub fn discover_server_plugin_dirs(server_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if !server_dir.is_dir() {
        return Ok(out);
    }
    for entry in std::fs::read_dir(server_dir)
        .map_err(|e| anyhow!("读取服务端插件目录 {} 失败: {e}", server_dir.display()))?
    {
        let entry = entry.map_err(|e| anyhow!("读取服务端插件目录项失败: {e}"))?;
        let path = entry.path();
        if path.is_dir() && path.join(PLUGIN_MANIFEST_FILE).is_file() {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// 递归收集插件目录下全部文件（相对路径 → 内容哈希），用于授权留痕。
pub fn fingerprint_plugin_files(
    env: &dyn crate::env::Environment,
    plugin_dir: &Path,
) -> Result<HashMap<String, String>> {
    let mut out = HashMap::new();
    collect_dir_fingerprint(env, plugin_dir, plugin_dir, &mut out)?;
    Ok(out)
}

fn collect_dir_fingerprint(
    env: &dyn crate::env::Environment,
    base: &Path,
    dir: &Path,
    out: &mut HashMap<String, String>,
) -> Result<()> {
    for path in list_child_paths(env, dir)? {
        if path_is_dir(env, &path) {
            collect_dir_fingerprint(env, base, &path, out)?;
        } else if path_is_file(env, &path) {
            let rel = path
                .strip_prefix(base)
                .map_err(|e| anyhow!("插件文件路径异常: {e}"))?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let bytes = env.read_file(&path)?;
            out.insert(rel_str, sha256_hex(&bytes));
        }
    }
    Ok(())
}

/// SHA-256 hex（用于 manifest / 文件清单哈希留痕）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// 解析 `pointer-plugin.toml` 并做结构校验；返回 `(PluginManifest, 原始文本)`。
pub fn load_manifest(
    env: &dyn crate::env::Environment,
    dir: &Path,
) -> Result<(manifest::PluginManifest, String)> {
    let path = dir.join(PLUGIN_MANIFEST_FILE);
    let raw = env
        .read_to_string(&path)
        .map_err(|e| anyhow!("读取 {path:?} 失败: {e}"))?;
    let parsed = manifest::parse(&raw)?;
    Ok((parsed, raw))
}

/// 当前毫秒时间戳（授权时间戳等）。
pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// 会话口径的路径判定：一律经调用方给的 `env`。
fn path_is_dir(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.metadata(path).map(|m| m.is_dir).unwrap_or(false)
}

fn path_is_file(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.metadata(path).map(|m| m.is_file).unwrap_or(false)
}

fn list_child_paths(
    env: &dyn crate::env::Environment,
    path: &Path,
) -> Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = env
        .list_dir(path)?
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]

    use super::*;
    use crate::env::SessionEnv;
    use crate::session_ctx::SessionCtx;
    use std::fs;

    /// 隔离会话：`{tmp}/home` 是用户 home，`{tmp}/ws` 是工作区。
    fn test_ctx(tmp: &Path) -> (SessionCtx, PathBuf) {
        // 环境构造会规范化路径（macOS `/var` → `/private/var`），先规范化再拼。
        let root = tmp.canonicalize().expect("canonical tmp");
        let ws = root.join("ws");
        let session = SessionEnv::open_roots(
            "plugin-discovery",
            root.join("home"),
            root.join("data"),
            &ws,
        )
        .expect("session");
        let ctx = SessionCtx::new(session.environment(), "test", "", ws.clone());
        (ctx, ws)
    }

    /// 回归：扫描是只读的——工作区里没有 `.pointer/plugins` 时既不创建目录，也不报错。
    #[test]
    fn discovery_does_not_create_workspace_plugins_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctx, ws) = test_ctx(tmp.path());
        let plugins_dir = ws.join(WORKSPACE_PLUGINS_DIR_NAME);
        assert!(!plugins_dir.exists(), "夹具前提：工作区里没有插件目录");

        let found = discover_plugin_dirs(&ctx).expect("discovery must not fail");

        assert!(found.is_empty(), "没有插件时不该发现任何目录: {found:?}");
        assert!(
            !plugins_dir.exists(),
            "只读扫描不该创建工作区插件目录 {}",
            plugins_dir.display()
        );
        // `workspace_plugins_dir` 本身也只解析路径，不落盘。
        let resolved = workspace_plugins_dir(&ctx).expect("workspace plugins path");
        assert_eq!(resolved, plugins_dir);
        assert!(!resolved.exists(), "解析路径不该创建目录");
    }

    /// 工作区里已有 `.pointer/plugins/<id>/pointer-plugin.toml` 时仍能发现（作用域 = workspace）。
    #[test]
    fn discovery_finds_workspace_plugin_when_present() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctx, ws) = test_ctx(tmp.path());
        let plugin_dir = ws
            .join(WORKSPACE_PLUGINS_DIR_NAME)
            .join("com.example.ws");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join(PLUGIN_MANIFEST_FILE),
            "[plugin]\nid = \"com.example.ws\"\nname = \"工作区插件\"\nversion = \"1.0.0\"\napi_version = \"v1\"\n",
        )
        .unwrap();

        let found = discover_plugin_dirs(&ctx).expect("discovery must not fail");

        assert_eq!(found, vec![(plugin_dir, PluginScope::Workspace)]);
    }
}
