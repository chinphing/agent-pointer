//! 连接器运行时：MCP 连接/工具注册与占位符解析（设计文档 §3）。
//!
//! - 占位符：`headers` / `env` 同时支持 `${secrets.NAME}` 与 `${NAME}`；
//!   值来源优先用户状态里的 `headerOverrides` / `envOverrides`，其次 `secret_store`
//!   （scope = `connector:<id>`）。任一占位符缺失即整体失败（fail closed），
//!   绝不把未解析的 `${...}` 原样发给远端或子进程。
//! - 工具名：`mcp__<connector>__<tool>`，按 OpenAI wire 名规则合法化（只保留
//!   `[A-Za-z0-9_-]`，超长截断加哈希）；`disabledTools` 按原始工具名过滤；
//!   `timeout` 透传到 `tools/call`。

use super::manifest::{CommandLines, ConnectorMcpServer, ConnectorPackage};
use crate::plugins::manifest::{McpServerDecl, McpToolPolicy};
use crate::plugins::mcp::{
    filter_mcp_tools, resolve_mcp_tool_needs_approval, resolve_mcp_tool_risk, truncate_mcp_output,
    McpClient, McpToolInfo,
};
use crate::tools::{ToolEntry, ToolHandler, ToolRegistry};
use anyhow::{anyhow, Result};
use parking_lot::RwLock;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// 连接器工具注册时的 `plugin_id` 前缀（`connector:<connector-id>`）。
pub const CONNECTOR_PLUGIN_PREFIX: &str = "connector:";
/// OpenAI 函数名上限。
const MAX_WIRE_NAME_LEN: usize = 64;
/// 未声明 timeout 时 `tools/call` 的默认超时（与插件 MCP 一致）。
const DEFAULT_CONNECTOR_CALL_TIMEOUT_MS: u64 = 30_000;

/// 连接器包目录环境变量（`${CONNECTOR_DIR}` 占位符也替换成该路径）。
pub const CONNECTOR_DIR_ENV: &str = "CONNECTOR_DIR";
/// 平台控制面地址环境变量。
pub const POINTER_API_BASE_ENV: &str = "POINTER_API_BASE";
/// `pointer-admin` 登录态文件环境变量。
pub const POINTER_ADMIN_TOKEN_FILE_ENV: &str = "POINTER_ADMIN_TOKEN_FILE";
/// 随包系统连接器 `pointer-admin` 的 id。
pub const POINTER_ADMIN_CONNECTOR_ID: &str = "pointer-admin";

/// `pointer-admin` 登录态文件在环境内的默认位置：
/// `{home}/.pointer/connectors/pointer-admin/auth.json`。
pub fn pointer_admin_token_file(home_root: &Path) -> PathBuf {
    home_root
        .join(".pointer")
        .join("connectors")
        .join(POINTER_ADMIN_CONNECTOR_ID)
        .join("auth.json")
}

/// 连接器 CLI / MCP 子进程的公共环境变量：
/// `CONNECTOR_DIR`、`POINTER_API_BASE`，以及 `pointer-admin` 的 `POINTER_ADMIN_TOKEN_FILE`。
///
/// `pkg_dir` / `home_root` 统一用当前用户会话环境的路径（CLI status / auth / logout /
/// install 都在会话环境内执行；local 档位下该环境即宿主）。
pub fn connector_env_map(
    connector_id: &str,
    pkg_dir: &Path,
    home_root: &Path,
    api_base: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if !pkg_dir.as_os_str().is_empty() {
        env.insert(
            CONNECTOR_DIR_ENV.to_string(),
            pkg_dir.to_string_lossy().into_owned(),
        );
    }
    let base = api_base.trim().trim_end_matches('/');
    if !base.is_empty() {
        env.insert(POINTER_API_BASE_ENV.to_string(), base.to_string());
    }
    if connector_id == POINTER_ADMIN_CONNECTOR_ID {
        env.insert(
            POINTER_ADMIN_TOKEN_FILE_ENV.to_string(),
            pointer_admin_token_file(home_root)
                .to_string_lossy()
                .into_owned(),
        );
    }
    env
}

/// 按平台 + 包目录解析 stdio MCP server 的启动命令与参数。
///
/// - `commandByPlatform` 字符串形式：拆成「命令 + 前缀参数」，再拼 `server.args`；
/// - `commandByPlatform` 数组形式：完整 argv（首项命令、其余参数，不再拼 `server.args`）；
/// - 平台不匹配时回退 `command` / `args`；
/// - 命令与参数里的 `${CONNECTOR_DIR}` 替换为 `connector_dir`。
pub fn resolve_server_command(
    server: &ConnectorMcpServer,
    platform: &str,
    connector_dir: Option<&Path>,
) -> (String, Vec<String>) {
    let dir = connector_dir.map(|d| d.to_string_lossy().into_owned());
    let subst = |raw: &str| -> String {
        match &dir {
            Some(d) => raw.replace("${CONNECTOR_DIR}", d),
            None => raw.to_string(),
        }
    };
    let base_args = || server.args.iter().map(|a| subst(a)).collect::<Vec<_>>();
    match server.command_for_platform(platform) {
        Some(CommandLines::One(line)) => {
            let mut parts = line.split_whitespace();
            let command = parts.next().unwrap_or("").to_string();
            let mut args: Vec<String> = parts.map(subst).collect();
            args.extend(base_args());
            (subst(&command), args)
        }
        Some(CommandLines::Many(argv)) => {
            let mut iter = argv.iter();
            let command = iter.next().cloned().unwrap_or_default();
            let rest: Vec<String> = iter.map(|p| subst(p)).collect();
            if rest.is_empty() {
                (subst(&command), base_args())
            } else {
                (subst(&command), rest)
            }
        }
        None => (
            subst(server.command.as_deref().unwrap_or("")),
            base_args(),
        ),
    }
}

/// 连接器在 `McpSessionManager` 里的会话 key（`connector:<id>`，不含用户维度）。
///
/// 仅用于展示 / 密钥 scope / doc_source；运行态会话 key 必须用
/// [`connector_session_key_for`] 带上当前会话用户，避免多用户串号。
pub fn connector_session_key(connector_id: &str) -> String {
    format!("{CONNECTOR_PLUGIN_PREFIX}{connector_id}")
}

/// 按会话用户隔离的连接器运行态 key：`connector:<user-key>:<connector-id>`。
///
/// 用作 `McpSessionManager` 会话 key、`ToolRegistry` 的 `plugin_id` 与工具可见性过滤前缀。
pub fn connector_session_key_for(session_user_id: &str, connector_id: &str) -> String {
    format!(
        "{}{}",
        connector_plugin_prefix_for(session_user_id),
        connector_id
    )
}

/// 某会话用户的连接器 `plugin_id` 前缀：`connector:<user-key>:`。
pub fn connector_plugin_prefix_for(session_user_id: &str) -> String {
    format!(
        "{CONNECTOR_PLUGIN_PREFIX}{}:",
        crate::user_key::user_key(session_user_id)
    )
}

/// `secret_store` 里连接器密钥的作用域 id。
pub fn connector_secret_scope(connector_id: &str) -> String {
    connector_session_key(connector_id)
}

/// 每个会话 key + server 对应的活动 MCP client（handler 按当前调用用户查找，不捕获单一全局 client）。
fn connector_clients() -> &'static RwLock<HashMap<String, Arc<McpClient>>> {
    static CLIENTS: OnceLock<RwLock<HashMap<String, Arc<McpClient>>>> = OnceLock::new();
    CLIENTS.get_or_init(|| RwLock::new(HashMap::new()))
}

fn client_registry_key(session_key: &str, server_key: &str) -> String {
    format!("{session_key}|{server_key}")
}

fn register_connector_client(session_key: &str, server_key: &str, client: Arc<McpClient>) {
    connector_clients()
        .write()
        .insert(client_registry_key(session_key, server_key), client);
}

/// 注销某会话 key 下所有 server 的 MCP client（用户禁用 / 重新装配前调用）。
pub fn forget_connector_clients(session_key: &str) {
    let prefix = format!("{session_key}|");
    connector_clients()
        .write()
        .retain(|key, _| !key.starts_with(&prefix));
}

/// 占位符取值来源。
pub trait PlaceholderResolver {
    fn resolve(&self, name: &str) -> Option<String>;
}

/// 内存映射解析器（测试 / 显式覆盖）。
#[derive(Debug, Clone, Default)]
pub struct PlaceholderMap {
    pub values: HashMap<String, String>,
}

impl PlaceholderResolver for PlaceholderMap {
    fn resolve(&self, name: &str) -> Option<String> {
        self.values.get(name).cloned()
    }
}

/// 生产解析器：用户状态覆盖（headerOverrides / envOverrides）→ `secret_store`
/// （scope = `connector:<id>`）。
pub struct StorePlaceholderResolver<'a> {
    pub session_user_id: &'a str,
    pub connector_id: &'a str,
    pub header_overrides: &'a HashMap<String, String>,
    pub env_overrides: &'a HashMap<String, String>,
}

impl PlaceholderResolver for StorePlaceholderResolver<'_> {
    fn resolve(&self, name: &str) -> Option<String> {
        if let Some(v) = self
            .header_overrides
            .get(name)
            .or_else(|| self.env_overrides.get(name))
        {
            return Some(v.clone());
        }
        let scope = connector_secret_scope(self.connector_id);
        match crate::secret_store::get_secret(self.session_user_id, &scope, name) {
            Ok(Some(v)) => Some(v),
            Ok(None) => None,
            Err(e) => {
                log::warn!(
                    "connector {}: 读取密钥 {name} 失败: {e:#}",
                    self.connector_id
                );
                None
            }
        }
    }
}

/// 解析一段文本里的 `${NAME}` / `${secrets.NAME}` 占位符。
///
/// 缺失任一变量或占位符未闭合 → 返回错误（fail closed）。
pub fn resolve_placeholders(raw: &str, resolver: &dyn PlaceholderResolver) -> Result<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut missing: Vec<String> = Vec::new();
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = start + 2;
        let Some(end_rel) = rest[after..].find('}') else {
            return Err(anyhow!("占位符未闭合: {}", &rest[start..]));
        };
        let inner = rest[after..after + end_rel].trim();
        let name = inner.strip_prefix("secrets.").unwrap_or(inner).trim();
        if name.is_empty() {
            return Err(anyhow!("占位符变量名为空: ${{{inner}}}"));
        }
        match resolver.resolve(name) {
            Some(v) => out.push_str(&v),
            None => missing.push(name.to_string()),
        }
        rest = &rest[after + end_rel + 1..];
    }
    out.push_str(rest);
    if !missing.is_empty() {
        missing.sort();
        missing.dedup();
        return Err(anyhow!("缺少占位符变量: {}", missing.join(", ")));
    }
    Ok(out)
}

/// 解析整张 map 的值（键不参与解析）。
pub fn resolve_map(
    map: &HashMap<String, String>,
    resolver: &dyn PlaceholderResolver,
) -> Result<HashMap<String, String>> {
    let mut out = HashMap::with_capacity(map.len());
    for (k, v) in map {
        let resolved =
            resolve_placeholders(v, resolver).map_err(|e| anyhow!("变量 `{k}`: {e}"))?;
        out.insert(k.clone(), resolved);
    }
    Ok(out)
}

/// 把组件名合法化为 wire 名片段：只保留 `[A-Za-z0-9_-]`，其余转 `_` 并压缩。
fn sanitize_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_underscore = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            if pending_underscore && !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            pending_underscore = false;
            out.push(c);
        } else {
            pending_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        "tool".to_string()
    } else {
        out
    }
}

/// 连接器 MCP 工具的 wire 名：`mcp__<connector>__<tool>`。
///
/// 超过 64 字符时保留前缀并追加 8 位 SHA-256 摘要，保证确定且合法。
pub fn connector_tool_name(connector_id: &str, tool: &str) -> String {
    let raw = format!(
        "mcp__{}__{}",
        sanitize_component(connector_id),
        sanitize_component(tool)
    );
    if raw.len() <= MAX_WIRE_NAME_LEN {
        return raw;
    }
    let digest = Sha256::digest(raw.as_bytes());
    let suffix: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    let keep = MAX_WIRE_NAME_LEN - 1 - suffix.len();
    let mut truncated: String = raw.chars().take(keep).collect();
    truncated.push('_');
    truncated.push_str(&suffix);
    truncated
}

/// 准备好的连接器 MCP server（已解析占位符，可直接连接）。
#[derive(Debug, Clone)]
pub struct PreparedConnectorMcp {
    pub connector_id: String,
    pub server_key: String,
    /// 传给 `McpClient` 的声明（`name` 用 server key；工具命名用 connector id）。
    pub decl: McpServerDecl,
    /// stdio 子进程环境（已解析）。
    pub process_env: Vec<(String, String)>,
    pub disabled_tools: HashSet<String>,
    /// 工具白名单（原始工具名；非空时只保留名单内工具）。
    pub enabled_tools: Vec<String>,
    /// server 默认审批模式。
    pub default_tools_approval_mode: Option<String>,
    /// per-tool 策略（原始工具名 → 策略）。
    pub tools: HashMap<String, McpToolPolicy>,
    /// 工具输出 token 上限（约 4 字符/token）。
    pub output_token_limit: Option<usize>,
    pub timeout: Option<Duration>,
}

/// 把 `mcp.json` 的 server 声明 + 占位符解析结果装配成可连接的 [`PreparedConnectorMcp`]。
///
/// `oauth_token` 存在时自动加 `Authorization: Bearer <token>`。不带包目录与额外运行环境，
/// 供纯声明装配与单测使用；真实连接走 [`prepare_connector_mcp_with_env`]。
pub fn prepare_connector_mcp(
    connector_id: &str,
    server_key: &str,
    server: &ConnectorMcpServer,
    resolver: &dyn PlaceholderResolver,
    oauth_token: Option<&str>,
) -> Result<PreparedConnectorMcp> {
    prepare_connector_mcp_inner(
        connector_id,
        None,
        server_key,
        server,
        resolver,
        oauth_token,
        &BTreeMap::new(),
        super::cli::current_platform(),
    )
}

/// 同 [`prepare_connector_mcp`]，但带上包目录（替换 `${CONNECTOR_DIR}` / `commandByPlatform`）
/// 与连接器运行环境变量（`CONNECTOR_DIR`、`POINTER_API_BASE`、`POINTER_ADMIN_TOKEN_FILE`）。
pub fn prepare_connector_mcp_with_env(
    connector_id: &str,
    pkg_dir: &Path,
    server_key: &str,
    server: &ConnectorMcpServer,
    resolver: &dyn PlaceholderResolver,
    oauth_token: Option<&str>,
    runtime_env: &BTreeMap<String, String>,
    platform: &str,
) -> Result<PreparedConnectorMcp> {
    prepare_connector_mcp_inner(
        connector_id,
        Some(pkg_dir),
        server_key,
        server,
        resolver,
        oauth_token,
        runtime_env,
        platform,
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_connector_mcp_inner(
    connector_id: &str,
    pkg_dir: Option<&Path>,
    server_key: &str,
    server: &ConnectorMcpServer,
    resolver: &dyn PlaceholderResolver,
    oauth_token: Option<&str>,
    runtime_env: &BTreeMap<String, String>,
    platform: &str,
) -> Result<PreparedConnectorMcp> {
    let transport = if server.is_stdio() {
        "stdio"
    } else if server.is_http() {
        "http"
    } else {
        return Err(anyhow!(
            "连接器 `{connector_id}` server `{server_key}` 无法判定传输类型"
        ));
    };

    // 请求头：staticHeaders 打底，headers 覆盖。
    let mut header_map: HashMap<String, String> = HashMap::new();
    for (k, v) in &server.static_headers {
        header_map.insert(k.clone(), v.clone());
    }
    for (k, v) in &server.headers {
        header_map.insert(k.clone(), v.clone());
    }
    let mut headers = resolve_map(&header_map, resolver)?;
    if let Some(token) = oauth_token {
        headers.insert("Authorization".to_string(), format!("Bearer {token}"));
    }

    // 环境变量：staticEnv 打底，env 覆盖，连接器运行环境最后覆盖（不参与占位符解析）。
    let mut env_map: HashMap<String, String> = HashMap::new();
    for (k, v) in &server.static_env {
        env_map.insert(k.clone(), v.clone());
    }
    for (k, v) in &server.env {
        env_map.insert(k.clone(), v.clone());
    }
    let mut env = resolve_map(&env_map, resolver)?;
    for (k, v) in runtime_env {
        env.insert(k.clone(), v.clone());
    }

    let mut process_env: Vec<(String, String)> = env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    process_env.sort();

    let (command, args) = if transport == "stdio" {
        resolve_server_command(server, platform, pkg_dir)
    } else {
        (server.command.clone().unwrap_or_default(), server.args.clone())
    };
    let url = match server.url.as_deref() {
        Some(raw) => Some(
            resolve_placeholders(raw, resolver)
                .map_err(|e| anyhow!("URL: {e}"))?,
        ),
        None => None,
    };

    let disabled_tools: HashSet<String> = server
        .disabled_tools
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let enabled_tools: Vec<String> = server
        .enabled_tools
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let decl = McpServerDecl {
        name: server_key.to_string(),
        transport: transport.to_string(),
        command,
        args,
        env: env.clone(),
        url,
        headers: if headers.is_empty() {
            None
        } else {
            Some(headers)
        },
        enabled_tools: enabled_tools.clone(),
        disabled_tools: disabled_tools.iter().cloned().collect(),
        default_tools_approval_mode: server.default_tools_approval_mode.clone(),
        tools: server.tools.clone(),
        output_token_limit: server.output_token_limit,
        timeout: server.timeout,
    };
    let timeout = server.timeout.map(Duration::from_millis);
    Ok(PreparedConnectorMcp {
        connector_id: connector_id.to_string(),
        server_key: server_key.to_string(),
        decl,
        process_env,
        disabled_tools,
        enabled_tools,
        default_tools_approval_mode: server.default_tools_approval_mode.clone(),
        tools: server.tools.clone(),
        output_token_limit: server.output_token_limit,
        timeout,
    })
}

/// 过滤 `disabledTools`（按原始工具名精确匹配）。
pub fn filter_enabled_tools(
    tools: Vec<McpToolInfo>,
    disabled: &HashSet<String>,
) -> Vec<McpToolInfo> {
    let disabled: Vec<String> = disabled.iter().cloned().collect();
    filter_mcp_tools(tools, &[], &disabled, &HashMap::new())
}

/// 连接器 MCP 刷新钩子 key：`connector:{user_key}:{connector_id}:{server}`。
pub fn connector_mcp_refresh_hook_key(
    session_user_id: &str,
    connector_id: &str,
    server: &str,
) -> String {
    format!(
        "connector:{}:{}:{}",
        crate::user_key::user_key(session_user_id),
        connector_id,
        server
    )
}

/// 按当前用户注册过滤后的连接器 MCP 工具（激活与 `list_changed` 刷新共用）。
fn register_connector_tools(
    tools: &ToolRegistry,
    session_user_id: &str,
    prepared: &PreparedConnectorMcp,
    enabled: Vec<McpToolInfo>,
) {
    let call_timeout = prepared
        .timeout
        .unwrap_or(Duration::from_millis(DEFAULT_CONNECTOR_CALL_TIMEOUT_MS));
    let output_token_limit = prepared.output_token_limit;
    for info in enabled {
        if info.name.trim().is_empty() {
            continue;
        }
        let original = info.name.clone();
        let wire_name = connector_tool_name(&prepared.connector_id, &original);
        let doc_source: std::borrow::Cow<'static, str> = std::borrow::Cow::Owned(format!(
            "{}:mcp:{}:{}",
            connector_session_key(&prepared.connector_id),
            prepared.server_key,
            original
        ));
        let description = if info.description.trim().is_empty() {
            format!("{original}（MCP {}）", prepared.server_key)
        } else {
            info.description.trim().to_string()
        };
        let aliases = vec![
            original.clone(),
            format!("mcp.{}.{}", prepared.connector_id, original),
            format!("mcp.{}.{}", prepared.server_key, original),
        ];
        let policy = prepared.tools.get(original.trim());
        let risk_level = resolve_mcp_tool_risk(&info, policy);
        let needs_approval = resolve_mcp_tool_needs_approval(
            &info,
            policy,
            prepared.default_tools_approval_mode.as_deref(),
        );
        let connector_id = prepared.connector_id.clone();
        let server_key = prepared.server_key.clone();
        let tool_name = original.clone();
        let plugin_id = connector_session_key(&prepared.connector_id);
        let handler: ToolHandler = Arc::new(move |ctx, args| {
            let uid = crate::tools::context::current_tool_context()
                .map(|tc| tc.session_user_id().to_string())
                .unwrap_or_else(|| ctx.user_id().to_string());
            let key = client_registry_key(
                &connector_session_key_for(&uid, &connector_id),
                &server_key,
            );
            let client = connector_clients()
                .read()
                .get(&key)
                .cloned()
                .ok_or_else(|| {
                    anyhow!("连接器 `{connector_id}` 在当前会话未启用或 MCP 会话尚未就绪")
                })?;
            let out = client.call_tool_with_timeout(&tool_name, args, call_timeout)?;
            Ok(truncate_mcp_output(out, output_token_limit))
        });
        let mut entry = ToolEntry::new(
            wire_name,
            doc_source,
            risk_level,
            needs_approval,
            description,
            handler,
        )
        .with_plugin_id(plugin_id)
        .with_force_approval(needs_approval);
        if let Some(schema) = info.input_schema {
            entry = entry.with_schema(schema);
        }
        tools.register_connector_tool_deferred(entry, session_user_id, &aliases);
    }
}

/// `notifications/tools/list_changed` 后的连接器 MCP server 刷新：
///
/// 只重新拉取并替换「当前用户 + 当前连接器 + 当前 server」的工具，其他用户
/// （以及同用户其他 server）的工具与 `connector_owners` 归属保持不变；
/// 失败只 warn，保留现有工具。
pub fn refresh_connector_mcp_server_tools(
    tools: &ToolRegistry,
    session_user_id: &str,
    prepared: &PreparedConnectorMcp,
    client: &Arc<McpClient>,
) {
    if !client.take_tools_changed() {
        return;
    }
    let all_tools = match client.list_tools() {
        Ok(t) => t,
        Err(e) => {
            log::warn!(
                "connector {}: server `{}` 刷新 tools/list 失败，保留现有工具: {e:#}",
                prepared.connector_id,
                prepared.server_key
            );
            return;
        }
    };
    let disabled_vec: Vec<String> = prepared.disabled_tools.iter().cloned().collect();
    let enabled = filter_mcp_tools(
        all_tools,
        &prepared.enabled_tools,
        &disabled_vec,
        &prepared.tools,
    );
    tools.unregister_connector_server_by_user(
        session_user_id,
        &prepared.connector_id,
        &prepared.server_key,
    );
    let session_key = connector_session_key_for(session_user_id, &prepared.connector_id);
    register_connector_client(&session_key, &prepared.server_key, client.clone());
    register_connector_tools(tools, session_user_id, prepared, enabled);
    log::info!(
        "connector {}: server `{}` 工具列表已刷新（用户 {session_user_id}）",
        prepared.connector_id,
        prepared.server_key
    );
}

/// 连接一个连接器 MCP server、列出工具并注册到 `ToolRegistry`。
///
/// 工具名 `mcp__<connector>__<tool>`；同名条目跨用户共享，`plugin_id` 为
/// `connector:<connector-id>`，启用归属记在 `ToolRegistry` 的 owner 表里；
/// doc_source 仍为 `connector:<connector-id>:mcp:<server>:<tool>`。
///
/// 工具 handler 不捕获单一全局 client：它按当前调用的会话用户查表取 client，
/// 因此 A / B 同时启用同一连接器时各自只会用到自己的 MCP 会话。
pub fn activate_prepared_connector_mcp(
    tools: &ToolRegistry,
    session_user_id: &str,
    prepared: &PreparedConnectorMcp,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<Vec<Arc<McpClient>>> {
    let session_key = connector_session_key_for(session_user_id, &prepared.connector_id);
    let client = if prepared.decl.transport == "http" {
        McpClient::connect_http(&session_key, &prepared.decl)
    } else {
        McpClient::connect_stdio_prepared(
            &session_key,
            &prepared.decl.command,
            &prepared.decl,
            env,
            prepared.process_env.clone(),
        )
    }?;
    let all_tools = client.list_tools()?;
    let disabled_vec: Vec<String> = prepared.disabled_tools.iter().cloned().collect();
    let enabled = filter_mcp_tools(
        all_tools,
        &prepared.enabled_tools,
        &disabled_vec,
        &prepared.tools,
    );
    register_connector_client(&session_key, &prepared.server_key, client.clone());
    register_connector_tools(tools, session_user_id, prepared, enabled);
    // 注册刷新钩子：该用户该 server 的 client 收到 list_changed 后刷新自身工具。
    let hook_key = connector_mcp_refresh_hook_key(
        session_user_id,
        &prepared.connector_id,
        &prepared.server_key,
    );
    let hook_prepared = prepared.clone();
    let hook_client = client.clone();
    let hook_user = session_user_id.to_string();
    tools.set_mcp_refresh_hook(
        hook_key,
        Arc::new(move |tools| {
            refresh_connector_mcp_server_tools(tools, &hook_user, &hook_prepared, &hook_client);
        }),
    );
    Ok(vec![client])
}

/// 按连接器包 + 解析器准备全部 MCP server 并逐个连接注册。
///
/// `api_base` 为平台控制面地址（注入 `POINTER_API_BASE`；空串时不注入）。
/// 单个 server 失败只记录日志并跳过（与插件 MCP 装配语义一致），返回成功连接的 client。
pub fn activate_connector_mcp(
    tools: &ToolRegistry,
    session_user_id: &str,
    pkg: &ConnectorPackage,
    resolver: &dyn PlaceholderResolver,
    oauth_token: Option<&str>,
    env: &Arc<dyn crate::env::Environment>,
    api_base: &str,
) -> Vec<Arc<McpClient>> {
    let runtime_env = connector_env_map(&pkg.id, &pkg.dir, env.home_root(), api_base);
    let platform = super::cli::current_platform();
    let mut clients = Vec::new();
    for (server_key, server) in pkg.mcp_servers() {
        let prepared = match prepare_connector_mcp_with_env(
            &pkg.id,
            &pkg.dir,
            server_key,
            server,
            resolver,
            oauth_token,
            &runtime_env,
            platform,
        ) {
            Ok(p) => p,
            Err(e) => {
                log::warn!(
                    "connector {}: server `{server_key}` 装配失败（fail closed），跳过: {e:#}",
                    pkg.id
                );
                continue;
            }
        };
        match activate_prepared_connector_mcp(tools, session_user_id, &prepared, env) {
            Ok(mut c) => clients.append(&mut c),
            Err(e) => log::warn!(
                "connector {}: server `{server_key}` 连接/注册失败，跳过: {e:#}",
                pkg.id
            ),
        }
    }
    clients
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver(pairs: &[(&str, &str)]) -> PlaceholderMap {
        PlaceholderMap {
            values: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    #[test]
    fn resolves_secrets_and_plain_placeholders() {
        let r = resolver(&[("API_KEY", "k1"), ("TOKEN", "t1")]);
        let got = resolve_placeholders("Bearer ${secrets.TOKEN} / ${API_KEY}", &r).unwrap();
        assert_eq!(got, "Bearer t1 / k1");
    }

    #[test]
    fn fails_closed_when_placeholder_missing() {
        let r = resolver(&[("API_KEY", "k1")]);
        let err = resolve_placeholders("${API_KEY}:${MISSING_A}:${secrets.MISSING_B}", &r)
            .unwrap_err()
            .to_string();
        assert!(err.contains("MISSING_A"), "unexpected: {err}");
        assert!(err.contains("MISSING_B"), "unexpected: {err}");
        assert!(!err.contains("API_KEY"));
        // 未闭合也拒绝。
        assert!(resolve_placeholders("${API_KEY", &r).is_err());
    }

    #[test]
    fn connector_tool_name_is_legal_openai_name() {
        assert_eq!(
            connector_tool_name("getnote", "search_notes"),
            "mcp__getnote__search_notes"
        );
        assert_eq!(
            connector_tool_name("tencent-map-guide", "guide.create"),
            "mcp__tencent-map-guide__guide_create"
        );
        assert_eq!(
            connector_tool_name("qcc-company", "公司.查询"),
            "mcp__qcc-company__tool"
        );
        let long_tool = format!("mcp__getnote__{}", "x".repeat(80));
        let name = connector_tool_name("getnote", &"x".repeat(80));
        assert!(name.len() <= MAX_WIRE_NAME_LEN, "len={} name={name}", name.len());
        assert!(name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert!(name.starts_with("mcp__getnote__"));
        // 确定性：两次结果一致。
        assert_eq!(name, connector_tool_name("getnote", &"x".repeat(80)));
        assert_ne!(name, long_tool);
    }

    #[test]
    fn prepare_merges_static_headers_and_env_and_fails_closed() {
        let server: ConnectorMcpServer = serde_json::from_str(
            r#"{
                "type":"streamableHttp",
                "url":"https://example.test/mcp",
                "staticHeaders":{"X-Source":"fbs"},
                "headers":{"Authorization":"Bearer ${secrets.TOKEN}"},
                "staticEnv":{"MODE":"prod"},
                "env":{"KEY":"${API_KEY}"},
                "disabledTools":["lebao_drop",""],
                "timeout":60000
            }"#,
        )
        .unwrap();
        let r = resolver(&[("TOKEN", "t1"), ("API_KEY", "k1")]);
        let prepared = prepare_connector_mcp("fbs-connector", "fbs", &server, &r, Some("oauth-tok")).unwrap();
        let headers = prepared.decl.headers.as_ref().unwrap();
        assert_eq!(headers.get("X-Source").map(String::as_str), Some("fbs"));
        assert_eq!(
            headers.get("Authorization").map(String::as_str),
            Some("Bearer oauth-tok")
        );
        let env: HashMap<_, _> = prepared.process_env.iter().cloned().collect();
        assert_eq!(env.get("MODE").map(String::as_str), Some("prod"));
        assert_eq!(env.get("KEY").map(String::as_str), Some("k1"));
        assert!(prepared.disabled_tools.contains("lebao_drop"));
        assert_eq!(prepared.disabled_tools.len(), 1);
        assert_eq!(prepared.timeout, Some(Duration::from_millis(60000)));
        assert_eq!(prepared.decl.transport, "http");

        // 缺密钥 → fail closed。
        let empty = resolver(&[]);
        let err = prepare_connector_mcp("fbs-connector", "fbs", &server, &empty, None).unwrap_err();
        assert!(err.to_string().contains("TOKEN"), "unexpected: {err}");
    }

    #[test]
    fn prepare_resolves_url_placeholders_and_fails_closed() {
        let server: ConnectorMcpServer = serde_json::from_str(
            r#"{
                "type":"streamableHttp",
                "url":"https://example.test/mcp?key=${API_KEY}&lang=${LANG}",
                "headers":{"Authorization":"Bearer ${API_KEY}"}
            }"#,
        )
        .unwrap();
        let r = resolver(&[("API_KEY", "k1"), ("LANG", "zh")]);
        let prepared = prepare_connector_mcp("demo", "srv", &server, &r, None).unwrap();
        assert_eq!(
            prepared.decl.url.as_deref(),
            Some("https://example.test/mcp?key=k1&lang=zh")
        );

        let missing = resolver(&[("API_KEY", "k1")]);
        let err = prepare_connector_mcp("demo", "srv", &server, &missing, None).unwrap_err();
        assert!(err.to_string().contains("LANG"), "unexpected: {err}");
    }

    #[test]
    fn prepare_stdio_server_keeps_command_args() {
        let server: ConnectorMcpServer = serde_json::from_str(
            r#"{"type":"stdio","command":"npx","args":["-y","@zenithspace/nas-connector"],"staticEnv":{"A":"1"}}"#,
        )
        .unwrap();
        let prepared =
            prepare_connector_mcp("zspace-nas", "zspace-nas", &server, &resolver(&[]), None).unwrap();
        assert_eq!(prepared.decl.transport, "stdio");
        assert_eq!(prepared.decl.command, "npx");
        assert_eq!(prepared.decl.args, vec!["-y", "@zenithspace/nas-connector"]);
        assert_eq!(
            prepared.process_env,
            vec![("A".to_string(), "1".to_string())]
        );
    }

    #[test]
    fn disabled_tools_filter_by_original_name() {
        let tools = vec![
            McpToolInfo {
                name: "keep_me".into(),
                description: String::new(),
                input_schema: None,
                annotations: None,
            },
            McpToolInfo {
                name: "lebao_drop".into(),
                description: String::new(),
                input_schema: None,
                annotations: None,
            },
        ];
        let disabled: HashSet<String> = ["lebao_drop".to_string()].into_iter().collect();
        let kept = filter_enabled_tools(tools, &disabled);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name, "keep_me");
    }

    #[test]
    fn prepare_passes_tool_policy_and_output_limit_through() {
        let server: ConnectorMcpServer = serde_json::from_str(
            r#"{
                "type":"streamableHttp",
                "url":"https://example.test/mcp",
                "enabledTools":["echo","write"],
                "disabledTools":["drop"],
                "defaultToolsApprovalMode":"prompt",
                "outputTokenLimit":800,
                "timeout":12000,
                "tools":{"echo":{"approvalMode":"auto","riskLevel":"medium","enabled":true}}
            }"#,
        )
        .unwrap();
        let r = resolver(&[]);
        let prepared = prepare_connector_mcp("demo", "srv", &server, &r, None).unwrap();
        assert_eq!(
            prepared.enabled_tools,
            vec!["echo".to_string(), "write".to_string()]
        );
        assert_eq!(prepared.default_tools_approval_mode.as_deref(), Some("prompt"));
        assert_eq!(prepared.output_token_limit, Some(800));
        assert_eq!(prepared.timeout, Some(Duration::from_millis(12000)));
        assert_eq!(prepared.decl.timeout, Some(12000));
        assert_eq!(prepared.decl.output_token_limit, Some(800));
        assert_eq!(
            prepared.tools.get("echo").unwrap().risk_level.as_deref(),
            Some("medium")
        );
    }

    fn spawn_connector_http_mock(label: &'static str) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let Ok(text) = String::from_utf8(buf) else {
                    continue;
                };
                let mut lines = text.split("\r\n");
                let _method = lines.next().unwrap_or_default();
                let mut content_length = 0usize;
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let body_start = text
                    .find("\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(text.len())
                    .min(text.len());
                let body = text[body_start..]
                    .chars()
                    .take(content_length)
                    .collect::<String>();
                let v: serde_json::Value =
                    serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
                let resp_body = match m {
                    "initialize" => {
                        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#
                            .to_string()
                    }
                    "tools/list" => {
                        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"}}]}}"#
                            .to_string()
                    }
                    "tools/call" => format!(
                        r#"{{"jsonrpc":"2.0","id":3,"result":{{"content":[{{"type":"text","text":"from-{label}"}}]}}}}"#
                    ),
                    _ => String::new(),
                };
                let status = if resp_body.is_empty() { 202 } else { 200 };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}/mcp")
    }

    fn http_prepared(connector_id: &str, url: String) -> PreparedConnectorMcp {
        let server: ConnectorMcpServer = serde_json::from_value(serde_json::json!({
            "type": "streamableHttp",
            "url": url,
        }))
        .unwrap();
        prepare_connector_mcp(
            connector_id,
            "getnote",
            &server,
            &resolver(&[]),
            None,
        )
        .unwrap()
    }

    #[test]
    fn two_users_same_connector_share_tool_and_route_to_own_client() {
        let dir = tempfile::tempdir().unwrap();
        let env: Arc<dyn crate::env::Environment> = Arc::new(crate::env::LocalEnv::with_roots(
            dir.path().join("workspace"),
            dir.path().join("skills"),
            dir.path(),
        ));
        let tools = ToolRegistry::new();
        let prepared_a = http_prepared("getnote", spawn_connector_http_mock("A"));
        let prepared_b = http_prepared("getnote", spawn_connector_http_mock("B"));
        let _clients_a =
            activate_prepared_connector_mcp(&tools, "alice", &prepared_a, &env).unwrap();
        let _clients_b =
            activate_prepared_connector_mcp(&tools, "bob", &prepared_b, &env).unwrap();

        let name = "mcp__getnote__echo".to_string();
        assert_eq!(tools.connector_tool_names_for("alice"), vec![name.clone()]);
        assert_eq!(tools.connector_tool_names_for("bob"), vec![name.clone()]);
        assert_eq!(tools.list_defs().iter().filter(|d| d.name == name).count(), 1);

        let session_a =
            crate::env::SessionEnv::open_roots("alice", dir.path(), dir.path(), dir.path())
                .unwrap();
        let session_b =
            crate::env::SessionEnv::open_roots("bob", dir.path(), dir.path(), dir.path())
                .unwrap();
        let ctx_a =
            crate::tools::context::ToolContext::new("conv-a", "alice", session_a, dir.path());
        let ctx_b =
            crate::tools::context::ToolContext::new("conv-b", "bob", session_b, dir.path());
        assert_eq!(
            tools.invoke(&ctx_a, &name, serde_json::json!({})).unwrap(),
            "from-A"
        );
        assert_eq!(
            tools.invoke(&ctx_b, &name, serde_json::json!({})).unwrap(),
            "from-B"
        );

        // B 禁用只移除 B 的归属和 B 的 client，A 不受影响。
        let key_b = connector_session_key_for("bob", "getnote");
        tools.unregister_connector_by_user("bob", "getnote");
        forget_connector_clients(&key_b);
        assert!(tools.connector_tool_names_for("bob").is_empty());
        assert_eq!(tools.connector_tool_names_for("alice"), vec![name.clone()]);
        assert_eq!(
            tools.invoke(&ctx_a, &name, serde_json::json!({})).unwrap(),
            "from-A"
        );

        let key_a = connector_session_key_for("alice", "getnote");
        tools.unregister_connector_by_user("alice", "getnote");
        forget_connector_clients(&key_a);
        assert!(tools.connector_tool_names_for("alice").is_empty());
        assert!(tools.get_def(&name).is_none());
    }

    #[test]
    fn activate_connector_applies_filter_risk_approval_and_output_limit() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let Ok(text) = String::from_utf8(buf) else {
                    continue;
                };
                let mut lines = text.split("\r\n");
                let _method = lines.next().unwrap_or_default();
                let mut content_length = 0usize;
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let body_start = text
                    .find("\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(text.len())
                    .min(text.len());
                let body = text[body_start..]
                    .chars()
                    .take(content_length)
                    .collect::<String>();
                let v: serde_json::Value =
                    serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
                let resp_body = match m {
                    "initialize" => r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#.to_string(),
                    "tools/list" => r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"},"annotations":{"destructiveHint":true}},{"name":"read","description":"read","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":false}},{"name":"hidden","description":"hidden","inputSchema":{"type":"object"}},{"name":"drop","description":"drop","inputSchema":{"type":"object"}}]}}"#.to_string(),
                    "tools/call" => {
                        let long = "y".repeat(200);
                        format!(r#"{{"jsonrpc":"2.0","id":3,"result":{{"content":[{{"type":"text","text":"{long}"}}]}}}}"#)
                    }
                    _ => String::new(),
                };
                let status = if resp_body.is_empty() { 202 } else { 200 };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let server: ConnectorMcpServer = serde_json::from_value(serde_json::json!({
            "type": "streamableHttp",
            "url": format!("http://{addr}/mcp"),
            "enabledTools": ["echo", "read", "hidden", "drop"],
            "disabledTools": ["drop"],
            "outputTokenLimit": 5,
            "tools": {"hidden": {"enabled": false}}
        }))
        .unwrap();
        let prepared = prepare_connector_mcp("demo", "srv", &server, &resolver(&[]), None).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let env: Arc<dyn crate::env::Environment> = Arc::new(crate::env::LocalEnv::with_roots(
            dir.path().join("workspace"),
            dir.path().join("skills"),
            dir.path(),
        ));
        let tools = ToolRegistry::new();
        let clients =
            activate_prepared_connector_mcp(&tools, "alice", &prepared, &env).unwrap();

        let mut names = tools.connector_tool_names_for("alice");
        names.sort();
        assert_eq!(
            names,
            vec![
                "mcp__demo__echo".to_string(),
                "mcp__demo__read".to_string()
            ]
        );
        // destructiveHint → high + 强制审批。
        assert_eq!(
            tools.tool_risk_level("mcp__demo__echo").as_deref(),
            Some("high")
        );
        assert!(tools.tool_forces_approval("mcp__demo__echo"));
        // readOnlyHint=false → medium，不强制审批。
        assert_eq!(
            tools.tool_risk_level("mcp__demo__read").as_deref(),
            Some("medium")
        );
        assert!(!tools.tool_forces_approval("mcp__demo__read"));

        let session =
            crate::env::SessionEnv::open_roots("alice", dir.path(), dir.path(), dir.path())
                .unwrap();
        let ctx = crate::tools::context::ToolContext::new(
            "conv-x",
            "alice",
            session,
            dir.path(),
        );
        let out = tools
            .invoke(&ctx, "mcp__demo__echo", serde_json::json!({}))
            .unwrap();
        assert!(out.starts_with(&"y".repeat(20)), "out={out}");
        assert!(out.contains("output_token_limit=5"), "out={out}");

        tools.unregister_connector_by_user("alice", "demo");
        forget_connector_clients(&connector_session_key_for("alice", "demo"));
        drop(clients);
    }

    /// 第一次 `tools/list` 返回 `echo`，之后返回 `echo2`（模拟 list_changed 后工具变化）。
    /// 返回 (url, tools/list 调用次数)。
    fn spawn_connector_http_mock_dynamic(
        label: &'static str,
    ) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read as _, Write as _};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let list_calls = Arc::new(AtomicUsize::new(0));
        let list_calls_c = list_calls.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let Ok(text) = String::from_utf8(buf) else {
                    continue;
                };
                let mut lines = text.split("\r\n");
                let _method = lines.next().unwrap_or_default();
                let mut content_length = 0usize;
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let body_start = text
                    .find("\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(text.len())
                    .min(text.len());
                let body = text[body_start..]
                    .chars()
                    .take(content_length)
                    .collect::<String>();
                let v: serde_json::Value =
                    serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
                let resp_body = match m {
                    "initialize" => {
                        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#
                            .to_string()
                    }
                    "tools/list" => {
                        let n = list_calls_c.fetch_add(1, Ordering::SeqCst);
                        let tool = if n == 0 { "echo" } else { "echo2" };
                        format!(
                            r#"{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"{tool}","description":"{tool}","inputSchema":{{"type":"object"}}}}]}}}}"#
                        )
                    }
                    "tools/call" => format!(
                        r#"{{"jsonrpc":"2.0","id":3,"result":{{"content":[{{"type":"text","text":"from-{label}"}}]}}}}"#
                    ),
                    _ => String::new(),
                };
                let status = if resp_body.is_empty() { 202 } else { 200 };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (format!("http://{addr}/mcp"), list_calls)
    }

    #[test]
    fn list_changed_refresh_is_isolated_per_user_and_cleans_hooks() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let env: Arc<dyn crate::env::Environment> = Arc::new(crate::env::LocalEnv::with_roots(
            dir.path().join("workspace"),
            dir.path().join("skills"),
            dir.path(),
        ));
        let tools = ToolRegistry::new();
        let (url_a, calls_a) = spawn_connector_http_mock_dynamic("A");
        let prepared_a = http_prepared("dynnote", url_a);
        let prepared_b = http_prepared("dynnote", spawn_connector_http_mock("B"));
        let clients_a =
            activate_prepared_connector_mcp(&tools, "carol", &prepared_a, &env).unwrap();
        let _clients_b =
            activate_prepared_connector_mcp(&tools, "dave", &prepared_b, &env).unwrap();

        let echo = "mcp__dynnote__echo".to_string();
        let echo2 = "mcp__dynnote__echo2".to_string();
        assert_eq!(tools.connector_tool_names_for("carol"), vec![echo.clone()]);
        assert_eq!(tools.connector_tool_names_for("dave"), vec![echo.clone()]);
        assert_eq!(tools.mcp_refresh_hook_keys().len(), 2);
        let hook_a = connector_mcp_refresh_hook_key("carol", "dynnote", "getnote");
        let hook_b = connector_mcp_refresh_hook_key("dave", "dynnote", "getnote");
        assert!(tools.mcp_refresh_hook_keys().contains(&hook_a));
        assert!(tools.mcp_refresh_hook_keys().contains(&hook_b));

        // 无通知：不重新拉取。
        tools.refresh_mcp_tools_if_changed();
        assert_eq!(calls_a.load(Ordering::SeqCst), 1);

        // carol 的 client 收到 list_changed：只刷新 carol，dave 保持不变。
        clients_a[0].mark_tools_changed();
        tools.refresh_mcp_tools_if_changed();
        assert_eq!(calls_a.load(Ordering::SeqCst), 2);
        assert_eq!(tools.connector_tool_names_for("carol"), vec![echo2.clone()]);
        assert_eq!(tools.connector_tool_names_for("dave"), vec![echo.clone()]);
        // 共享 wire 名条目：dave 仍引用 echo，carol 新增 echo2。
        assert!(tools.get_def(&echo).is_some());
        assert!(tools.get_def(&echo2).is_some());
        // 刷新后钩子仍在。
        assert!(tools.mcp_refresh_hook_keys().contains(&hook_a));

        // 禁用 carol：只移除 carol 的钩子与归属，dave 不受影响。
        tools.unregister_connector_by_user("carol", "dynnote");
        assert_eq!(tools.mcp_refresh_hook_keys(), vec![hook_b.clone()]);
        assert!(tools.connector_tool_names_for("carol").is_empty());
        assert_eq!(tools.connector_tool_names_for("dave"), vec![echo]);

        tools.unregister_connector_by_user("dave", "dynnote");
        assert!(tools.mcp_refresh_hook_keys().is_empty());
        forget_connector_clients(&connector_session_key_for("carol", "dynnote"));
        forget_connector_clients(&connector_session_key_for("dave", "dynnote"));
        drop(clients_a);
    }

    #[test]
    fn resolve_server_command_uses_platform_override_and_connector_dir() {
        let server: ConnectorMcpServer = serde_json::from_str(
            r#"{
                "type":"stdio","command":"python3",
                "commandByPlatform":{
                    "darwin":"python3",
                    "win32":"py -3",
                    "linux":["python3","${CONNECTOR_DIR}/server.py","mcp"]
                },
                "args":["${CONNECTOR_DIR}/server.py","mcp"]
            }"#,
        )
        .unwrap();
        let dir = Path::new("/opt/pointer/pointer-admin");
        let script = "/opt/pointer/pointer-admin/server.py".to_string();

        let (cmd, args) = resolve_server_command(&server, "darwin", Some(dir));
        assert_eq!(cmd, "python3");
        assert_eq!(args, vec![script.clone(), "mcp".to_string()]);

        // 字符串形式带参数前缀："py -3" → command=py, 前缀参数 ["-3"] 再拼 args。
        let (cmd, args) = resolve_server_command(&server, "win32", Some(dir));
        assert_eq!(cmd, "py");
        assert_eq!(
            args,
            vec!["-3".to_string(), script.clone(), "mcp".to_string()]
        );

        // 数组形式是完整 argv，不再拼 server.args。
        let (cmd, args) = resolve_server_command(&server, "linux", Some(dir));
        assert_eq!(cmd, "python3");
        assert_eq!(args, vec![script.clone(), "mcp".to_string()]);

        // 平台不匹配 → 回退 command / args。
        let (cmd, args) = resolve_server_command(&server, "freebsd", Some(dir));
        assert_eq!(cmd, "python3");
        assert_eq!(args, vec![script, "mcp".to_string()]);
    }

    #[test]
    fn connector_env_map_injects_admin_token_only_for_pointer_admin() {
        let home = Path::new("/home/pointer");
        let pkg = Path::new("/home/pointer/.pointer/connectors/system/pointer-admin");
        let env = connector_env_map("pointer-admin", pkg, home, "https://api.example.test/");
        assert_eq!(
            env.get(CONNECTOR_DIR_ENV).map(String::as_str),
            Some("/home/pointer/.pointer/connectors/system/pointer-admin")
        );
        assert_eq!(
            env.get(POINTER_API_BASE_ENV).map(String::as_str),
            Some("https://api.example.test")
        );
        assert_eq!(
            env.get(POINTER_ADMIN_TOKEN_FILE_ENV).map(String::as_str),
            Some("/home/pointer/.pointer/connectors/pointer-admin/auth.json")
        );

        let other = connector_env_map("getnote", pkg, home, "");
        assert!(!other.contains_key(POINTER_ADMIN_TOKEN_FILE_ENV));
        assert!(!other.contains_key(POINTER_API_BASE_ENV));
        assert_eq!(
            other.get(CONNECTOR_DIR_ENV).map(String::as_str),
            Some("/home/pointer/.pointer/connectors/system/pointer-admin")
        );
    }

    #[test]
    fn prepare_with_env_applies_command_by_platform_and_runtime_env() {
        let server: ConnectorMcpServer = serde_json::from_str(
            r#"{
                "type":"stdio","command":"python3",
                "commandByPlatform":{"darwin":"python3"},
                "args":["${CONNECTOR_DIR}/server.py","mcp"]
            }"#,
        )
        .unwrap();
        let dir = Path::new("/home/pointer/.pointer/connectors/system/pointer-admin");
        let runtime_env = connector_env_map(
            "pointer-admin",
            dir,
            Path::new("/home/pointer"),
            "https://api.example.test",
        );
        let prepared = prepare_connector_mcp_with_env(
            "pointer-admin",
            dir,
            "pointer-admin",
            &server,
            &resolver(&[]),
            None,
            &runtime_env,
            "darwin",
        )
        .unwrap();
        assert_eq!(prepared.decl.command, "python3");
        assert_eq!(
            prepared.decl.args,
            vec![
                "/home/pointer/.pointer/connectors/system/pointer-admin/server.py".to_string(),
                "mcp".to_string()
            ]
        );
        assert!(prepared
            .process_env
            .iter()
            .any(|(k, v)| k == CONNECTOR_DIR_ENV
                && v == "/home/pointer/.pointer/connectors/system/pointer-admin"));
        assert!(prepared
            .process_env
            .iter()
            .any(|(k, v)| k == POINTER_API_BASE_ENV && v == "https://api.example.test"));
        assert!(prepared.process_env.iter().any(|(k, v)| k
            == POINTER_ADMIN_TOKEN_FILE_ENV
            && v == "/home/pointer/.pointer/connectors/pointer-admin/auth.json"));
    }
}
