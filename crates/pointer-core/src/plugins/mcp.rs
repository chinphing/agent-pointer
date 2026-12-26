//! 插件 MCP server 接入（P2）：最小 stdio JSON-RPC 2.0 客户端。
//!
//! 启动 manifest `[[mcp_servers.server]]` 声明的子进程（stdio transport），
//! 完成 `initialize` 握手 → `notifications/initialized` → `tools/list` →
//! `tools/call`。后台读线程按 JSON-RPC `id` 分发响应；`tools/call` 支持超时。
//!
//! 生命周期：插件启用时 `connect_stdio` 启动进程并发现工具；禁用/卸载时
//! `McpSessionManager::shutdown_plugin` 关闭进程。MCP 工具与 sidecar 工具
//! 共用 `ToolRegistry` 注册与审批链路。

use crate::env::{ChildHandle, SpawnOptions};
use crate::plugins::manifest::{McpServerDecl, McpToolPolicy};
use crate::plugins::registry::PluginRecord;
use crate::tools::{ToolEntry, ToolHandler};
use anyhow::{anyhow, Context, Result};
use parking_lot::{Mutex, RwLock};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::io::Write;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// MCP 协议版本（客户端声明，服务端协商）。
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// tools/call 默认超时（毫秒）。
const DEFAULT_MCP_CALL_TIMEOUT_MS: u64 = 60_000;
/// initialize 握手超时（毫秒）。
const DEFAULT_MCP_HANDSHAKE_TIMEOUT_MS: u64 = 15_000;
/// `tools/list` 分页最大页数（防止服务端 cursor 异常导致无限请求）。
const MAX_TOOLS_LIST_PAGES: usize = 100;

/// MCP 工具信息（`tools/list` 结果项）。
#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Option<Value>,
    /// MCP `annotations`（如 `destructiveHint` / `readOnlyHint`），用于风险与审批推断。
    pub annotations: Option<Value>,
}

/// 解析后的 MCP 工具审批模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpApprovalMode {
    /// 不需要审批（即使全局 `tool_approval_mode=manual` 也不因本工具触发）。
    Auto,
    /// 需要审批（per-tool / server 默认 / destructive annotations）。
    Prompt,
}

fn mcp_annotation_bool(info: &McpToolInfo, key: &str) -> Option<bool> {
    info.annotations
        .as_ref()
        .and_then(|a| a.get(key))
        .and_then(|v| v.as_bool())
}

/// 过滤 MCP 工具列表（全部按 MCP 原始工具名匹配）：
/// - `enabled_tools` 非空时只保留名单内工具；
/// - `disabled_tools` 排除；
/// - per-tool `enabled=false` 排除。
pub fn filter_mcp_tools(
    tools: Vec<McpToolInfo>,
    enabled_tools: &[String],
    disabled_tools: &[String],
    policies: &HashMap<String, McpToolPolicy>,
) -> Vec<McpToolInfo> {
    let enabled: HashSet<&str> = enabled_tools
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let disabled: HashSet<&str> = disabled_tools
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    tools
        .into_iter()
        .filter(|t| {
            let name = t.name.trim();
            if !enabled.is_empty() && !enabled.contains(name) {
                return false;
            }
            if disabled.contains(name) {
                return false;
            }
            if policies
                .get(name)
                .is_some_and(|p| p.enabled == Some(false))
            {
                return false;
            }
            true
        })
        .collect()
}

/// 解析 MCP 工具风险级别：per-tool `risk_level` 优先；否则 annotations
/// `destructiveHint == true` → high，`readOnlyHint == false` → medium，否则 low。
pub fn resolve_mcp_tool_risk(info: &McpToolInfo, policy: Option<&McpToolPolicy>) -> &'static str {
    if let Some(raw) = policy
        .and_then(|p| p.risk_level.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match raw.to_ascii_lowercase().as_str() {
            "low" => return "low",
            "medium" => return "medium",
            "high" => return "high",
            other => log::warn!(
                "mcp: 未知 risk_level `{other}`（tool `{}`），改按 annotations 推断",
                info.name
            ),
        }
    }
    if mcp_annotation_bool(info, "destructiveHint") == Some(true) {
        return "high";
    }
    if mcp_annotation_bool(info, "readOnlyHint") == Some(false) {
        return "medium";
    }
    "low"
}

/// 归一化审批模式字符串；未知值按 auto 并告警。
pub fn normalize_mcp_approval_mode(raw: &str, tool_name: &str) -> McpApprovalMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "prompt" | "approve" | "manual" | "required" | "always" => McpApprovalMode::Prompt,
        "auto" | "never" | "off" | "" => McpApprovalMode::Auto,
        other => {
            log::warn!("mcp: 未知 approval_mode `{other}`（tool `{tool_name}`），按 auto 处理");
            McpApprovalMode::Auto
        }
    }
}

/// 解析 MCP 工具审批模式：per-tool `approval_mode` 优先，其次 server
/// `default_tools_approval_mode`，否则 annotations `destructiveHint == true` → prompt，其余 auto。
pub fn resolve_mcp_tool_approval_mode(
    info: &McpToolInfo,
    policy: Option<&McpToolPolicy>,
    server_default: Option<&str>,
) -> McpApprovalMode {
    if let Some(raw) = policy
        .and_then(|p| p.approval_mode.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return normalize_mcp_approval_mode(raw, &info.name);
    }
    if let Some(raw) = server_default.map(str::trim).filter(|s| !s.is_empty()) {
        return normalize_mcp_approval_mode(raw, &info.name);
    }
    if mcp_annotation_bool(info, "destructiveHint") == Some(true) {
        return McpApprovalMode::Prompt;
    }
    McpApprovalMode::Auto
}

/// 该工具是否需要审批（见 [`resolve_mcp_tool_approval_mode`]）。
pub fn resolve_mcp_tool_needs_approval(
    info: &McpToolInfo,
    policy: Option<&McpToolPolicy>,
    server_default: Option<&str>,
) -> bool {
    resolve_mcp_tool_approval_mode(info, policy, server_default) == McpApprovalMode::Prompt
}

/// MCP 工具结果里的图片标记：`文本\n[[POINTER_MCP_IMAGES]][{"mime":"…","data":"…"}]`。
/// `ToolHandler` 只能返回字符串，图片经这个进程内标记带过工具结果，
/// 在 `push_tool_result` 处剥离并落到 tool row 的 `images_base64`。
pub const MCP_IMAGES_MARKER: &str = "[[POINTER_MCP_IMAGES]]";

/// 把文本与图片（mime, base64）编码成工具结果字符串；没有图片时原样返回文本。
pub fn encode_mcp_images(text: &str, images: &[(String, String)]) -> String {
    if images.is_empty() {
        return text.to_string();
    }
    let arr: Vec<Value> = images
        .iter()
        .map(|(mime, data)| json!({ "mime": mime, "data": data }))
        .collect();
    format!(
        "{text}\n{MCP_IMAGES_MARKER}{}",
        serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into())
    )
}

/// 从工具结果字符串里剥离图片标记：返回（纯文本, `[(mime, base64)]`）。
/// 没有标记 / 标记解析失败时原样返回文本、图片为空。
pub fn split_mcp_images(text: &str) -> (String, Vec<(String, String)>) {
    let Some(pos) = text.rfind(MCP_IMAGES_MARKER) else {
        return (text.to_string(), Vec::new());
    };
    let before = &text[..pos];
    let after = text[pos + MCP_IMAGES_MARKER.len()..].trim();
    let Ok(arr) = serde_json::from_str::<Vec<Value>>(after) else {
        return (text.to_string(), Vec::new());
    };
    let mut images: Vec<(String, String)> = Vec::new();
    for item in &arr {
        let data = item
            .get("data")
            .and_then(|d| d.as_str())
            .filter(|d| !d.is_empty());
        let Some(data) = data else { continue };
        let mime = item
            .get("mime")
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or("image/png");
        images.push((mime.to_string(), data.to_string()));
    }
    let clean = before.strip_suffix('\n').unwrap_or(before).to_string();
    (clean, images)
}

/// 按约 4 字符/token 截断 MCP 工具输出；`token_limit` 为 `None` 或 0 时不截断。
/// 只截断文本部分，图片标记与图片原样保留（解析后重组）。
pub fn truncate_mcp_output(text: String, token_limit: Option<usize>) -> String {
    let Some(limit) = token_limit.filter(|n| *n > 0) else {
        return text;
    };
    let (body, images) = split_mcp_images(&text);
    let max_chars = limit.saturating_mul(4);
    let total_chars = body.chars().count();
    let out = if total_chars <= max_chars {
        body
    } else {
        let truncated: String = body.chars().take(max_chars).collect();
        format!(
            "{truncated}\n\n[... MCP 输出已截断：原约 {total_chars} 字符，超过 output_token_limit={limit}（约 {max_chars} 字符）]"
        )
    };
    encode_mcp_images(&out, &images)
}

/// 一个已连接的 MCP server 会话（共享引用；`shutdown` 关闭子进程/连接）。
pub struct McpClient {
    plugin_id: String,
    server_name: String,
    next_id: AtomicU64,
    transport: Transport,
    pending: Arc<Mutex<HashMap<u64, std::sync::mpsc::Sender<Value>>>>,
    /// 服务端下发 `notifications/tools/list_changed` 后置位；由刷新钩子
    /// `take_tools_changed()` 取并清，触发重新 `tools/list`。
    ///
    /// stdio 读线程与 HTTP SSE 监听线程都会置位。
    tools_changed: Arc<AtomicBool>,
}

enum Transport {
    /// stdio：本地子进程（插件自带 / 本机命令）。
    Stdio {
        /// 子进程句柄。当前由宿主 `host_env().spawn` 常驻；调用侧靠
        /// `ensure_host_execution_allowed` 限制为 local 会话。目标是按会话经
        /// `Environment::spawn` 起进程（设计文档 §3.3），尚未完成。
        child: Arc<Mutex<Box<dyn ChildHandle>>>,
        /// 存活标记：读线程在 stdout EOF（进程退出）时置 false。
        alive: Arc<AtomicBool>,
    },
    /// streamable HTTP：远程服务（客户端连接别人提供的 MCP server）。
    /// 注意：不在字段里缓存 blocking client——blocking client 内部持有 tokio
    /// runtime，在 tokio 异步上下文创建会 panic（服务端 axum / 测试）。请求时
    /// 在独立线程内创建/释放（工具调用频率低，可接受）。
    Http {
        url: String,
        headers: HeaderMap,
        /// 服务器在 initialize 响应头下发的 `Mcp-Session-Id`（有则后续请求回传）。
        session_id: Mutex<Option<String>>,
        /// initialize 协商出的协议版本（后续请求回传 `MCP-Protocol-Version`）。
        protocol_version: Mutex<Option<String>>,
        alive: Arc<AtomicBool>,
    },
}

impl McpClient {
    fn is_stdio(&self) -> bool {
        matches!(self.transport, Transport::Stdio { .. })
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        self.kill_child();
    }
}

impl McpClient {
    fn resolve_command(
        env: &dyn crate::env::Environment,
        plugin_dir: &Path,
        command: &str,
    ) -> Result<std::path::PathBuf> {
        let p = Path::new(command);
        if p.is_absolute() {
            return Ok(p.to_path_buf());
        }
        let candidate = plugin_dir.join(p);
        if !env.exists(&candidate) {
            return Err(anyhow!(
                "插件 MCP server 命令不存在: {}（相对插件根目录 {plugin_dir:?}）",
                command
            ));
        }
        Ok(candidate)
    }

    /// 在指定环境里启动 stdio MCP。插件加载用宿主环境；沙箱会话调用时用会话环境。
    ///
    /// `session_user_id`：`Some(uid)` = 用户作用域（插件 MCP），必须非空，
    /// 空身份直接报错；`None` = 进程级全局 MCP（`pointer-server.toml`），没有
    /// 用户可归属，按声明环境启动。由调用方显式选择，这里不猜身份。
    pub fn connect_stdio_in(
        plugin_id: &str,
        plugin_dir: &Path,
        decl: &McpServerDecl,
        env: &Arc<dyn crate::env::Environment>,
        session_user_id: Option<&str>,
    ) -> Result<Arc<McpClient>> {
        if decl.transport != "stdio" {
            return Err(anyhow!(
                "MCP server {}: transport `{}` 暂不支持（仅 stdio）",
                decl.name,
                decl.transport
            ));
        }
        let command_path = Self::resolve_command(env.as_ref(), plugin_dir, &decl.command)?;
        let command_path = Self::map_command_path(env, &command_path)?;
        // 身份由调用方显式给出（工具上下文 / 回合快照 / 进程级 None）：
        // 阻塞线程与后台任务上的 thread-local 是空的或残留的，不能读。
        let uid = match session_user_id {
            Some(uid) => {
                let uid = uid.trim();
                if uid.is_empty() {
                    anyhow::bail!(
                        "MCP server `{}` 缺少会话身份（session_user_id），拒绝启动",
                        decl.name
                    );
                }
                uid.to_string()
            }
            // 进程级全局 MCP：没有用户可归属，只按声明环境启动。
            None => String::new(),
        };
        let mut process_env: Vec<(String, String)> = decl
            .env
            .iter()
            .map(|(k, v)| {
                let resolved = crate::secret_store::resolve_secret_placeholders(&uid, plugin_id, v)
                    .unwrap_or_else(|e| {
                        log::warn!("mcp: secret resolve failed for {k}: {e:#}");
                        v.clone()
                    });
                (k.clone(), resolved)
            })
            .collect();
        match crate::secret_store::plugin_process_env(&uid, plugin_id, plugin_dir, None) {
            Ok(extra) => {
                for (k, v) in extra {
                    if !process_env.iter().any(|(ek, _)| ek == &k) {
                        process_env.push((k, v));
                    }
                }
            }
            Err(e) => log::warn!("mcp: plugin process env unavailable: {e:#}"),
        }
        Self::spawn_stdio_and_handshake(plugin_id, &command_path, decl, env, process_env)
    }

    /// 把命令路径映射到会话环境可见路径（本地档位原样返回）。
    fn map_command_path(
        env: &Arc<dyn crate::env::Environment>,
        command_path: &Path,
    ) -> Result<std::path::PathBuf> {
        if env.kind() == crate::env::EnvKind::Local || env.path_map().is_host_passthrough() {
            Ok(command_path.to_path_buf())
        } else {
            env.path_map().to_agent(command_path).map_err(|error| {
                anyhow!(
                    "MCP 命令不在会话环境可见范围内（{}）：{error:#}",
                    command_path.display()
                )
            })
        }
    }

    /// 连接器运行时入口：启动已由连接器侧解析好的 stdio MCP 命令。
    ///
    /// 与 [`Self::connect_stdio_in`] 的差别：
    /// - 命令可以是 PATH 中的裸命令名（如 `npx`），绝对路径原样使用，带路径分隔符的相对路径拒绝；
    /// - `process_env` 由调用方按连接器占位符规则解析（fail-closed），这里不再注入插件私有环境变量。
    pub fn connect_stdio_prepared(
        plugin_id: &str,
        command: &str,
        decl: &McpServerDecl,
        env: &Arc<dyn crate::env::Environment>,
        process_env: Vec<(String, String)>,
    ) -> Result<Arc<McpClient>> {
        if decl.transport != "stdio" {
            return Err(anyhow!(
                "MCP server {}: transport `{}` 暂不支持（仅 stdio）",
                decl.name,
                decl.transport
            ));
        }
        let command = command.trim();
        if command.is_empty() {
            anyhow::bail!("MCP server `{}` 缺少启动命令", decl.name);
        }
        let path = Path::new(command);
        let command_path = if path.is_absolute() {
            path.to_path_buf()
        } else if command.contains('/') || command.contains('\\') {
            anyhow::bail!(
                "连接器 MCP 命令必须是绝对路径或 PATH 中的可执行名: `{command}`"
            );
        } else {
            path.to_path_buf()
        };
        let command_path = Self::map_command_path(env, &command_path)?;
        Self::spawn_stdio_and_handshake(plugin_id, &command_path, decl, env, process_env)
    }

    /// 启动 stdio 子进程并完成 initialize 握手（`connect_stdio_in` / `connect_stdio_prepared` 共用）。
    fn spawn_stdio_and_handshake(
        plugin_id: &str,
        command_path: &Path,
        decl: &McpServerDecl,
        env: &Arc<dyn crate::env::Environment>,
        process_env: Vec<(String, String)>,
    ) -> Result<Arc<McpClient>> {
        let mut argv = vec![command_path.to_string_lossy().into_owned()];
        argv.extend(decl.args.iter().cloned());
        let opts = SpawnOptions {
            cwd: None,
            env: process_env,
        };
        let mut child = spawn_stdio_child(command_path, &argv, opts, env)?;
        let stdout = child
            .reader()
            .map_err(|e| anyhow!("无法读取 MCP server stdout: {e}"))?;
        let client = Arc::new(McpClient {
            plugin_id: plugin_id.to_string(),
            server_name: decl.name.clone(),
            next_id: AtomicU64::new(1),
            transport: Transport::Stdio {
                child: Arc::new(Mutex::new(child)),
                alive: Arc::new(AtomicBool::new(true)),
            },
            pending: Arc::new(Mutex::new(HashMap::new())),
            tools_changed: Arc::new(AtomicBool::new(false)),
        });
        client.spawn_reader(stdout);
        let init_result: Value = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "pointer", "version": env!("CARGO_PKG_VERSION") },
                }),
                Duration::from_millis(DEFAULT_MCP_HANDSHAKE_TIMEOUT_MS),
            )
            .context("MCP initialize 握手失败")?;
        if let Some(ver) = init_result.get("protocolVersion").and_then(|v| v.as_str()) {
            log::info!(
                "plugin {}: MCP server `{}` 握手成功 (protocol={ver})",
                plugin_id,
                decl.name
            );
        }
        client.notify("notifications/initialized", json!({}))?;
        Ok(client)
    }

    /// 在当前用户的会话环境里启动 stdio MCP。没有会话环境就返回错误。
    pub fn connect_stdio(
        plugin_id: &str,
        plugin_dir: &Path,
        decl: &McpServerDecl,
    ) -> Result<Arc<McpClient>> {
        let Some(session) = crate::env::current_session() else {
            anyhow::bail!("MCP 缺少当前用户的执行环境");
        };
        if session.path_map().is_host_passthrough() {
            anyhow::bail!("MCP 缺少当前用户的执行环境");
        }
        log::info!("mcp: spawn stdio in session {}", session.scope().id);
        let uid = crate::session_user_env::current_identity()
            .ok_or_else(|| anyhow!("MCP 缺少会话身份（session_user_id），拒绝启动"))?;
        Self::connect_stdio_in(plugin_id, plugin_dir, decl, &session.environment(), Some(&uid))
    }

    /// 连接远程 MCP 服务（streamable HTTP，客户端场景）。
    /// `decl.url` 必填；`decl.headers` 附加请求头（如 Authorization）。
    pub fn connect_http(plugin_id: &str, decl: &McpServerDecl) -> Result<Arc<McpClient>> {
        let url = decl
            .url
            .clone()
            .ok_or_else(|| anyhow!("MCP server {}: http 传输缺少 url", decl.name))?;
        let mut headers = HeaderMap::new();
        if let Some(hs) = &decl.headers {
            // 与 stdio env 对齐：header 值里的 `${secrets.NAME}` 按当前会话身份 + 插件
            // 作用域解析。连接器运行时在 prepare 阶段已解析并传入明文（不含占位符），
            // 这里只对仍含占位符的值解析，普通值保持原样。
            let needs_secret = hs.values().any(|v| v.contains("${secrets."));
            let uid = if needs_secret {
                crate::session_user_env::current_identity()
                    .filter(|u| !u.trim().is_empty())
                    .ok_or_else(|| {
                        anyhow!(
                            "MCP server {}: HTTP headers 含密钥占位符，但缺少会话身份（session_user_id），拒绝连接",
                            decl.name
                        )
                    })?
            } else {
                String::new()
            };
            for (k, v) in hs {
                let name = HeaderName::from_bytes(k.as_bytes())
                    .map_err(|_| anyhow!("MCP server {}: 非法请求头名 {k}", decl.name))?;
                let resolved = if v.contains("${secrets.") {
                    crate::secret_store::resolve_secret_placeholders(&uid, plugin_id, v)
                        .with_context(|| {
                            format!(
                                "MCP server {}: 解析请求头 {k} 的密钥占位符失败",
                                decl.name
                            )
                        })?
                } else {
                    v.clone()
                };
                let value = HeaderValue::from_str(&resolved).map_err(|_| {
                    if resolved == *v {
                        anyhow!("MCP server {}: 非法请求头值 {v}", decl.name)
                    } else {
                        // 解析后的值可能含密钥明文，报错不回显值。
                        anyhow!("MCP server {}: 请求头 {k} 解析后的值非法", decl.name)
                    }
                })?;
                headers.insert(name, value);
            }
        }

        let mcp = Arc::new(McpClient {
            plugin_id: plugin_id.to_string(),
            server_name: decl.name.clone(),
            next_id: AtomicU64::new(1),
            transport: Transport::Http {
                url,
                headers,
                session_id: Mutex::new(None),
                protocol_version: Mutex::new(None),
                alive: Arc::new(AtomicBool::new(true)),
            },
            pending: Arc::new(Mutex::new(HashMap::new())),
            tools_changed: Arc::new(AtomicBool::new(false)),
        });

        // initialize 握手
        let init_result: Value = mcp
            .request(
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "pointer", "version": env!("CARGO_PKG_VERSION") },
                }),
                Duration::from_millis(DEFAULT_MCP_HANDSHAKE_TIMEOUT_MS),
            )
            .context("MCP initialize 握手失败")?;
        let negotiated = init_result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(MCP_PROTOCOL_VERSION)
            .to_string();
        // 记录协商版本，后续 HTTP 请求回传 MCP-Protocol-Version 头。
        if let Transport::Http {
            protocol_version, ..
        } = &mcp.transport
        {
            *protocol_version.lock() = Some(negotiated.clone());
        }
        log::info!(
            "plugin {}: MCP server `{}` HTTP 握手成功 (protocol={negotiated})",
            plugin_id,
            decl.name
        );
        // 只有 server 声明 `capabilities.tools.listChanged` 才开启常驻 GET SSE 监听；
        // 否则保持纯 POST 请求/响应路径。
        let list_changed = init_result
            .pointer("/capabilities/tools/listChanged")
            .and_then(|v| v.as_bool())
            == Some(true);
        mcp.notify("notifications/initialized", json!({}))?;
        if list_changed {
            mcp.spawn_http_sse_listener();
        }
        Ok(mcp)
    }

    /// HTTP MCP 的常驻 SSE 监听（`notifications/tools/list_changed`）。
    ///
    /// 后台线程用 `Weak<McpClient>` 取 transport 快照（url / headers / 最新
    /// `Mcp-Session-Id` / `MCP-Protocol-Version`），释放强引用后阻塞 GET SSE；
    /// 收到 `notifications/tools/list_changed` 置 `tools_changed`，由刷新钩子重新
    /// `tools/list`。断线按 1s→2s→…→30s 退避重连；405（server 不支持 GET SSE）、
    /// client 已释放或 `alive=false` 时停止。SSE 失败不改 `alive`。
    fn spawn_http_sse_listener(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let plugin_id = self.plugin_id.clone();
        let server_name = self.server_name.clone();
        std::thread::spawn(move || {
            let mut backoff_ms: u64 = 1_000;
            loop {
                let Some(client) = weak.upgrade() else {
                    return;
                };
                let Transport::Http {
                    url,
                    headers,
                    session_id,
                    protocol_version,
                    alive,
                } = &client.transport
                else {
                    return;
                };
                let url = url.clone();
                let headers = headers.clone();
                let sid = session_id.lock().clone();
                let ver = protocol_version.lock().clone();
                let alive = alive.clone();
                let tools_changed = client.tools_changed.clone();
                // 阻塞 GET 期间不能持有强引用，否则 client 无法释放。
                drop(client);
                if !alive.load(Ordering::SeqCst) {
                    return;
                }
                let outcome = Self::http_sse_listen_once(&SseListenSnapshot {
                    url: &url,
                    user_headers: &headers,
                    session_id: sid.as_deref(),
                    protocol_version: ver.as_deref(),
                    alive: &alive,
                    tools_changed: &tools_changed,
                    plugin_id: &plugin_id,
                    server_name: &server_name,
                });
                match outcome {
                    SseListenOutcome::Stopped => return,
                    SseListenOutcome::Disconnected { connected } => {
                        if connected {
                            backoff_ms = 1_000;
                        }
                        let deadline =
                            std::time::Instant::now() + Duration::from_millis(backoff_ms);
                        loop {
                            if !alive.load(Ordering::SeqCst) || weak.upgrade().is_none() {
                                return;
                            }
                            let now = std::time::Instant::now();
                            if now >= deadline {
                                break;
                            }
                            std::thread::sleep(
                                (deadline - now).min(Duration::from_millis(200)),
                            );
                        }
                        backoff_ms = (backoff_ms * 2).min(30_000);
                    }
                }
            }
        });
    }

    /// 单次 GET SSE 监听：阻塞读事件流直到断开或需要停止。
    fn http_sse_listen_once(snapshot: &SseListenSnapshot<'_>) -> SseListenOutcome {
        use std::io::BufRead as _;
        let SseListenSnapshot {
            url,
            user_headers,
            session_id,
            protocol_version,
            alive,
            tools_changed,
            plugin_id,
            server_name,
        } = snapshot;
        let url: &str = url;
        let user_headers: &HeaderMap = user_headers;
        let session_id: Option<&str> = *session_id;
        let protocol_version: Option<&str> = *protocol_version;
        let alive: &AtomicBool = alive;
        let tools_changed: &AtomicBool = tools_changed;
        let plugin_id: &str = plugin_id;
        let server_name: &str = server_name;
        let client = match reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                log::warn!(
                    "plugin {plugin_id}: MCP server `{server_name}` SSE 客户端创建失败: {e}"
                );
                return SseListenOutcome::Disconnected { connected: false };
            }
        };
        let mut req = client
            .get(url)
            .headers(user_headers.clone())
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let Some(ver) = protocol_version {
            req = req.header("MCP-Protocol-Version", ver);
        }
        let resp = match req.send() {
            Ok(r) => r,
            Err(e) => {
                if !alive.load(Ordering::SeqCst) {
                    return SseListenOutcome::Stopped;
                }
                log::debug!("plugin {plugin_id}: MCP server `{server_name}` SSE 连接失败: {e}");
                return SseListenOutcome::Disconnected { connected: false };
            }
        };
        let status = resp.status().as_u16();
        if status == 405 {
            log::info!(
                "plugin {plugin_id}: MCP server `{server_name}` 不支持 GET SSE（405），停止监听工具变更"
            );
            return SseListenOutcome::Stopped;
        }
        if !(200..300).contains(&status) {
            log::warn!("plugin {plugin_id}: MCP server `{server_name}` SSE GET 返回 {status}");
            return SseListenOutcome::Disconnected { connected: false };
        }
        log::info!("plugin {plugin_id}: MCP server `{server_name}` SSE 监听已连接");
        let mut reader = std::io::BufReader::new(resp);
        let mut data_lines: Vec<String> = Vec::new();
        let mut line = String::new();
        loop {
            if !alive.load(Ordering::SeqCst) {
                return SseListenOutcome::Stopped;
            }
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
            let text = line.trim_end_matches(&['\r', '\n'][..]);
            if text.is_empty() {
                Self::dispatch_sse_event(&mut data_lines, tools_changed, plugin_id, server_name);
                continue;
            }
            if let Some(rest) = text.strip_prefix("data:") {
                data_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
        }
        Self::dispatch_sse_event(&mut data_lines, tools_changed, plugin_id, server_name);
        if !alive.load(Ordering::SeqCst) {
            SseListenOutcome::Stopped
        } else {
            SseListenOutcome::Disconnected { connected: true }
        }
    }

    fn dispatch_sse_event(
        data_lines: &mut Vec<String>,
        tools_changed: &AtomicBool,
        plugin_id: &str,
        server_name: &str,
    ) {
        if data_lines.is_empty() {
            return;
        }
        let payload = data_lines.join("\n");
        data_lines.clear();
        if parse_sse_notification_method(&payload).as_deref()
            == Some("notifications/tools/list_changed")
        {
            tools_changed.store(true, Ordering::SeqCst);
            log::info!("plugin {plugin_id}: MCP server `{server_name}` 工具列表变更通知（SSE）");
        }
    }

    fn spawn_reader<R: std::io::Read + Send + 'static>(&self, stdout: R) {
        let Transport::Stdio { alive, .. } = &self.transport else {
            return;
        };
        let alive = alive.clone();
        let pending = self.pending.clone();
        let tools_changed = self.tools_changed.clone();
        let plugin_id = self.plugin_id.clone();
        let server_name = self.server_name.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(_) => break,
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(_) => {
                        log::warn!(
                            "plugin {plugin_id}: MCP server `{server_name}` 输出非 JSON: {trimmed}"
                        );
                        continue;
                    }
                };
                let id = parsed.get("id").and_then(|v| v.as_u64());
                let Some(id) = id else {
                    // 服务端主动通知：`notifications/tools/list_changed` 置刷新标记，
                    // 由下一轮工具组装前的刷新钩子重新 `tools/list`；其余通知/日志忽略。
                    if parsed.get("method").and_then(|v| v.as_str())
                        == Some("notifications/tools/list_changed")
                    {
                        tools_changed.store(true, Ordering::SeqCst);
                        log::info!(
                            "plugin {plugin_id}: MCP server `{server_name}` 工具列表变更通知"
                        );
                    }
                    continue;
                };
                let tx = pending.lock().remove(&id);
                if let Some(tx) = tx {
                    let _ = tx.send(parsed);
                }
            }
            // stdout 关闭：进程已退出，清理所有 pending 并置死标记（watchdog 据此重启）。
            alive.store(false, Ordering::SeqCst);
            let pending = pending.lock();
            for tx in pending.values() {
                let _ = tx.send(json!({"error": {"code": -32000, "message": "MCP server 已退出"}}));
            }
        });
    }

    /// 发送 JSON-RPC 请求并等待带 `id` 的响应（带超时；纯同步，可安全用于 tokio 线程）。
    /// stdio 走子进程管道；http 走 streamable HTTP POST。
    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        match &self.transport {
            Transport::Stdio { child, .. } => {
                let (tx, rx) = std::sync::mpsc::channel();
                self.pending.lock().insert(id, tx);
                {
                    let mut handle = child.lock();
                    let mut frame = serde_json::to_vec(&payload)
                        .map_err(|e| anyhow!("写入 MCP 请求失败: {e}"))?;
                    frame.push(b'\n');
                    handle
                        .write_all(&frame)
                        .map_err(|e| anyhow!("写入 MCP 请求失败: {e}"))?;
                }
                match rx.recv_timeout(timeout) {
                    Ok(v) => {
                        self.pending.lock().remove(&id);
                        parse_rpc_response(v)
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        self.pending.lock().remove(&id);
                        Err(anyhow!("MCP 请求 {method} 超时（>{timeout:?}）"))
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        self.pending.lock().remove(&id);
                        Err(anyhow!("MCP 请求 {method} 通道关闭（server 退出）"))
                    }
                }
            }
            Transport::Http { alive, .. } => {
                let result = self.http_post(&payload, timeout);
                if result.is_err() {
                    alive.store(false, Ordering::SeqCst);
                }
                result.and_then(parse_rpc_response)
            }
        }
    }

    /// streamable HTTP 单次 POST：附加 `Mcp-Session-Id` / `MCP-Protocol-Version`
    /// 头（会话协商后），并在 2xx 响应中保存服务器下发的 `Mcp-Session-Id`。
    /// streamable HTTP 单次 POST。reqwest blocking client 内部持有 tokio runtime，
    /// 若在 tokio 运行时线程内创建/释放会 panic（`Cannot drop a runtime...`），
    /// 而工具 handler 恰好可能在 tokio 线程执行——因此整个请求在独立线程内
    /// 完成（创建/释放 client 都在非 tokio 线程），调用方阻塞等待结果。
    fn http_post_once(
        url: &str,
        user_headers: &HeaderMap,
        payload: &Value,
        session_id: Option<&str>,
        protocol_version: Option<&str>,
        timeout: Duration,
    ) -> Result<HttpRawResponse> {
        let url = url.to_string();
        let user_headers = user_headers.clone();
        let payload = payload.clone();
        let sid = session_id.map(|s| s.to_string());
        let ver = protocol_version.map(|s| s.to_string());
        let (tx, rx) = std::sync::mpsc::channel::<Result<HttpRawResponse>>();
        std::thread::spawn(move || {
            let _ = tx.send(Self::http_post_once_inner(
                &url,
                &user_headers,
                &payload,
                sid.as_deref(),
                ver.as_deref(),
                timeout,
            ));
        });
        rx.recv()
            .map_err(|_| anyhow!("MCP HTTP 请求线程意外退出"))?
    }

    fn http_post_once_inner(
        url: &str,
        user_headers: &HeaderMap,
        payload: &Value,
        session_id: Option<&str>,
        protocol_version: Option<&str>,
        timeout: Duration,
    ) -> Result<HttpRawResponse> {
        let method_str = payload
            .get("method")
            .and_then(|m| m.as_str())
            .unwrap_or("?");
        let client = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| anyhow!("创建 HTTP 客户端失败: {e}"))?;
        let mut req = client
            .post(url)
            .headers(user_headers.clone())
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .json(payload);
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        if let Some(ver) = protocol_version {
            req = req.header("MCP-Protocol-Version", ver);
        }
        let resp = req
            .send()
            .map_err(|e| anyhow!("MCP HTTP 请求 {method_str} 失败: {e}"))?;
        let status = resp.status().as_u16();
        let new_session = resp
            .headers()
            .get("Mcp-Session-Id")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let text = resp
            .text()
            .map_err(|e| anyhow!("读取 MCP HTTP 响应失败: {e}"))?;
        if status == 202 {
            // streamable HTTP：服务端以 202 Accepted 声明异步结果，须 GET Location 拉取 SSE 事件流。
            let Some(loc) = location else {
                return Err(anyhow!(
                    "MCP HTTP 请求 {method_str} 返回 202 Accepted 但缺少 Location 头"
                ));
            };
            let mut get_req = client
                .get(&loc)
                .header(reqwest::header::ACCEPT, "text/event-stream");
            if let Some(sid) = session_id {
                get_req = get_req.header("Mcp-Session-Id", sid);
            }
            let get_resp = get_req
                .send()
                .map_err(|e| anyhow!("MCP HTTP 请求 {method_str} 202 后 GET 结果流失败: {e}"))?;
            let stream_text = get_resp
                .text()
                .map_err(|e| anyhow!("读取 MCP HTTP 202 结果流失败: {e}"))?;
            return Ok(HttpRawResponse {
                status,
                session_id: new_session,
                text: stream_text,
            });
        }
        if status != 404 && !(200..300).contains(&status) {
            return Err(anyhow!(
                "MCP HTTP 请求 {method_str} 返回 {status}: {}",
                text.chars().take(300).collect::<String>()
            ));
        }
        Ok(HttpRawResponse {
            status,
            session_id: new_session,
            text,
        })
    }

    /// HTTP 传输 POST 一条 JSON-RPC 消息并解析响应（streamable HTTP）。
    /// 带 `Mcp-Session-Id`（服务器下发过则回传）与 `MCP-Protocol-Version`
    /// （initialize 协商版本）。收到 404（会话失效）且非 initialize 时，
    /// 自动清空会话并重新握手，然后重试原请求一次。
    fn http_post(&self, payload: &Value, timeout: Duration) -> Result<Value> {
        let Transport::Http {
            url,
            headers,
            session_id,
            protocol_version,
            ..
        } = &self.transport
        else {
            return Err(anyhow!("http_post 仅用于 HTTP 传输"));
        };
        let url = url.clone();
        let headers = headers.clone();

        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let sid = session_id.lock().clone();
            let ver = protocol_version.lock().clone();
            let raw = Self::http_post_once(
                &url,
                &headers,
                payload,
                sid.as_deref(),
                ver.as_deref(),
                timeout,
            )?;
            // 2xx：保存服务器下发的 session id（若有），解析响应。
            if raw.status != 404 {
                if let Some(new_sid) = raw.session_id {
                    *session_id.lock() = Some(new_sid);
                }
                return parse_http_mcp_response(&raw.text);
            }
            // 404：会话失效。initialize 本身 404 无会话可重连，直接报错。
            if payload["method"] == "initialize" {
                return Err(anyhow!(
                    "MCP HTTP initialize 返回 404: {}",
                    raw.text.chars().take(300).collect::<String>()
                ));
            }
            if attempt > 1 {
                return Err(anyhow!(
                    "MCP HTTP 请求 {} 重连后仍返回 404: {}",
                    payload["method"],
                    raw.text.chars().take(300).collect::<String>()
                ));
            }
            log::warn!(
                "MCP HTTP 请求 {} 返回 404，会话失效，重新握手",
                payload["method"]
            );
            *session_id.lock() = None;
            self.reinitialize_http(timeout)?;
        }
    }

    /// 会话失效后重新执行 initialize 握手（不含 notifications/initialized，
    /// 由调用方在完成后续请求前补发；此处仅更新会话与协议版本）。
    fn reinitialize_http(&self, timeout: Duration) -> Result<()> {
        let init_payload = json!({
            "jsonrpc": "2.0",
            "id": self.next_id.fetch_add(1, Ordering::SeqCst),
            "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "pointer", "version": env!("CARGO_PKG_VERSION") },
            },
        });
        let init_result = self
            .http_post(&init_payload, timeout)
            .context("MCP 重新 initialize 失败")?;
        let negotiated = init_result
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(MCP_PROTOCOL_VERSION)
            .to_string();
        if let Transport::Http {
            protocol_version, ..
        } = &self.transport
        {
            *protocol_version.lock() = Some(negotiated.clone());
        }
        log::info!("MCP HTTP 会话已重建 (protocol={negotiated})");
        // 新会话初始化完成后补发 initialized 通知。
        self.notify("notifications/initialized", json!({}))?;
        Ok(())
    }

    /// 发送 JSON-RPC 通知（无 id，不等待响应）。
    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        match &self.transport {
            Transport::Stdio { child, .. } => {
                let mut handle = child.lock();
                let mut frame =
                    serde_json::to_vec(&payload).map_err(|e| anyhow!("写入 MCP 通知失败: {e}"))?;
                frame.push(b'\n');
                handle
                    .write_all(&frame)
                    .map_err(|e| anyhow!("写入 MCP 通知失败: {e}"))?;
                Ok(())
            }
            Transport::Http {
                url,
                headers,
                session_id,
                protocol_version,
                ..
            } => {
                // 通知无 id，发完即弃（独立线程内发，避免 async 上下文建 blocking client）
                let url = url.clone();
                let headers = headers.clone();
                let sid = session_id.lock().clone();
                let ver = protocol_version.lock().clone();
                std::thread::spawn(move || {
                    let client = match reqwest::blocking::Client::builder().build() {
                        Ok(c) => c,
                        Err(_) => return,
                    };
                    let mut req = client.post(&url).headers(headers).json(&payload);
                    if let Some(s) = &sid {
                        req = req.header("Mcp-Session-Id", s);
                    }
                    if let Some(v) = &ver {
                        req = req.header("MCP-Protocol-Version", v);
                    }
                    let _ = req.send();
                });
                Ok(())
            }
        }
    }

    /// 取走并清空 `tools_changed` 标记：`true` 表示服务端下发过
    /// `notifications/tools/list_changed`。
    pub fn take_tools_changed(&self) -> bool {
        self.tools_changed.swap(false, Ordering::SeqCst)
    }

    /// 置位 `tools_changed`（测试 / 手动触发刷新用）。
    #[cfg(test)]
    pub(crate) fn mark_tools_changed(&self) {
        self.tools_changed.store(true, Ordering::SeqCst);
    }

    /// 列出 server 暴露的全部工具（按 `nextCursor` 分页拉全）。
    ///
    /// - 首页不带 `cursor`；后续把上一页 `nextCursor` 作为 `cursor` 发送，直到
    ///   响应没有 `nextCursor`；
    /// - 按工具名去重（保留首次出现）；
    /// - 最多 [`MAX_TOOLS_LIST_PAGES`] 页，超出报错；
    /// - `cursor` 重复/循环（含服务端回显同一 cursor）报错，避免死循环；
    /// - 单页请求沿用 `DEFAULT_MCP_CALL_TIMEOUT_MS` 超时。
    pub fn list_tools(&self) -> Result<Vec<McpToolInfo>> {
        let timeout = Duration::from_millis(DEFAULT_MCP_CALL_TIMEOUT_MS);
        let mut out: Vec<McpToolInfo> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut seen_cursors: HashSet<String> = HashSet::new();
        let mut cursor: Option<String> = None;
        for _page in 0..MAX_TOOLS_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let resp = self.request("tools/list", params, timeout)?;
            let tools = resp
                .get("tools")
                .and_then(|t| t.as_array())
                .ok_or_else(|| anyhow!("MCP tools/list 响应缺少 tools 数组: {resp}"))?;
            for t in tools {
                let info = McpToolInfo {
                    name: t
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("")
                        .to_string(),
                    description: t
                        .get("description")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                        .to_string(),
                    input_schema: t.get("inputSchema").cloned(),
                    annotations: t.get("annotations").cloned(),
                };
                if seen_names.insert(info.name.clone()) {
                    out.push(info);
                }
            }
            let next = resp
                .get("nextCursor")
                .and_then(|c| c.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            match next {
                None => return Ok(out),
                Some(next) => {
                    if !seen_cursors.insert(next.clone()) {
                        return Err(anyhow!(
                            "MCP tools/list 分页 cursor 重复/循环: `{next}`"
                        ));
                    }
                    cursor = Some(next);
                }
            }
        }
        Err(anyhow!(
            "MCP tools/list 分页超过最大页数（{MAX_TOOLS_LIST_PAGES}）"
        ))
    }

    /// 调用 MCP 工具，返回文本内容（拼接 content[].text）。
    pub fn call_tool(&self, tool_name: &str, args: Value) -> Result<String> {
        self.call_tool_with_timeout(
            tool_name,
            args,
            Duration::from_millis(DEFAULT_MCP_CALL_TIMEOUT_MS),
        )
    }

    /// 带调用超时的 `tools/call`（连接器 `mcp.json` 的 `timeout` 透传用）。
    pub fn call_tool_with_timeout(
        &self,
        tool_name: &str,
        args: Value,
        timeout: Duration,
    ) -> Result<String> {
        let resp = self.request(
            "tools/call",
            json!({ "name": tool_name, "arguments": args }),
            timeout,
        )?;
        if resp
            .get("isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            // 错误分支只取文本，不附图片（错误消息进 tool 行 error / 文本）。
            let err = resp
                .get("content")
                .and_then(|c| c.as_array())
                .map(|arr| extract_content_parts(arr).0)
                .unwrap_or_else(|| "MCP 工具调用失败".to_string());
            return Err(anyhow!("MCP 工具 {tool_name} 返回错误: {err}"));
        }
        let (mut text, images) = resp
            .get("content")
            .and_then(|c| c.as_array())
            .map(|arr| extract_content_parts(arr))
            .unwrap_or_default();
        // structuredContent（结构化输出）：以 JSON 文本追加，避免丢弃。
        if let Some(sc) = resp.get("structuredContent").filter(|v| !v.is_null()) {
            if let Ok(pretty) = serde_json::to_string(sc) {
                if !pretty.is_empty() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&pretty);
                }
            }
        }
        Ok(encode_mcp_images(&text, &images))
    }

    fn kill_child(&self) {
        match &self.transport {
            Transport::Stdio { child, .. } => {
                let mut handle = child.lock();
                let _ = handle.kill();
            }
            Transport::Http { alive, .. } => {
                alive.store(false, Ordering::SeqCst);
            }
        }
    }

    /// 存活探测：stdio 用读线程 EOF 标记 + `try_wait` 交叉验证；http 用请求失败标记。
    pub fn is_alive(&self) -> bool {
        match &self.transport {
            Transport::Stdio { child, alive, .. } => {
                if !alive.load(Ordering::SeqCst) {
                    return false;
                }
                let mut handle = child.lock();
                let exited = match handle.try_wait() {
                    Ok(Some(_)) => true,
                    Ok(None) => false,
                    Err(_) => true,
                };
                if exited {
                    alive.store(false, Ordering::SeqCst);
                }
                !exited
            }
            Transport::Http { alive, .. } => alive.load(Ordering::SeqCst),
        }
    }

    /// server 名（状态展示用）。
    pub fn server_name(&self) -> &str {
        &self.server_name
    }
}

/// 从 MCP `content[]` 提取（文本, 图片）。图片项为 `(mime, base64)`：
/// - `type=="text"` → 文本；
/// - `type=="image"` → `data` + `mimeType`（兼容 `mime_type`）；
/// - `type=="resource"` → `resource.blob`：image mime 转图；text mime（或无 mime）
///   优先 `resource.text`，否则 base64 解码为文本。
fn extract_content_parts(content: &[Value]) -> (String, Vec<(String, String)>) {
    let mut texts: Vec<String> = Vec::new();
    let mut images: Vec<(String, String)> = Vec::new();
    for c in content {
        let kind = c.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match kind {
            "image" => {
                if let Some(data) = c
                    .get("data")
                    .and_then(|d| d.as_str())
                    .filter(|d| !d.is_empty())
                {
                    let mime = c
                        .get("mimeType")
                        .or_else(|| c.get("mime_type"))
                        .and_then(|m| m.as_str())
                        .filter(|m| !m.is_empty())
                        .unwrap_or("image/png");
                    images.push((mime.to_string(), data.to_string()));
                }
            }
            "resource" => {
                let Some(res) = c.get("resource") else { continue };
                let mime = res
                    .get("mimeType")
                    .or_else(|| res.get("mime_type"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("");
                if let Some(blob) = res
                    .get("blob")
                    .and_then(|b| b.as_str())
                    .filter(|b| !b.is_empty())
                {
                    if mime.starts_with("image/") {
                        images.push((mime.to_string(), blob.to_string()));
                    } else if let Some(t) = res.get("text").and_then(|t| t.as_str()) {
                        texts.push(t.to_string());
                    } else {
                        use base64::Engine as _;
                        if let Ok(bytes) =
                            base64::engine::general_purpose::STANDARD.decode(blob)
                        {
                            if let Ok(s) = String::from_utf8(bytes) {
                                texts.push(s);
                            }
                        }
                    }
                } else if let Some(t) = res.get("text").and_then(|t| t.as_str()) {
                    texts.push(t.to_string());
                }
            }
            _ => {
                if let Some(t) = c.get("text").and_then(|t| t.as_str()) {
                    texts.push(t.to_string());
                }
            }
        }
    }
    (texts.join("\n"), images)
}

fn parse_rpc_response(v: Value) -> Result<Value> {
    if let Some(err) = v.get("error") {
        let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
        let message = err
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("未知错误")
            .to_string();
        return Err(anyhow!("MCP 错误 {code}: {message}"));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

/// HTTP 传输单次 POST 的原始响应（状态码 + 服务器下发的 session id + body）。
struct HttpRawResponse {
    status: u16,
    session_id: Option<String>,
    text: String,
}

/// HTTP SSE 监听单次连接的结果。
enum SseListenOutcome {
    /// 停止监听（405 / client 已释放 / `alive=false`）。
    Stopped,
    /// 连接断开或建立失败；`connected` 表示曾成功建立（用于重置退避）。
    Disconnected { connected: bool },
}

/// 单次 SSE 监听所需的 transport 快照（每轮重连重新读取，拿到最新 session id）。
struct SseListenSnapshot<'a> {
    url: &'a str,
    user_headers: &'a HeaderMap,
    session_id: Option<&'a str>,
    protocol_version: Option<&'a str>,
    alive: &'a AtomicBool,
    tools_changed: &'a AtomicBool,
    plugin_id: &'a str,
    server_name: &'a str,
}

/// 从 SSE 事件的数据负载（多行 `data:` 已用 `\n` 连接）解析 JSON-RPC 通知方法名。
/// 带 `id` 的响应、空数据、`[DONE]` 与非法 JSON 返回 None。
fn parse_sse_notification_method(data: &str) -> Option<String> {
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return None;
    }
    let v: Value = serde_json::from_str(data).ok()?;
    if v.get("id").is_some() {
        return None;
    }
    v.get("method")
        .and_then(|m| m.as_str())
        .map(|s| s.to_string())
}

/// 解析 streamable HTTP 响应：`application/json` 直接解析；
/// `text/event-stream` 取含 `id` 的 `data:` 事件（忽略通知/心跳）。
/// 兼容两种 SSE 形态：整段以 `data:` 开头（简化实现），或标准 SSE 以
/// `event:` 开头（Context7 等远程服务，`data:` 在事件名之后）。
fn parse_http_mcp_response(text: &str) -> Result<Value> {
    let trimmed = text.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    let mut last = None;
    for line in trimmed.lines() {
        let line = line.trim();
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(data) {
            if v.get("id").is_some() {
                last = Some(v);
            }
        }
    }
    last.ok_or_else(|| anyhow!("MCP HTTP SSE 响应中没有带 id 的数据事件"))
}

/// MCP 连续重启失败达到该次数后进入 `degraded`（停止自动重启，等用户手动重开）。
pub const MAX_MCP_RESTART_FAILURES: u32 = 5;

/// 全局（非插件）MCP 会话在 [`McpSessionManager`] 中的保留 key。
/// 工具注册命名 `mcp.<server>.<tool>`（与插件裸工具名区分），doc_source
/// `plugin:__global__:mcp:{server}:{tool}`（复用 mcp_tool_meta / unregister_mcp_by_plugin）。
pub const GLOBAL_MCP_KEY: &str = "__global__";

/// 单个 MCP server 的运行状态。
#[derive(Debug, Clone, Default)]
pub struct McpServerStatus {
    pub server_name: String,
    pub healthy: bool,
}

/// 插件级 MCP 运行状态（watchdog 维护，供 UI degraded 展示）。
#[derive(Debug, Clone, Default)]
pub struct PluginMcpStatus {
    pub servers: Vec<McpServerStatus>,
    /// 连续重启失败次数（指数退避）。
    pub restart_count: u32,
    pub last_error: Option<String>,
    /// 已达重试上限，停止自动重启（UI 显示 degraded）。
    pub degraded: bool,
    /// 下次重试时间（unix ms；0 = 立即）。
    pub next_attempt_ms: u64,
}

impl PluginMcpStatus {
    fn backoff_ms(n: u32) -> u64 {
        // 1s → 2s → 4s → 8s → 16s → 30s（封顶）
        (1_000u64 << n.min(5)).min(30_000)
    }
}

/// MCP 会话管理器：按插件 id 持有已连接的 client，禁用/卸载时关闭；
/// watchdog 通过状态表驱动崩溃重启与 degraded 展示。
#[derive(Default)]
pub struct McpSessionManager {
    sessions: RwLock<HashMap<String, Vec<Arc<McpClient>>>>,
    statuses: RwLock<HashMap<String, PluginMcpStatus>>,
}

impl McpSessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, plugin_id: &str, clients: Vec<Arc<McpClient>>) {
        let servers = clients
            .iter()
            .map(|c| McpServerStatus {
                server_name: c.server_name().to_string(),
                healthy: true,
            })
            .collect();
        self.sessions.write().insert(plugin_id.to_string(), clients);
        self.statuses.write().insert(
            plugin_id.to_string(),
            PluginMcpStatus {
                servers,
                ..Default::default()
            },
        );
    }

    /// 是否已有该插件会话（避免重复启动子进程）。
    pub fn has_session(&self, plugin_id: &str) -> bool {
        self.sessions.read().contains_key(plugin_id)
    }

    /// 关闭某插件全部 MCP 会话并移除记录（幂等）。
    pub fn shutdown_plugin(&self, plugin_id: &str) -> usize {
        let removed = self.sessions.write().remove(plugin_id);
        self.statuses.write().remove(plugin_id);
        let n = removed.as_ref().map(|v| v.len()).unwrap_or(0);
        if let Some(clients) = removed {
            for c in &clients {
                c.kill_child();
            }
        }
        n
    }

    /// 插件任一 MCP server 存活（watchdog 崩溃探测）。
    pub fn any_alive(&self, plugin_id: &str) -> bool {
        let g = self.sessions.read();
        let Some(clients) = g.get(plugin_id) else {
            return false;
        };
        clients.iter().any(|c| c.is_alive())
    }

    /// 插件 MCP 运行状态快照。
    pub fn status(&self, plugin_id: &str) -> Option<PluginMcpStatus> {
        self.statuses.read().get(plugin_id).cloned()
    }

    /// 插件 MCP 是否已进入 degraded（重试达上限，UI 显示）。
    pub fn is_degraded(&self, plugin_id: &str) -> bool {
        self.statuses
            .read()
            .get(plugin_id)
            .is_some_and(|s| s.degraded)
    }

    /// 记录一次重启/启动失败：指数退避 + 达上限 degraded。
    pub fn mark_failure(&self, plugin_id: &str, error: &str, now_ms: u64) {
        let mut g = self.statuses.write();
        let st = g.entry(plugin_id.to_string()).or_default();
        st.restart_count += 1;
        st.last_error = Some(error.to_string());
        st.next_attempt_ms = now_ms + PluginMcpStatus::backoff_ms(st.restart_count);
        st.degraded = st.restart_count >= MAX_MCP_RESTART_FAILURES;
    }
}

/// 启动插件声明的全部 MCP server 并注册其工具到 ToolRegistry。
/// 返回已连接 client（由调用方存入 [`McpSessionManager`]）。
pub fn activate_mcp_servers(
    tools: &crate::tools::ToolRegistry,
    record: &PluginRecord,
) -> Result<Vec<Arc<McpClient>>> {
    activate_mcp_servers_with(
        tools,
        &record.id,
        &record.dir,
        &record.manifest.mcp_servers.server,
        None,
    )
}

/// 在给定执行环境 / 会话身份下启动插件声明的 MCP server 并注册工具。
///
/// 会话召唤专家时用：插件可能未全局启用，但召唤会话里必须能用它的 MCP 工具。
/// stdio 走 `connect_stdio_in(..., Some(session_user_id))`（用户作用域）；http 在
/// `SessionUserIdGuard` 作用域内连接，让 `${secrets.*}` 按该用户解析。
pub fn activate_mcp_servers_in(
    tools: &crate::tools::ToolRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
    session_user_id: &str,
) -> Result<Vec<Arc<McpClient>>> {
    activate_mcp_servers_with(
        tools,
        &record.id,
        &record.dir,
        &record.manifest.mcp_servers.server,
        Some((env, session_user_id)),
    )
}

/// P2b：启动全局（非插件）MCP server（来自 pointer-server.toml）。
/// 相对 command 以配置文件所在目录（base_dir）为基准。
pub fn activate_global_mcp_servers(
    tools: &crate::tools::ToolRegistry,
    decls: &[McpServerDecl],
    base_dir: &Path,
) -> Result<Vec<Arc<McpClient>>> {
    activate_mcp_servers_with(tools, GLOBAL_MCP_KEY, base_dir, decls, None)
}

fn activate_mcp_servers_with(
    tools: &crate::tools::ToolRegistry,
    plugin_id: &str,
    base_dir: &Path,
    decls: &[McpServerDecl],
    session_ctx: Option<(&Arc<dyn crate::env::Environment>, &str)>,
) -> Result<Vec<Arc<McpClient>>> {
    let mut clients = Vec::new();
    for decl in decls {
        let client = if decl.transport == "http" {
            if let Some((_env, uid)) = session_ctx {
                // 同步函数：guard 不跨 await，仅在连接 / 密钥解析期间生效。
                let _guard =
                    crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
                McpClient::connect_http(plugin_id, decl)
            } else {
                McpClient::connect_http(plugin_id, decl)
            }
        } else if let Some((env, uid)) = session_ctx {
            McpClient::connect_stdio_in(plugin_id, base_dir, decl, env, Some(uid))
        } else if plugin_id == GLOBAL_MCP_KEY {
            log::info!("mcp: spawn global stdio server {}", decl.name);
            // 全局 MCP 是进程级配置：没有用户可归属，显式传 None。
            McpClient::connect_stdio_in(
                plugin_id,
                base_dir,
                decl,
                &crate::env::process_io(),
                None,
            )
        } else {
            McpClient::connect_stdio(plugin_id, base_dir, decl)
        };
        match client {
            Ok(client) => match client.list_tools() {
                Ok(tool_infos) => {
                    let tool_infos = filter_mcp_tools(
                        tool_infos,
                        &decl.enabled_tools,
                        &decl.disabled_tools,
                        &decl.tools,
                    );
                    for info in tool_infos {
                        register_mcp_tool(tools, plugin_id, base_dir, decl, &client, info);
                    }
                    // 注册刷新钩子：client 收到 `notifications/tools/list_changed` 后，
                    // 下一轮工具组装前由 `ToolRegistry::refresh_mcp_tools_if_changed`
                    // 触发重新 `tools/list` 并替换该 server 的工具。
                    let hook_key = mcp_refresh_hook_key(plugin_id, &decl.name);
                    let hook_client = client.clone();
                    let hook_decl = decl.clone();
                    let hook_plugin_id = plugin_id.to_string();
                    let hook_base_dir = base_dir.to_path_buf();
                    tools.set_mcp_refresh_hook(
                        hook_key,
                        Arc::new(move |tools| {
                            refresh_mcp_server_tools(
                                tools,
                                &hook_plugin_id,
                                &hook_base_dir,
                                &hook_decl,
                                &hook_client,
                            );
                        }),
                    );
                    clients.push(client);
                }
                Err(e) => {
                    // 单个 server 的 tools/list 失败只跳过它，不影响其余 server 装配。
                    log::warn!(
                        "MCP ({plugin_id}) server `{}` tools/list 失败，跳过: {e:#}",
                        decl.name
                    );
                }
            },
            Err(e) => {
                log::warn!(
                    "MCP ({plugin_id}) server `{}` 启动失败，跳过: {e:#}",
                    decl.name
                );
            }
        }
    }
    Ok(clients)
}

/// MCP 刷新钩子 key：`plugin:{plugin_id}:{server}`（插件与全局 MCP 共用；
/// 全局 `plugin_id` 为 [`GLOBAL_MCP_KEY`]）。
pub fn mcp_refresh_hook_key(plugin_id: &str, server: &str) -> String {
    format!("plugin:{plugin_id}:{server}")
}

/// `notifications/tools/list_changed` 后的单个 MCP server 刷新：
///
/// 取 `client.take_tools_changed()`，无变化直接返回；有变化则重新 `tools/list`
/// （自动分页）→ 沿用 `filter_mcp_tools` 策略过滤 → 只注销该 plugin/server 的旧
/// 工具 → 重新注册。其他 server 与其他插件的工具保持不变；失败只 warn。
pub fn refresh_mcp_server_tools(
    tools: &crate::tools::ToolRegistry,
    plugin_id: &str,
    base_dir: &Path,
    decl: &McpServerDecl,
    client: &Arc<McpClient>,
) {
    if !client.take_tools_changed() {
        return;
    }
    let tool_infos = match client.list_tools() {
        Ok(t) => t,
        Err(e) => {
            log::warn!(
                "MCP ({plugin_id}) server `{}` 刷新 tools/list 失败，保留现有工具: {e:#}",
                decl.name
            );
            return;
        }
    };
    let tool_infos = filter_mcp_tools(
        tool_infos,
        &decl.enabled_tools,
        &decl.disabled_tools,
        &decl.tools,
    );
    let removed = tools.unregister_mcp_server(plugin_id, &decl.name);
    for info in tool_infos {
        register_mcp_tool(tools, plugin_id, base_dir, decl, client, info);
    }
    log::info!(
        "MCP ({plugin_id}) server `{}` 工具列表已刷新（移除旧工具 {removed} 个）",
        decl.name
    );
}

/// 把 `mcp.<server>.<tool>` 转成 OpenAI 兼容的 wire 工具名（`^[a-zA-Z0-9_-]+$`）。
/// 非 ASCII（中文 server 名）、点号、空格等统一转为 `_` 并压缩连续下划线，
/// 保留 ASCII 可读片段（如 `query-docs`）；handler 仍用原始 server/tool 调用。
pub(crate) fn sanitize_mcp_wire_name(server: &str, tool: &str) -> String {
    let raw = format!("mcp.{server}.{tool}");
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
        // 极端情况：server 与 tool 全部非 ASCII
        format!("mcp_tool_{}", tool.len())
    } else {
        out
    }
}

fn spawn_stdio_child(
    command_path: &Path,
    argv: &[String],
    opts: SpawnOptions,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<Box<dyn ChildHandle>> {
    env.spawn(argv, opts)
        .map_err(|e| anyhow!("启动 MCP server 失败 ({}): {e}", command_path.display()))
}

// ---------------------------------------------------------------------------
// P0-7：沙箱会话里的 stdio MCP 长驻会话缓存
// ---------------------------------------------------------------------------
//
// 沙箱档位下宿主注册时拿到的 client 是宿主进程里的（不能用）；以前每次工具调用
// 都 `connect_stdio_in` 起一个新进程，有状态 MCP 会丢状态。这里按
// `conversation_id + plugin_id + server_name` 缓存会话环境里的长驻 client：
// 同会话同 server 复用同一进程；会话删除 / 插件注销时释放（`Drop` 会 kill 子进程）。

/// key = `"{conversation_id}\0{plugin_id}\0{server_name}"`（`\0` 分隔，清理时按字段精确匹配）。
fn stdio_session_key(conversation_id: &str, plugin_id: &str, server_name: &str) -> String {
    format!("{conversation_id}\0{plugin_id}\0{server_name}")
}

static SANDBOX_STDIO_SESSIONS: OnceLock<RwLock<HashMap<String, Arc<McpClient>>>> = OnceLock::new();

fn sandbox_stdio_sessions() -> &'static RwLock<HashMap<String, Arc<McpClient>>> {
    SANDBOX_STDIO_SESSIONS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 取某会话下某沙箱 stdio MCP server 的长驻 client；没有 / 已死则用 `connect` 新建。
///
/// - 连接失败（`connect` 返回 `Err`）不插入缓存；
/// - 并发下若别的线程已插入存活 client，复用它（新建的那个丢弃即 kill）。
fn sandbox_stdio_session(
    conversation_id: &str,
    plugin_id: &str,
    server_name: &str,
    connect: impl FnOnce() -> Result<Arc<McpClient>>,
) -> Result<Arc<McpClient>> {
    let key = stdio_session_key(conversation_id, plugin_id, server_name);
    {
        let g = sandbox_stdio_sessions().read();
        if let Some(existing) = g.get(&key).cloned() {
            if existing.is_alive() {
                return Ok(existing);
            }
            drop(g);
            let mut w = sandbox_stdio_sessions().write();
            if let Some(cur) = w.get(&key) {
                if Arc::ptr_eq(cur, &existing) || !cur.is_alive() {
                    w.remove(&key);
                } else {
                    return Ok(cur.clone());
                }
            }
        }
    }
    let client = connect()?;
    let mut g = sandbox_stdio_sessions().write();
    if let Some(cur) = g.get(&key) {
        if cur.is_alive() {
            return Ok(cur.clone());
        }
    }
    g.insert(key, client.clone());
    Ok(client)
}

/// 调用失败后：进程仍活着就保留缓存（下次重试同一进程）；进程已死则移除，下次重建。
fn forget_sandbox_stdio_session_if_dead(
    conversation_id: &str,
    plugin_id: &str,
    server_name: &str,
    client: &Arc<McpClient>,
) {
    if client.is_alive() {
        return;
    }
    let key = stdio_session_key(conversation_id, plugin_id, server_name);
    let mut g = sandbox_stdio_sessions().write();
    if g.get(&key).is_some_and(|cur| Arc::ptr_eq(cur, client)) {
        g.remove(&key);
    }
}

/// 会话被删除时释放该会话下所有沙箱 stdio MCP 长驻进程。
pub fn forget_stdio_sessions_for_conversation(conversation_id: &str) {
    let cid = conversation_id.trim();
    if cid.is_empty() {
        return;
    }
    let removed: Vec<Arc<McpClient>> = {
        let mut g = sandbox_stdio_sessions().write();
        let keys: Vec<String> = g
            .keys()
            .filter(|k| k.split('\0').next() == Some(cid))
            .cloned()
            .collect();
        keys.into_iter().filter_map(|k| g.remove(&k)).collect()
    };
    // 锁外释放：Drop 会 kill 子进程，不占缓存锁。
    drop(removed);
}

/// 插件 / 全局 MCP 被禁用或注销时释放该 plugin_id 下所有沙箱 stdio MCP 长驻进程。
pub fn forget_stdio_sessions_for_plugin(plugin_id: &str) {
    let pid = plugin_id.trim();
    if pid.is_empty() {
        return;
    }
    let removed: Vec<Arc<McpClient>> = {
        let mut g = sandbox_stdio_sessions().write();
        let keys: Vec<String> = g
            .keys()
            .filter(|k| k.split('\0').nth(1) == Some(pid))
            .cloned()
            .collect();
        keys.into_iter().filter_map(|k| g.remove(&k)).collect()
    };
    drop(removed);
}

#[cfg(test)]
fn sandbox_stdio_session_keys() -> Vec<String> {
    let mut keys: Vec<String> = sandbox_stdio_sessions().read().keys().cloned().collect();
    keys.sort();
    keys
}

fn register_mcp_tool(
    tools: &crate::tools::ToolRegistry,
    plugin_id: &str,
    plugin_dir: &Path,
    decl: &McpServerDecl,
    client: &Arc<McpClient>,
    info: McpToolInfo,
) {
    if info.name.trim().is_empty() {
        return;
    }
    let tool_name = info.name.clone();
    // 格式 `plugin:{id}:mcp:{server}:{tool}`：`:mcp:` 标识 MCP 工具（重启时
    // 精确注销），server 供 McpRequest Span 埋点解析。
    let doc_source: std::borrow::Cow<'static, str> = std::borrow::Cow::Owned(format!(
        "plugin:{plugin_id}:mcp:{}:{}",
        decl.name, tool_name
    ));
    // 规范名统一为 `mcp__<sanitized server>__<sanitized tool>`（插件与全局 MCP 一致）；
    // 旧裸工具名 / `mcp.<server>.<tool>` / `mcp_<server>_<tool>` 保留为 deferred 别名。
    let entry_name = crate::tools::canonical_mcp_tool_name(&decl.name, &tool_name);
    register_mcp_tool_with(
        tools,
        plugin_id,
        plugin_dir,
        decl,
        client,
        info,
        entry_name,
        doc_source,
        decl.timeout.map(Duration::from_millis),
    );
}

/// 自定义工具名 / doc_source / 调用超时的 MCP 工具注册（连接器运行时复用）。
///
/// `entry_name` 由调用方保证是 OpenAI 合法 wire 名；handler 仍用 `info.name`
/// 原始工具名调用 MCP server。`call_timeout` 为 `None` 时用默认超时。
#[allow(clippy::too_many_arguments)]
pub fn register_mcp_tool_with(
    tools: &crate::tools::ToolRegistry,
    plugin_id: &str,
    plugin_dir: &Path,
    decl: &McpServerDecl,
    client: &Arc<McpClient>,
    info: McpToolInfo,
    entry_name: String,
    doc_source: std::borrow::Cow<'static, str>,
    call_timeout: Option<Duration>,
) {
    if info.name.trim().is_empty() {
        return;
    }
    let client = client.clone();
    let tool_name = info.name.clone();
    let description = if info.description.trim().is_empty() {
        format!("{tool_name}（MCP {server}）", server = decl.name)
    } else {
        info.description.trim().to_string()
    };
    let aliases = crate::tools::mcp_tool_aliases(&decl.name, &tool_name, &entry_name);
    let plugin_dir = plugin_dir.to_path_buf();
    let session_decl = decl.clone();
    let plugin_id_owned = plugin_id.to_string();
    let stdio = client.is_stdio();
    let call_timeout = call_timeout.unwrap_or(Duration::from_millis(DEFAULT_MCP_CALL_TIMEOUT_MS));
    let output_token_limit = decl.output_token_limit;
    let policy = decl.tools.get(info.name.trim());
    let risk_level = resolve_mcp_tool_risk(&info, policy);
    let needs_approval = resolve_mcp_tool_needs_approval(
        &info,
        policy,
        decl.default_tools_approval_mode.as_deref(),
    );
    // 宿主上的 stdio 进程只给本地档位用。沙箱会话在自己的环境里另起一份，
    // 不能借宿主进程执行命令。HTTP MCP 连的是远端服务，不经过宿主进程。
    // 环境由工具分发点给出的 `&SessionCtx` 显式提供：这里不再查线程绑定，
    // 也不按会话 id 兜底——拿到的就是这一次调用的环境。
    let handler: ToolHandler = Arc::new(move |ctx, args: Value| -> Result<String> {
        let cid = ctx.conversation_id().to_string();
        let session_user_id = crate::tools::context::current_tool_context()
            .map(|tc| tc.session_user_id().to_string())
            .unwrap_or_else(|| ctx.user_id().to_string());
        let env = ctx.io_arc();
        // 环境必须属于这次调用的会话用户：身份为空时按宿主口径处理（与原行为一致）。
        let suits = crate::env::session_env::env_matches_session_user(env.as_ref(), &session_user_id);
        let sandbox = suits && !env.path_map().is_host_passthrough();
        let out = if sandbox && stdio {
            // P0-7：按 conversation + plugin + server 复用长驻 stdio 会话（状态保留）。
            let session = sandbox_stdio_session(
                &cid,
                &plugin_id_owned,
                &session_decl.name,
                || {
                    log::info!(
                        "mcp: stdio call in session environment conversation={cid} server={} tool={tool_name}",
                        session_decl.name
                    );
                    McpClient::connect_stdio_in(
                        &plugin_id_owned,
                        &plugin_dir,
                        &session_decl,
                        &env,
                        Some(&session_user_id),
                    )
                },
            )?;
            let call_result = session.call_tool_with_timeout(&tool_name, args, call_timeout);
            if call_result.is_err() {
                forget_sandbox_stdio_session_if_dead(
                    &cid,
                    &plugin_id_owned,
                    &session_decl.name,
                    &session,
                );
            }
            call_result?
        } else {
            if stdio {
                crate::env::ensure_host_execution_allowed(&cid, "MCP 工具调用")?;
            }
            client.call_tool_with_timeout(&tool_name, args, call_timeout)?
        };
        Ok(truncate_mcp_output(out, output_token_limit))
    });

    let mut entry = ToolEntry::new(
        entry_name,
        doc_source,
        risk_level,
        needs_approval,
        description,
        handler,
    )
    .with_plugin_id(plugin_id.to_string())
    .with_force_approval(needs_approval);
    if let Some(schema) = info.input_schema {
        entry = entry.with_schema(schema);
    }
    tools.register_deferred(entry, &aliases);
    log::info!("MCP ({plugin_id}) 工具已注册（server `{}`）", decl.name);
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use crate::plugins::manifest;
    use std::fs;
    use std::path::PathBuf;

    fn write_mcp_plugin(root: &Path, server_json: &str) -> PathBuf {
        let dir = root.join("com.example.mcp");
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(
            dir.join("pointer-plugin.toml"),
            r#"
[plugin]
id = "com.example.mcp"
name = "MCP Demo"
version = "1.0.0"
api_version = "v1"
"#,
        )
        .unwrap();
        fs::write(dir.join("server.json"), server_json).unwrap();
        dir
    }

    fn write_server_script(dir: &Path, name: &str, body: &str) {
        let path = dir.join("bin").join(name);
        fs::write(&path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn mcp_connect_list_and_call() {
        // MCP server 脚本要真跑；Windows 上没有 POSIX shell，跳过。
        if crate::env::skip_test_without_posix_shell("mcp_connect_list_and_call") {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        // 极简 MCP server：bash 逐行读 JSON-RPC，initialize/tools/list/tools/call 各回一条。
        write_server_script(
            &dir,
            "demo-mcp",
            r#"#!/bin/bash
while IFS= read -r line; do
  if echo "$line" | grep -q '"initialize"'; then
    echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"demo","version":"1.0"}}}'
  elif echo "$line" | grep -q '"tools/list"'; then
    echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}}]}}'
  elif echo "$line" | grep -q '"tools/call"'; then
    echo '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"mcp-echo-ok"}],"isError":false}}'
  fi
done
"#,
        );
        let decl =
            manifest::parse(&fs::read_to_string(dir.join("pointer-plugin.toml")).unwrap()).unwrap();
        let mcp_decl = McpServerDecl {
            name: "demo".into(),
            transport: "stdio".into(),
            command: "bin/demo-mcp".into(),
            args: vec![],
            env: HashMap::new(),
            url: None,
            headers: None,
            ..Default::default()
        };

        let _session = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots("mcp-test", root, root, root).expect("session"),
        );
        // 会话身份同样是显式来源：插件 MCP 必须有归属用户。
        let _user = crate::session_user_env::SessionUserIdGuard::enter("mcp-test".into());
        let client = McpClient::connect_stdio("com.example.mcp", &dir, &mcp_decl).expect("connect");
        let tools = client.list_tools().expect("list tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "echo");
        let out = client
            .call_tool("echo", json!({"text": "hi"}))
            .expect("call");
        assert_eq!(out, "mcp-echo-ok");
        client.kill_child();
        let _ = decl;
    }

    #[test]
    fn parse_http_mcp_response_handles_plain_json() {
        // application/json 响应：直接解析。
        let body = "{\"result\":{\"tools\":[]},\"jsonrpc\":\"2.0\",\"id\":2}";
        let v = parse_http_mcp_response(body).expect("parse");
        assert_eq!(v["id"], 2);
    }

    #[test]
    fn parse_http_mcp_response_handles_sse_data_line() {
        // 简化 SSE：整段以 data: 开头（历史兼容）。
        let body = "data: {\"result\":{\"tools\":[]},\"jsonrpc\":\"2.0\",\"id\":2}\n";
        let v = parse_http_mcp_response(body).expect("parse");
        assert_eq!(v["id"], 2);
    }

    #[test]
    fn parse_http_mcp_response_handles_sse_event_line() {
        // 标准 SSE（Context7 等远程 MCP）：以 event: message 开头，data: 携带响应。
        let body =
            "event: message\ndata: {\"result\":{\"protocolVersion\":\"2024-11-05\"},\"jsonrpc\":\"2.0\",\"id\":1}\n";
        let v = parse_http_mcp_response(body).expect("parse");
        assert_eq!(v["id"], 1);
        assert_eq!(v["result"]["protocolVersion"], "2024-11-05");
    }

    // ---- streamable HTTP：会话头回传 / 404 重连 ----

    /// 最小同步 HTTP mock：每个请求调用 handler 返回 (status, headers, body)，
    /// 并记录 (method, headers, raw_text) 供断言。返回 (base_url, seen)。
    fn spawn_http_mock(
        handler: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        >,
    ) -> (
        String,
        Arc<Mutex<Vec<(String, HashMap<String, String>, String)>>>,
    ) {
        use std::io::Read as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<(String, HashMap<String, String>, String)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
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
                let method = lines.next().unwrap_or_default().to_string();
                let mut headers = HashMap::new();
                let mut content_length = 0usize;
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_lowercase(), v.trim().to_string());
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                // 按 Content-Length 截取纯请求体（JSON-RPC 请求体单行 JSON，无 \r\n 干扰）
                let body_start = text
                    .find("\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(text.len())
                    .min(text.len());
                let body = text[body_start..]
                    .chars()
                    .take(content_length)
                    .collect::<String>();
                let (status, hdrs, resp_body) = handler(&method, &headers, &body);
                let mut resp = format!("HTTP/1.1 {status} X\r\n");
                for (k, v) in &hdrs {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                ));
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(resp_body.as_bytes());
                seen2.lock().push((method, headers, body));
            }
        });
        (format!("http://{addr}/mcp"), seen)
    }

    fn http_decl(url: String) -> McpServerDecl {
        McpServerDecl {
            name: "mock".into(),
            transport: "http".into(),
            command: String::new(),
            args: vec![],
            env: HashMap::new(),
            url: Some(url),
            headers: None,
            ..Default::default()
        }
    }

    #[test]
    fn http_transport_follows_202_location_stream() {
        // streamable HTTP 异步形态：POST 返回 202 + Location，客户端须 GET 拉取 SSE 结果。
        let base_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let base_for_handler = base_holder.clone();
        let handler: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        > = Arc::new(move |method, _headers, body| {
            if method.starts_with("GET") {
                let is_init = method.contains("/result/init");
                let payload = if is_init {
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#
                } else {
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"async-tool","description":"From 202 stream","inputSchema":{"type":"object"}}]}}"#
                };
                return (
                    200,
                    vec![("Content-Type".to_string(), "text/event-stream".to_string())],
                    format!("event: message\ndata: {payload}\n"),
                );
            }
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            let base = base_for_handler.lock().clone();
            match m {
                "initialize" => (
                    202,
                    vec![
                        ("Location".to_string(), format!("{base}/result/init")),
                        ("Mcp-Session-Id".to_string(), "sess-202".to_string()),
                    ],
                    String::new(),
                ),
                "tools/list" => (
                    202,
                    vec![("Location".to_string(), format!("{base}/result/list"))],
                    String::new(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, seen) = spawn_http_mock(handler);
        *base_holder.lock() = url.clone();
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let tools = client.list_tools().expect("list_tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "async-tool");
        let seen = seen.lock();
        let get_req = seen
            .iter()
            .find(|(m, _, _)| m.starts_with("GET"))
            .expect("应有 GET /result 拉流请求");
        assert!(
            get_req.0.contains("result"),
            "GET 应命中 Location: {}",
            get_req.0
        );
    }

    #[test]
    fn activate_skips_server_whose_list_tools_fails() {
        // server A 正常；server B tools/list 返回 500 → 只跳过 B，A 的工具仍注册。
        let handler_a: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        > = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"A","version":"1"}}}"#.to_string(),
                ),
                "tools/list" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"tool-a","description":"from A","inputSchema":{"type":"object"}}]}}"#.to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let handler_b: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        > = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"B","version":"1"}}}"#.to_string(),
                ),
                "tools/list" => (500, vec![], "boom".to_string()),
                _ => (202, vec![], String::new()),
            }
        });
        let (url_a, _seen_a) = spawn_http_mock(handler_a);
        let (url_b, _seen_b) = spawn_http_mock(handler_b);
        let tools = crate::tools::ToolRegistry::new();
        let mut decl_a = http_decl(url_a);
        decl_a.name = "server-a".into();
        let mut decl_b = http_decl(url_b);
        decl_b.name = "server-b".into();
        let clients =
            activate_global_mcp_servers(&tools, &[decl_a, decl_b], std::path::Path::new("."))
                .expect("部分 server 失败不应使整批装配失败");
        assert_eq!(clients.len(), 1, "只有 server-a 建立会话");
        let defs = tools.list_defs();
        assert_eq!(defs.len(), 1, "只注册 server-a 的工具");
        assert_eq!(defs[0].name, "mcp__server-a__tool-a");
        // 旧 wire 名 / 点号名 / 裸名保留为 deferred 别名
        assert_eq!(
            tools.resolve_deferred_name("mcp_server-a_tool-a").as_deref(),
            Some("mcp__server-a__tool-a")
        );
        assert_eq!(
            tools.resolve_deferred_name("mcp.server-a.tool-a").as_deref(),
            Some("mcp__server-a__tool-a")
        );
        assert_eq!(
            tools.resolve_deferred_name("tool-a").as_deref(),
            Some("mcp__server-a__tool-a")
        );
        clients[0].kill_child();
    }

    #[tokio::test]
    async fn http_requests_safe_inside_tokio_runtime() {
        // 回归：Cannot drop a runtime panic —— 工具 handler 可能在 tokio 运行时线程执行，
        // blocking client 的创建/释放必须发生在非 tokio 线程。
        let handler: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        > = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#.to_string(),
                ),
                "tools/list" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"}}]}}"#.to_string(),
                ),
                "tools/call" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"pong"}]}}"#.to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, _seen) = spawn_http_mock(handler);
        // 直接在 tokio 运行时线程执行 MCP 请求（修复前 blocking client drop 会 panic）
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let tools = client.list_tools().expect("list_tools");
        assert_eq!(tools.len(), 1);
        let out = client
            .call_tool("echo", json!({ "x": 1 }))
            .expect("call_tool");
        assert_eq!(out, "pong");
        client.kill_child();
    }

    #[test]
    fn http_transport_echoes_session_and_protocol_headers() {
        let handler: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        > = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (
                    200,
                    vec![("Mcp-Session-Id".to_string(), "sess-abc".to_string())],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#.to_string(),
                ),
                "tools/list" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"}}]}}"#.to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, seen) = spawn_http_mock(handler);
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let tools = client.list_tools().expect("list_tools");
        assert_eq!(tools.len(), 1);
        // 等待后台 initialized 通知线程落盘
        std::thread::sleep(Duration::from_millis(300));
        let seen = seen.lock();
        let tool_req = seen
            .iter()
            .find(|(_, _, b)| b.contains("\"tools/list\""))
            .expect("应有 tools/list 请求");
        // 会话与协议版本头必须回传
        assert_eq!(
            tool_req.1.get("mcp-session-id").map(String::as_str),
            Some("sess-abc")
        );
        assert_eq!(
            tool_req.1.get("mcp-protocol-version").map(String::as_str),
            Some("2025-06-18")
        );
        client.kill_child();
    }

    #[test]
    fn sanitize_mcp_wire_name_creates_legal_openai_name() {
        // 中文 server + 点号：转为 ASCII 合法名，保留可读 tool 片段
        let n = sanitize_mcp_wire_name("查询技术文档", "query-docs");
        assert!(n.starts_with("mcp_"), "got {n}");
        assert!(n.ends_with("query-docs"), "got {n}");
        assert!(
            n.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "非法 wire 名: {n}"
        );
        // 全 ASCII 正常保留
        let n2 = sanitize_mcp_wire_name("my-server", "do_thing");
        assert_eq!(n2, "mcp_my-server_do_thing");
        // 全非 ASCII 兜底仍合法
        let n3 = sanitize_mcp_wire_name("查询", "文档");
        assert!(
            n3.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "非法 wire 名: {n3}"
        );
        assert!(!n3.is_empty());
    }

    #[test]
    fn global_mcp_register_uses_legal_wire_name_and_calls_original_tool() {
        // mock：initialize + tools/list（name=query-docs）+ tools/call（记录请求）
        let handler: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        > = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#.to_string(),
                ),
                "tools/list" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"query-docs","description":"Query docs","inputSchema":{"type":"object"}}]}}"#.to_string(),
                ),
                "tools/call" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"docs!"}]}}"#.to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, seen) = spawn_http_mock(handler);
        let tools = crate::tools::ToolRegistry::new();
        let decl = http_decl(url);
        let clients = activate_mcp_servers_with(
            &tools,
            GLOBAL_MCP_KEY,
            std::path::Path::new("."),
            std::slice::from_ref(&decl),
            None,
        )
        .expect("activate");
        assert_eq!(clients.len(), 1);

        let defs = tools.list_defs();
        assert_eq!(defs.len(), 1);
        let name = &defs[0].name;
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "注册的 wire 名非法（OpenAI 会 400）: {name}"
        );

        // OpenAI tools 载荷：description 应保留 MCP 原始描述（模型识别工具用途的唯一依据）
        let wire = tools.openai_tools(std::slice::from_ref(name));
        assert_eq!(wire.len(), 1);
        let desc = wire[0]["function"]["description"].as_str().unwrap_or("");
        assert!(
            desc.contains("Query docs"),
            "MCP 工具描述不应被 compact，got: {desc:?}"
        );
        assert!(
            !desc.contains("parameters in schema"),
            "MCP 工具描述不应是 compact 占位，got: {desc:?}"
        );

        // 通过注册名调用 → 底层应调用原始工具名 query-docs
        tools
            .invoke(
                &crate::tools::context::ToolContext::local_default(),
                name,
                json!({ "q": "tokio" }),
            )
            .expect("invoke");
        std::thread::sleep(Duration::from_millis(300));
        let seen = seen.lock();
        let call = seen
            .iter()
            .find(|(_, _, b)| b.contains("\"tools/call\""))
            .expect("应有 tools/call 请求");
        assert!(
            call.2.contains("\"name\":\"query-docs\""),
            "handler 应使用原始工具名，got: {}",
            call.2
        );
        clients[0].kill_child();
    }

    #[test]
    fn http_transport_reinitializes_on_404() {
        #[derive(Default)]
        struct St {
            init_count: u32,
            list_count: u32,
        }
        let st = Arc::new(Mutex::new(St::default()));
        let st2 = st.clone();
        let handler: Arc<
            dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
                + Send
                + Sync,
        > = Arc::new(move |_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            let mut st = st2.lock();
            match m {
                "initialize" => {
                    st.init_count += 1;
                    let sid = if st.init_count == 1 {
                        "sess-old"
                    } else {
                        "sess-new"
                    };
                    (
                        200,
                        vec![("Mcp-Session-Id".to_string(), sid.to_string())],
                        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"1"}}}"#.to_string(),
                    )
                }
                "tools/list" => {
                    st.list_count += 1;
                    if st.list_count == 1 {
                        // 业务请求触发 404：会话失效
                        (404, vec![], String::new())
                    } else {
                        (
                            200,
                            vec![],
                            r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"}}]}}"#.to_string(),
                        )
                    }
                }
                _ => (202, vec![], String::new()),
            }
        });
        let (url, seen) = spawn_http_mock(handler);
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let tools = client.list_tools().expect("404 后自动重连应成功");
        assert_eq!(tools.len(), 1);
        let st = st.lock();
        assert_eq!(st.init_count, 2, "应重新 initialize 一次");
        assert_eq!(st.list_count, 2, "404 后应重试一次");
        drop(st);
        std::thread::sleep(Duration::from_millis(300));
        let seen = seen.lock();
        let last_tools = seen
            .iter().rfind(|(_, _, b)| b.contains("\"tools/list\""))
            .unwrap();
        assert_eq!(
            last_tools.1.get("mcp-session-id").map(String::as_str),
            Some("sess-new"),
            "重连后应使用新会话 id"
        );
        client.kill_child();
    }

    /// 用户作用域的 MCP 拿不到身份就直接拒绝；进程级全局 MCP（`None`）照旧启动。
    #[test]
    fn connect_stdio_in_rejects_empty_session_user() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        write_server_script(
            &dir,
            "demo-mcp",
            "#!/bin/bash\nwhile IFS= read -r line; do\n  if echo \"$line\" | grep -q '\"initialize\"'; then\n    echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"demo\",\"version\":\"1.0\"}}}'\n  elif echo \"$line\" | grep -q '\"tools/list\"'; then\n    echo '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[]}}'\n  fi\ndone\n",
        );
        let mcp_decl = McpServerDecl {
            name: "demo".into(),
            transport: "stdio".into(),
            command: "bin/demo-mcp".into(),
            args: vec![],
            env: HashMap::new(),
            url: None,
            headers: None,
            ..Default::default()
        };
        let session = crate::env::SessionEnv::open_roots("mcp-test", root, root, root)
            .expect("session");
        let env = session.environment();

        // 空身份：拒绝，不启进程。
        let err = match McpClient::connect_stdio_in("com.example.mcp", &dir, &mcp_decl, &env, Some("  "))
        {
            Ok(_) => panic!("empty session user must be rejected"),
            Err(err) => err,
        };
        assert!(
            format!("{err:#}").contains("缺少会话身份"),
            "unexpected error: {err:#}"
        );

        // 进程级全局 MCP 显式传 None：没有用户可归属，正常启动。
        // 这一段要真起子进程；Windows 上没有 POSIX shell，跳过。上面的拒绝断言不依赖它。
        if crate::env::skip_test_without_posix_shell("connect_stdio_in_rejects_empty_session_user") {
            return;
        }
        let client = McpClient::connect_stdio_in(GLOBAL_MCP_KEY, &dir, &mcp_decl, &env, None)
            .expect("global mcp connect");
        client.kill_child();
    }

    // ---- P0-5：工具过滤 / annotations 风险 / 审批策略 / 输出截断 ----

    fn tool_info(name: &str, annotations: Option<Value>) -> McpToolInfo {
        McpToolInfo {
            name: name.into(),
            description: String::new(),
            input_schema: None,
            annotations,
        }
    }

    #[test]
    fn filter_mcp_tools_applies_enabled_disabled_and_per_tool_enabled() {
        let tools = vec![
            tool_info("echo", None),
            tool_info("drop", None),
            tool_info("hidden", None),
            tool_info("extra", None),
        ];
        let policies = HashMap::from([(
            "hidden".to_string(),
            McpToolPolicy {
                enabled: Some(false),
                ..Default::default()
            },
        )]);
        let enabled = vec![
            "echo".to_string(),
            "drop".to_string(),
            "hidden".to_string(),
        ];
        let disabled = vec!["drop".to_string()];
        let kept = filter_mcp_tools(tools.clone(), &enabled, &disabled, &policies);
        let names: Vec<&str> = kept.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["echo"]);

        // enabled_tools 为空：只受 disabled / per-tool enabled 约束。
        let kept = filter_mcp_tools(tools, &[], &disabled, &policies);
        let names: Vec<&str> = kept.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["echo", "extra"]);
    }

    #[test]
    fn risk_level_follows_policy_then_annotations() {
        let destructive = tool_info("d", Some(json!({"destructiveHint": true})));
        assert_eq!(resolve_mcp_tool_risk(&destructive, None), "high");
        let writable = tool_info("w", Some(json!({"readOnlyHint": false})));
        assert_eq!(resolve_mcp_tool_risk(&writable, None), "medium");
        let readonly = tool_info("r", Some(json!({"readOnlyHint": true})));
        assert_eq!(resolve_mcp_tool_risk(&readonly, None), "low");
        assert_eq!(resolve_mcp_tool_risk(&tool_info("n", None), None), "low");

        // per-tool risk_level 覆盖 annotations。
        let policy = McpToolPolicy {
            risk_level: Some("low".into()),
            ..Default::default()
        };
        assert_eq!(resolve_mcp_tool_risk(&destructive, Some(&policy)), "low");
    }

    #[test]
    fn approval_mode_precedence_and_unknown_values() {
        let destructive = tool_info("d", Some(json!({"destructiveHint": true})));
        // annotations destructiveHint → prompt。
        assert!(resolve_mcp_tool_needs_approval(&destructive, None, None));
        // server 默认覆盖 annotations。
        assert!(!resolve_mcp_tool_needs_approval(
            &destructive,
            None,
            Some("auto")
        ));
        // per-tool 覆盖 server 默认。
        let auto_policy = McpToolPolicy {
            approval_mode: Some("auto".into()),
            ..Default::default()
        };
        assert!(!resolve_mcp_tool_needs_approval(
            &destructive,
            Some(&auto_policy),
            Some("prompt")
        ));
        let prompt_policy = McpToolPolicy {
            approval_mode: Some("prompt".into()),
            ..Default::default()
        };
        assert!(resolve_mcp_tool_needs_approval(
            &tool_info("x", None),
            Some(&prompt_policy),
            Some("auto")
        ));
        // server 默认对无 annotations 的工具生效。
        assert!(resolve_mcp_tool_needs_approval(
            &tool_info("x", None),
            None,
            Some("prompt")
        ));
        for raw in ["prompt", "approve", "manual", "required", "always"] {
            assert_eq!(
                normalize_mcp_approval_mode(raw, "t"),
                McpApprovalMode::Prompt,
                "{raw}"
            );
        }
        for raw in ["auto", "never", "off"] {
            assert_eq!(
                normalize_mcp_approval_mode(raw, "t"),
                McpApprovalMode::Auto,
                "{raw}"
            );
        }
        // 未知值按 auto。
        assert_eq!(
            normalize_mcp_approval_mode("bogus", "t"),
            McpApprovalMode::Auto
        );
    }

    #[test]
    fn truncate_mcp_output_limits_chars_by_token_budget() {
        let text = "a".repeat(100);
        assert_eq!(truncate_mcp_output(text.clone(), None), text);
        assert_eq!(truncate_mcp_output(text.clone(), Some(0)), text);
        // 10 tokens ≈ 40 字符。
        let out = truncate_mcp_output(text, Some(10));
        assert!(out.starts_with(&"a".repeat(40)), "out={out}");
        assert!(out.contains("output_token_limit=10"), "out={out}");
        // 不超限时原样返回。
        assert_eq!(truncate_mcp_output("short".into(), Some(10)), "short");
    }

    type MockHttpHandler = Arc<
        dyn Fn(&str, &HashMap<String, String>, &str) -> (u16, Vec<(String, String)>, String)
            + Send
            + Sync,
    >;

    #[test]
    fn activate_applies_filter_annotations_risk_and_approval_policy() {
        let handler: MockHttpHandler = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"policy","version":"1"}}}"#.to_string(),
                ),
                "tools/list" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[
                        {"name":"echo","description":"echo","inputSchema":{"type":"object"},"annotations":{"destructiveHint":true}},
                        {"name":"read","description":"read","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":false}},
                        {"name":"write","description":"write","inputSchema":{"type":"object"}},
                        {"name":"drop","description":"drop","inputSchema":{"type":"object"}},
                        {"name":"hidden","description":"hidden","inputSchema":{"type":"object"}},
                        {"name":"extra","description":"extra","inputSchema":{"type":"object"}}
                    ]}}"#
                        .to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, _seen) = spawn_http_mock(handler);
        let mut decl = http_decl(url);
        decl.name = "policy".into();
        decl.enabled_tools = vec![
            "echo".into(),
            "read".into(),
            "write".into(),
            "drop".into(),
            "hidden".into(),
        ];
        decl.disabled_tools = vec!["drop".into()];
        decl.tools = HashMap::from([
            (
                "hidden".to_string(),
                McpToolPolicy {
                    enabled: Some(false),
                    ..Default::default()
                },
            ),
            (
                "write".to_string(),
                McpToolPolicy {
                    approval_mode: Some("prompt".into()),
                    risk_level: Some("low".into()),
                    enabled: None,
                },
            ),
        ]);
        let tools = crate::tools::ToolRegistry::new();
        let clients = activate_global_mcp_servers(&tools, &[decl], std::path::Path::new("."))
            .expect("activate");
        assert_eq!(clients.len(), 1);

        let mut names: Vec<String> = tools.list_defs().into_iter().map(|d| d.name).collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "mcp__policy__echo".to_string(),
                "mcp__policy__read".to_string(),
                "mcp__policy__write".to_string()
            ]
        );

        // annotations destructiveHint → high + 强制审批。
        assert_eq!(
            tools.tool_risk_level("mcp__policy__echo").as_deref(),
            Some("high")
        );
        assert!(tools.tool_requires_approval("mcp__policy__echo"));
        assert!(tools.tool_forces_approval("mcp__policy__echo"));
        // readOnlyHint=false → medium，不强制审批。
        assert_eq!(
            tools.tool_risk_level("mcp__policy__read").as_deref(),
            Some("medium")
        );
        assert!(!tools.tool_requires_approval("mcp__policy__read"));
        assert!(!tools.tool_forces_approval("mcp__policy__read"));
        // per-tool policy：risk low + approval prompt 覆盖。
        assert_eq!(
            tools.tool_risk_level("mcp__policy__write").as_deref(),
            Some("low")
        );
        assert!(tools.tool_requires_approval("mcp__policy__write"));
        assert!(tools.tool_forces_approval("mcp__policy__write"));
        clients[0].kill_child();
    }

    #[test]
    fn activate_truncates_tool_output_by_token_limit() {
        let handler: MockHttpHandler = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"policy","version":"1"}}}"#.to_string(),
                ),
                "tools/list" => (
                    200,
                    vec![],
                    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo","inputSchema":{"type":"object"}}]}}"#.to_string(),
                ),
                "tools/call" => {
                    let text = "x".repeat(200);
                    (
                        200,
                        vec![],
                        format!(
                            r#"{{"jsonrpc":"2.0","id":3,"result":{{"content":[{{"type":"text","text":"{text}"}}],"isError":false}}}}"#
                        ),
                    )
                }
                _ => (202, vec![], String::new()),
            }
        });
        let (url, _seen) = spawn_http_mock(handler);
        let mut decl = http_decl(url);
        decl.name = "policy".into();
        decl.output_token_limit = Some(5); // ≈ 20 字符
        let tools = crate::tools::ToolRegistry::new();
        let clients = activate_global_mcp_servers(&tools, &[decl], std::path::Path::new("."))
            .expect("activate");
        let out = tools
            .invoke(
                &crate::tools::context::ToolContext::local_default(),
                "mcp__policy__echo",
                json!({}),
            )
            .expect("invoke");
        assert!(out.starts_with(&"x".repeat(20)), "out={out}");
        assert!(out.contains("output_token_limit=5"), "out={out}");
        clients[0].kill_child();
    }

    // ---- P0-9：tools/list 分页 + notifications/tools/list_changed 动态刷新 ----

    fn init_result_body(name: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-06-18","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"{name}","version":"1"}}}}}}"#
        )
    }

    #[test]
    fn list_tools_paginates_with_next_cursor_and_dedupes() {
        let list_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let list_calls_c = list_calls.clone();
        let handler: MockHttpHandler = Arc::new(move |_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (200, vec![], init_result_body("pager")),
                "tools/list" => {
                    list_calls_c.fetch_add(1, Ordering::SeqCst);
                    let cursor = v
                        .get("params")
                        .and_then(|p| p.get("cursor"))
                        .and_then(|c| c.as_str())
                        .unwrap_or("");
                    let result = match cursor {
                        "" => json!({
                            "tools": [{"name": "a"}, {"name": "a"}],
                            "nextCursor": "c1"
                        }),
                        "c1" => json!({
                            "tools": [{"name": "b"}, {"name": "a"}],
                            "nextCursor": "c2"
                        }),
                        "c2" => json!({"tools": [{"name": "c"}]}),
                        _ => json!({"tools": []}),
                    };
                    (
                        200,
                        vec![],
                        json!({"jsonrpc": "2.0", "id": 2, "result": result}).to_string(),
                    )
                }
                _ => (202, vec![], String::new()),
            }
        });
        let (url, seen) = spawn_http_mock(handler);
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let tools = client.list_tools().expect("list_tools 分页应拉全");
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "c"], "去重并保持首次出现顺序");
        assert_eq!(list_calls.load(Ordering::SeqCst), 3, "应发 3 页请求");
        // 后续页请求确实带上了上一页的 nextCursor。
        let seen = seen.lock();
        let bodies: Vec<&str> = seen
            .iter()
            .filter(|(_, _, b)| b.contains("\"tools/list\""))
            .map(|(_, _, b)| b.as_str())
            .collect();
        assert!(!bodies[0].contains("\"cursor\""), "首页不应带 cursor");
        assert!(bodies[1].contains("\"cursor\":\"c1\""), "第 2 页应带 c1");
        assert!(bodies[2].contains("\"cursor\":\"c2\""), "第 3 页应带 c2");
    }

    #[test]
    fn list_tools_rejects_repeated_cursor() {
        let handler: MockHttpHandler = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (200, vec![], init_result_body("loop")),
                "tools/list" => (
                    200,
                    vec![],
                    json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "result": {"tools": [], "nextCursor": "loop"}
                    })
                    .to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, _seen) = spawn_http_mock(handler);
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let err = client.list_tools().expect_err("cursor 循环必须报错");
        let msg = format!("{err:#}");
        assert!(msg.contains("cursor"), "unexpected: {msg}");
    }

    #[test]
    fn stdio_reader_marks_tools_changed_on_notification() {
        if crate::env::skip_test_without_posix_shell(
            "stdio_reader_marks_tools_changed_on_notification",
        ) {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        // tools/list 响应前先发一条 list_changed 通知：读线程按行顺序处理，
        // 响应返回时标记必已置位（无竞态）。
        write_server_script(
            &dir,
            "changed-mcp",
            r#"#!/bin/bash
while IFS= read -r line; do
  if echo "$line" | grep -q '"initialize"'; then
    echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"demo","version":"1.0"}}}'
  elif echo "$line" | grep -q '"tools/list"'; then
    echo '{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}'
    echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","description":"echo text","inputSchema":{"type":"object"}}]}}'
  fi
done
"#,
        );
        let decl = McpServerDecl {
            name: "changed".into(),
            transport: "stdio".into(),
            command: "bin/changed-mcp".into(),
            ..Default::default()
        };
        let session = crate::env::SessionEnv::open_roots("mcp-test", root, root, root)
            .expect("session");
        let env = session.environment();
        let client =
            McpClient::connect_stdio_in(GLOBAL_MCP_KEY, &dir, &decl, &env, None).expect("connect");
        let tools = client.list_tools().expect("list_tools");
        assert_eq!(tools.len(), 1);
        assert!(client.take_tools_changed(), "通知应置位 tools_changed");
        assert!(!client.take_tools_changed(), "take 后应清零");
        client.kill_child();
    }

    #[test]
    fn refresh_mcp_tools_after_list_changed_updates_registry_and_loaded() {
        let list_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let list_calls_c = list_calls.clone();
        let handler: MockHttpHandler = Arc::new(move |_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            match m {
                "initialize" => (200, vec![], init_result_body("refresher")),
                "tools/list" => {
                    let n = list_calls_c.fetch_add(1, Ordering::SeqCst);
                    let tools_json = if n == 0 {
                        r#"[{"name":"echo","description":"echo","inputSchema":{"type":"object"}},{"name":"old","description":"old","inputSchema":{"type":"object"}}]"#
                    } else {
                        r#"[{"name":"echo","description":"echo","inputSchema":{"type":"object"}},{"name":"new","description":"new","inputSchema":{"type":"object"}}]"#
                    };
                    (
                        200,
                        vec![],
                        format!(
                            r#"{{"jsonrpc":"2.0","id":2,"result":{{"tools":{tools_json}}}}}"#
                        ),
                    )
                }
                _ => (202, vec![], String::new()),
            }
        });
        let (url, _seen) = spawn_http_mock(handler);
        let mut decl = http_decl(url);
        decl.name = "srv".into();
        let tools = crate::tools::ToolRegistry::new();
        let clients = activate_global_mcp_servers(&tools, &[decl], std::path::Path::new("."))
            .expect("activate");
        assert_eq!(clients.len(), 1);
        assert!(tools.is_deferred("mcp__srv__echo"));
        assert!(tools.is_deferred("mcp__srv__old"));
        assert!(!tools.is_registered("mcp__srv__new"));
        let key = crate::tools::ToolRegistry::session_loaded_key("conv-r", Some("inst"));
        tools.mark_loaded(&key, &["mcp__srv__old".to_string()]);
        assert!(tools.loaded_for(&key).contains("mcp__srv__old"));

        // 未收到通知：刷新不发请求。
        tools.refresh_mcp_tools_if_changed();
        assert_eq!(list_calls.load(Ordering::SeqCst), 1);

        // 通知置位后刷新：新增 new、移除 old（含 deferred/别名/loaded）。
        clients[0].mark_tools_changed();
        tools.refresh_mcp_tools_if_changed();
        assert_eq!(list_calls.load(Ordering::SeqCst), 2);
        assert!(tools.is_registered("mcp__srv__echo"));
        assert!(tools.is_registered("mcp__srv__new"));
        assert!(!tools.is_registered("mcp__srv__old"));
        assert!(!tools.is_deferred("mcp__srv__old"));
        assert!(tools.resolve_deferred_name("mcp.srv.old").is_none());
        assert!(!tools.loaded_for(&key).contains("mcp__srv__old"));
        assert_eq!(
            tools.resolve_deferred_name("mcp.srv.new").as_deref(),
            Some("mcp__srv__new")
        );

        // 刷新后钩子保留（同一 client 可再次刷新）。
        assert!(tools
            .mcp_refresh_hook_keys()
            .iter()
            .any(|k| k == "plugin:__global__:srv"));

        // 插件/全局注销时移除钩子。
        tools.unregister_mcp_by_plugin(GLOBAL_MCP_KEY);
        assert!(tools.mcp_refresh_hook_keys().is_empty());
        clients[0].kill_child();
    }

    #[test]
    fn parse_sse_notification_method_filters_responses_and_garbage() {
        assert_eq!(
            parse_sse_notification_method(
                r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#
            )
            .as_deref(),
            Some("notifications/tools/list_changed")
        );
        // 带 id 的响应不算通知。
        assert_eq!(
            parse_sse_notification_method(
                r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#
            ),
            None
        );
        assert_eq!(parse_sse_notification_method(""), None);
        assert_eq!(parse_sse_notification_method("[DONE]"), None);
        assert_eq!(parse_sse_notification_method("not json"), None);
        // 多行 data 拼接后的 JSON 同样可解析。
        assert_eq!(
            parse_sse_notification_method(
                "{\"jsonrpc\":\"2.0\",\n\"method\":\"notifications/tools/list_changed\"}"
            )
            .as_deref(),
            Some("notifications/tools/list_changed")
        );
    }

    /// 支持 streamable HTTP + GET SSE 的 mock：
    /// - POST 按 JSON-RPC method 响应；initialize 声明 `listChanged` 与否由参数决定；
    /// - GET 返回一条 `notifications/tools/list_changed` SSE 事件后关闭连接；
    /// - `tools/list` 首次返回 `echo`，之后返回 `echo` + `extra`（模拟工具列表变化）。
    fn spawn_http_sse_mock(
        list_changed: bool,
    ) -> (
        String,
        Arc<Mutex<Vec<(String, HashMap<String, String>, String)>>>,
    ) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<(String, HashMap<String, String>, String)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let list_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let seen3 = seen2.clone();
                let list_calls = list_calls.clone();
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        let n = match stream.read(&mut tmp) {
                            Ok(0) => break,
                            Ok(n) => n,
                            Err(_) => break,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let text = String::from_utf8_lossy(&buf);
                            let cl = text
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            if buf.len() >= i + 4 + cl {
                                break;
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let mut lines = text.split("\r\n");
                    let method = lines.next().unwrap_or_default().to_string();
                    let mut headers = HashMap::new();
                    for line in lines {
                        if line.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            headers.insert(k.trim().to_lowercase(), v.trim().to_string());
                        }
                    }
                    let body = text
                        .split_once("\r\n\r\n")
                        .map(|(_, b)| b.to_string())
                        .unwrap_or_default();
                    seen3.lock().push((method.clone(), headers, body.clone()));
                    if method.starts_with("GET ") {
                        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{sse}"
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                        std::thread::sleep(Duration::from_millis(200));
                        return;
                    }
                    let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
                    let (status, extra, resp_body) = match m {
                        "initialize" => {
                            let init = json!({
                                "jsonrpc": "2.0",
                                "id": 1,
                                "result": {
                                    "protocolVersion": "2025-06-18",
                                    "capabilities": {"tools": {"listChanged": list_changed}},
                                    "serverInfo": {"name": "sse", "version": "1"}
                                }
                            });
                            (200, "Mcp-Session-Id: sess-sse\r\n", init.to_string())
                        }
                        "tools/list" => {
                            let n = list_calls.fetch_add(1, Ordering::SeqCst);
                            let tools = if n == 0 {
                                json!([{"name": "echo", "description": "echo", "inputSchema": {"type": "object"}}])
                            } else {
                                json!([
                                    {"name": "echo", "description": "echo", "inputSchema": {"type": "object"}},
                                    {"name": "extra", "description": "extra", "inputSchema": {"type": "object"}}
                                ])
                            };
                            (
                                200,
                                "",
                                json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": tools}})
                                    .to_string(),
                            )
                        }
                        _ => (202, "", String::new()),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                });
            }
        });
        (format!("http://{addr}/mcp"), seen)
    }

    #[test]
    fn http_list_changed_sse_marks_tools_changed() {
        let (url, seen) = spawn_http_sse_mock(true);
        let mut decl = http_decl(url);
        decl.name = "sse".into();
        let client = McpClient::connect_http("t", &decl).expect("connect");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut got = false;
        while std::time::Instant::now() < deadline {
            if client.take_tools_changed() {
                got = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(got, "SSE notifications/tools/list_changed 应置位 tools_changed");
        {
            let seen = seen.lock();
            let get = seen
                .iter()
                .find(|(m, _, _)| m.starts_with("GET "))
                .expect("应发起 GET SSE 请求");
            assert_eq!(
                get.1.get("accept").map(String::as_str),
                Some("text/event-stream")
            );
            assert_eq!(
                get.1.get("mcp-session-id").map(String::as_str),
                Some("sess-sse"),
                "GET SSE 应带上 initialize 下发的 session id"
            );
        }
        client.kill_child();
    }

    #[test]
    fn http_no_sse_listener_when_list_changed_not_advertised() {
        let (url, seen) = spawn_http_sse_mock(false);
        let mut decl = http_decl(url);
        decl.name = "sse".into();
        let client = McpClient::connect_http("t", &decl).expect("connect");
        let tools = client.list_tools().expect("list_tools");
        assert_eq!(tools.len(), 1);
        std::thread::sleep(Duration::from_millis(200));
        assert!(!client.take_tools_changed());
        let seen = seen.lock();
        assert!(
            !seen.iter().any(|(m, _, _)| m.starts_with("GET ")),
            "未声明 listChanged 时不应发起 GET SSE"
        );
        drop(seen);
        client.kill_child();
    }

    #[test]
    fn http_sse_list_changed_refreshes_registered_tools() {
        let (url, _seen) = spawn_http_sse_mock(true);
        let mut decl = http_decl(url);
        decl.name = "sse".into();
        let tools = crate::tools::ToolRegistry::new();
        let clients = activate_global_mcp_servers(&tools, &[decl], std::path::Path::new("."))
            .expect("activate");
        assert_eq!(clients.len(), 1);
        assert!(tools.is_deferred("mcp__sse__echo"));
        assert!(!tools.is_deferred("mcp__sse__extra"));

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !tools.is_deferred("mcp__sse__extra") && std::time::Instant::now() < deadline {
            tools.refresh_mcp_tools_if_changed();
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            tools.is_deferred("mcp__sse__extra"),
            "SSE 通知后刷新钩子应重新 tools/list 并注册新增工具"
        );
        assert!(tools.is_deferred("mcp__sse__echo"));
        tools.unregister_mcp_by_plugin(GLOBAL_MCP_KEY);
        clients[0].kill_child();
    }

    // ---- P0-8a：HTTP MCP headers 的 `${secrets.X}` 解析 ----

    fn init_only_handler() -> MockHttpHandler {
        Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            match v.get("method").and_then(|m| m.as_str()).unwrap_or("") {
                "initialize" => (200, vec![], init_result_body("sec")),
                _ => (202, vec![], String::new()),
            }
        })
    }

    #[test]
    fn connect_http_resolves_secret_header() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let uid = "alice-http-secret";
        crate::secret_store::put_secret(uid, "com.example.mcp", "TOKEN", "s3cret-token").unwrap();

        let (url, seen) = spawn_http_mock(init_only_handler());
        let mut decl = http_decl(url);
        decl.headers = Some(HashMap::from([
            (
                "Authorization".to_string(),
                "Bearer ${secrets.TOKEN}".to_string(),
            ),
            ("X-Plain".to_string(), "keep-me".to_string()),
        ]));
        let _identity = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let client = McpClient::connect_http("com.example.mcp", &decl).expect("connect");
        {
            let seen = seen.lock();
            let (_, headers, _) = seen
                .iter()
                .find(|(_, _, b)| b.contains("\"initialize\""))
                .expect("应有 initialize 请求");
            assert_eq!(
                headers.get("authorization").map(String::as_str),
                Some("Bearer s3cret-token"),
                "header 里的密钥占位符应被解析"
            );
            assert_eq!(
                headers.get("x-plain").map(String::as_str),
                Some("keep-me"),
                "普通 header 保持原样"
            );
        }
        client.kill_child();
    }

    #[test]
    fn connect_http_secret_header_fails_closed_without_identity() {
        let (url, seen) = spawn_http_mock(init_only_handler());
        let mut decl = http_decl(url);
        decl.headers = Some(HashMap::from([(
            "Authorization".to_string(),
            "Bearer ${secrets.TOKEN}".to_string(),
        )]));
        // 当前线程没有会话身份：必须在发请求前拒绝，且不能把占位符原样发出去。
        let err = match McpClient::connect_http("com.example.mcp", &decl) {
            Ok(_) => panic!("无身份时必须拒绝"),
            Err(e) => e,
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("缺少会话身份"), "unexpected: {msg}");
        std::thread::sleep(Duration::from_millis(50));
        assert!(seen.lock().is_empty(), "不应发出任何 HTTP 请求");
    }

    #[test]
    fn connect_http_secret_header_fails_closed_when_secret_missing() {
        let _guard = crate::storage::test_app_data_dir_lock();
        let temp = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(temp.path().to_path_buf());
        let uid = "bob-http-missing-secret";

        let (url, seen) = spawn_http_mock(init_only_handler());
        let mut decl = http_decl(url);
        decl.headers = Some(HashMap::from([(
            "Authorization".to_string(),
            "Bearer ${secrets.NOPE}".to_string(),
        )]));
        let _identity = crate::session_user_env::SessionUserIdGuard::enter(uid.to_string());
        let err = match McpClient::connect_http("com.example.mcp", &decl) {
            Ok(_) => panic!("缺少 secret 时必须报错"),
            Err(e) => e,
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("NOPE"), "unexpected: {msg}");
        std::thread::sleep(Duration::from_millis(50));
        assert!(seen.lock().is_empty(), "解析失败不应发出 HTTP 请求");
    }

    #[test]
    fn connect_http_plain_headers_unchanged() {
        let (url, seen) = spawn_http_mock(init_only_handler());
        let mut decl = http_decl(url);
        decl.headers = Some(HashMap::from([
            ("X-Api-Key".to_string(), "plain-value".to_string()),
            // 非 `${secrets.` 的模板占位符不解析，原样发送。
            ("X-Template".to_string(), "${OTHER}".to_string()),
        ]));
        // 没有会话身份也能连（不含密钥占位符）。
        let client = McpClient::connect_http("com.example.mcp", &decl).expect("connect");
        {
            let seen = seen.lock();
            let (_, headers, _) = seen
                .iter()
                .find(|(_, _, b)| b.contains("\"initialize\""))
                .expect("应有 initialize 请求");
            assert_eq!(
                headers.get("x-api-key").map(String::as_str),
                Some("plain-value")
            );
            assert_eq!(
                headers.get("x-template").map(String::as_str),
                Some("${OTHER}")
            );
        }
        client.kill_child();
    }

    // ---- P0-7：沙箱 stdio MCP 长驻会话缓存 ----

    /// 有状态 mock MCP：进程内 `count` 随每次 `tools/call` 递增，输出 `state=N pid=PID`；
    /// 每次进程启动往 `log` 追加一行 `start PID`（用来断言进程只启动一次）。
    fn stateful_stdio_script(log: &Path) -> String {
        format!(
            r#"#!/bin/bash
echo "start $$" >> "{log}"
count=0
while IFS= read -r line; do
  if echo "$line" | grep -q '"initialize"'; then
    echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"stateful","version":"1.0"}}}}}}'
  elif echo "$line" | grep -q '"tools/list"'; then
    echo '{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"state","description":"state","inputSchema":{{"type":"object"}}}}]}}}}'
  elif echo "$line" | grep -q '"tools/call"'; then
    count=$((count+1))
    req_id=$(echo "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    printf '{{"jsonrpc":"2.0","id":%s,"result":{{"content":[{{"type":"text","text":"state=%s pid=%s"}}],"isError":false}}}}\n' "${{req_id:-2}}" "$count" "$$"
  fi
done
"#,
            log = log.display()
        )
    }

    fn stateful_decl() -> McpServerDecl {
        McpServerDecl {
            name: "stateful".into(),
            transport: "stdio".into(),
            command: "bin/stateful-mcp".into(),
            args: vec![],
            env: HashMap::new(),
            url: None,
            headers: None,
            ..Default::default()
        }
    }

    fn connect_stateful(
        env: &Arc<dyn crate::env::Environment>,
        dir: &Path,
        decl: &McpServerDecl,
        uid: &str,
    ) -> Result<Arc<McpClient>> {
        McpClient::connect_stdio_in("plugin:p0-7", dir, decl, env, Some(uid))
    }

    fn start_lines(log: &Path) -> usize {
        fs::read_to_string(log)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    #[test]
    fn sandbox_stdio_session_reuses_process_within_conversation() {
        if crate::env::skip_test_without_posix_shell(
            "sandbox_stdio_session_reuses_process_within_conversation",
        ) {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        let log = root.join("starts.log");
        write_server_script(&dir, "stateful-mcp", &stateful_stdio_script(&log));
        let decl = stateful_decl();
        let session =
            crate::env::SessionEnv::open_roots("p0-7-user", root, root, root).expect("session");
        let env = session.environment();
        let cid = "conv-p0-7-reuse";
        forget_stdio_sessions_for_conversation(cid);

        let c1 = sandbox_stdio_session(cid, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("connect 1");
        let o1 = c1.call_tool("state", json!({})).expect("call 1");
        let c2 = sandbox_stdio_session(cid, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("reuse");
        let o2 = c2.call_tool("state", json!({})).expect("call 2");

        assert!(Arc::ptr_eq(&c1, &c2), "同会话应复用同一 client");
        assert!(o1.contains("state=1"), "{o1}");
        assert!(o2.contains("state=2"), "状态应保留: {o2}");
        assert_eq!(start_lines(&log), 1, "进程只应启动一次");
        forget_stdio_sessions_for_conversation(cid);
    }

    #[test]
    fn sandbox_stdio_session_isolates_conversations() {
        if crate::env::skip_test_without_posix_shell(
            "sandbox_stdio_session_isolates_conversations",
        ) {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        let log = root.join("starts.log");
        write_server_script(&dir, "stateful-mcp", &stateful_stdio_script(&log));
        let decl = stateful_decl();
        let session =
            crate::env::SessionEnv::open_roots("p0-7-user", root, root, root).expect("session");
        let env = session.environment();
        let cid_a = "conv-p0-7-iso-a";
        let cid_b = "conv-p0-7-iso-b";
        forget_stdio_sessions_for_conversation(cid_a);
        forget_stdio_sessions_for_conversation(cid_b);

        let a = sandbox_stdio_session(cid_a, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("a");
        let b = sandbox_stdio_session(cid_b, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("b");

        assert!(!Arc::ptr_eq(&a, &b), "不同会话必须是不同进程");
        let a1 = a.call_tool("state", json!({})).expect("a call 1");
        let b1 = b.call_tool("state", json!({})).expect("b call 1");
        let a2 = a.call_tool("state", json!({})).expect("a call 2");
        assert!(a1.contains("state=1"), "{a1}");
        assert!(b1.contains("state=1"), "新会话从 0 计数: {b1}");
        assert!(a2.contains("state=2"), "{a2}");
        assert_eq!(start_lines(&log), 2);
        forget_stdio_sessions_for_conversation(cid_a);
        forget_stdio_sessions_for_conversation(cid_b);
    }

    #[test]
    fn forget_stdio_sessions_for_conversation_releases_and_rebuilds() {
        if crate::env::skip_test_without_posix_shell(
            "forget_stdio_sessions_for_conversation_releases_and_rebuilds",
        ) {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        let log = root.join("starts.log");
        write_server_script(&dir, "stateful-mcp", &stateful_stdio_script(&log));
        let decl = stateful_decl();
        let session =
            crate::env::SessionEnv::open_roots("p0-7-user", root, root, root).expect("session");
        let env = session.environment();
        let cid_a = "conv-p0-7-forget-a";
        let cid_b = "conv-p0-7-forget-b";
        forget_stdio_sessions_for_conversation(cid_a);
        forget_stdio_sessions_for_conversation(cid_b);

        let a1 = sandbox_stdio_session(cid_a, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("a");
        let b1 = sandbox_stdio_session(cid_b, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("b");
        let _ = a1.call_tool("state", json!({})).expect("a call");
        let _ = b1.call_tool("state", json!({})).expect("b call");
        assert_eq!(start_lines(&log), 2);

        forget_stdio_sessions_for_conversation(cid_a);
        assert!(
            !sandbox_stdio_session_keys().iter().any(|k| k.starts_with(cid_a)),
            "会话 A 的缓存项应已释放"
        );
        // 会话 B 不受影响，仍复用原 client。
        let b2 = sandbox_stdio_session(cid_b, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("b reuse");
        assert!(Arc::ptr_eq(&b1, &b2));
        assert_eq!(start_lines(&log), 2);
        // 会话 A 再调用：重建新进程、状态从头开始。
        let a2 = sandbox_stdio_session(cid_a, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("a rebuild");
        assert!(!Arc::ptr_eq(&a1, &a2));
        let a_state = a2.call_tool("state", json!({})).expect("a call 2");
        assert!(a_state.contains("state=1"), "{a_state}");
        assert_eq!(start_lines(&log), 3);

        // 释放：缓存项移除；最后一个 Arc 丢掉后子进程被 Drop kill。
        forget_stdio_sessions_for_conversation(cid_a);
        forget_stdio_sessions_for_conversation(cid_b);
        let a_alive_after_drop = {
            let weak = Arc::downgrade(&a2);
            drop(a2);
            weak.strong_count()
        };
        assert_eq!(a_alive_after_drop, 0, "释放后不应再持有 client");
    }

    #[test]
    fn forget_stdio_sessions_match_key_fields_exactly() {
        if crate::env::skip_test_without_posix_shell("forget_stdio_sessions_match_key_fields_exactly")
        {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        let log = root.join("starts.log");
        write_server_script(&dir, "stateful-mcp", &stateful_stdio_script(&log));
        let decl = stateful_decl();
        let session =
            crate::env::SessionEnv::open_roots("p0-7-user", root, root, root).expect("session");
        let env = session.environment();

        let tag = "p0-7-exact";
        let base_cid = format!("{tag}-conv");
        let other_cid = format!("{tag}-conv2");
        let base_plugin = format!("{tag}-plugin:a");
        let other_plugin = format!("{tag}-plugin:ab");

        let mut clients = Vec::new();
        for (cid, plugin) in [
            (base_cid.as_str(), base_plugin.as_str()),
            (other_cid.as_str(), base_plugin.as_str()),
            (base_cid.as_str(), other_plugin.as_str()),
            (other_cid.as_str(), other_plugin.as_str()),
        ] {
            clients.push(
                sandbox_stdio_session(cid, plugin, "stateful", || {
                    connect_stateful(&env, &dir, &decl, "p0-7-user")
                })
                .expect("connect"),
            );
        }
        let tagged = |tag: &str| -> Vec<String> {
            sandbox_stdio_session_keys()
                .into_iter()
                .filter(|k| k.contains(tag))
                .collect()
        };
        assert_eq!(tagged(tag).len(), 4);

        // 按会话字段精确匹配：不误删 `...-conv2`。
        forget_stdio_sessions_for_conversation(&base_cid);
        let left = tagged(tag);
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(
            left.iter().all(|k| k.starts_with(&format!("{other_cid}\0"))),
            "{left:?}"
        );

        // 按 plugin 字段精确匹配：不误删 `...-plugin:ab`。
        forget_stdio_sessions_for_plugin(&base_plugin);
        let left = tagged(tag);
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(left[0].starts_with(&format!("{other_cid}\0{other_plugin}\0")));

        forget_stdio_sessions_for_plugin(&other_plugin);
        assert!(tagged(tag).is_empty());
        drop(clients);
    }

    #[test]
    fn sandbox_stdio_session_rebuilds_after_process_dies() {
        if crate::env::skip_test_without_posix_shell(
            "sandbox_stdio_session_rebuilds_after_process_dies",
        ) {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        let log = root.join("starts.log");
        write_server_script(&dir, "stateful-mcp", &stateful_stdio_script(&log));
        let decl = stateful_decl();
        let session =
            crate::env::SessionEnv::open_roots("p0-7-user", root, root, root).expect("session");
        let env = session.environment();
        let cid = "conv-p0-7-dead";
        forget_stdio_sessions_for_conversation(cid);

        let c1 = sandbox_stdio_session(cid, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("connect");
        c1.kill_child();
        for _ in 0..100 {
            if !c1.is_alive() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!c1.is_alive(), "kill 后进程应判死");

        let c2 = sandbox_stdio_session(cid, "plugin:p0-7", "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("rebuild");
        assert!(!Arc::ptr_eq(&c1, &c2), "死进程不应复用");
        let out = c2.call_tool("state", json!({})).expect("call");
        assert!(out.contains("state=1"), "{out}");
        assert_eq!(start_lines(&log), 2);
        forget_stdio_sessions_for_conversation(cid);
    }

    #[test]
    fn cleanup_hooks_release_sandbox_stdio_sessions() {
        if crate::env::skip_test_without_posix_shell("cleanup_hooks_release_sandbox_stdio_sessions")
        {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = write_mcp_plugin(root, "{}");
        let log = root.join("starts.log");
        write_server_script(&dir, "stateful-mcp", &stateful_stdio_script(&log));
        let decl = stateful_decl();
        let session =
            crate::env::SessionEnv::open_roots("p0-7-user", root, root, root).expect("session");
        let env = session.environment();

        // 会话删除钩子路径：clear_loaded_for_deleted_conversation 释放该会话缓存。
        let cid_hook = "conv-p0-7-hook";
        let plugin_a = "plugin:p0-7-hook-a";
        let _ = sandbox_stdio_session(cid_hook, plugin_a, "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("connect conv");
        assert!(sandbox_stdio_session_keys()
            .iter()
            .any(|k| k.starts_with(&format!("{cid_hook}\0{plugin_a}\0"))));
        crate::tools::clear_loaded_for_deleted_conversation(cid_hook);
        assert!(
            !sandbox_stdio_session_keys()
                .iter()
                .any(|k| k.starts_with(&format!("{cid_hook}\0"))),
            "会话清理钩子应释放 stdio 会话"
        );

        // 插件注销路径：unregister_mcp_by_plugin 释放该 plugin 的缓存。
        let cid_b = "conv-p0-7-hook-b";
        let plugin_b = "plugin:p0-7-hook-b";
        let _ = sandbox_stdio_session(cid_b, plugin_b, "stateful", || {
            connect_stateful(&env, &dir, &decl, "p0-7-user")
        })
        .expect("connect plugin");
        let reg = crate::tools::ToolRegistry::new();
        let _ = reg.unregister_mcp_by_plugin(plugin_b);
        assert!(
            !sandbox_stdio_session_keys()
                .iter()
                .any(|k| k.split('\0').nth(1) == Some(plugin_b)),
            "插件注销应释放 stdio 会话"
        );
        forget_stdio_sessions_for_conversation(cid_b);
    }

    #[test]
    fn sandbox_stdio_session_connect_failure_is_not_cached() {
        let cid = "conv-p0-7-fail";
        let plugin = "plugin:p0-7-fail";
        forget_stdio_sessions_for_conversation(cid);
        let err = match sandbox_stdio_session(cid, plugin, "stateful", || {
            Err(anyhow!("boom connect"))
        }) {
            Ok(_) => panic!("connect failure must propagate"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("boom connect"), "{err}");
        assert!(
            !sandbox_stdio_session_keys().iter().any(|k| k.starts_with(cid)),
            "连接失败不应插入缓存"
        );
    }

    // ---- P0-6：MCP 图片 / resource / structuredContent ----

    #[test]
    fn call_tool_collects_text_images_resources_and_structured_content() {
        let handler: MockHttpHandler = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            let id = v.get("id").and_then(|i| i.as_u64()).unwrap_or(1);
            match m {
                "initialize" => (200, vec![], init_result_body("media")),
                "tools/call" => (
                    200,
                    vec![],
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [
                                {"type": "text", "text": "hello"},
                                {"type": "image", "data": "QUJD", "mimeType": "image/png"},
                                {"type": "image", "data": "REVG", "mime_type": "image/jpeg"},
                                {
                                    "type": "resource",
                                    "resource": {
                                        "uri": "file://a.png",
                                        "mimeType": "image/webp",
                                        "blob": "R0hJ"
                                    }
                                },
                                {
                                    "type": "resource",
                                    "resource": {
                                        "uri": "file://b.txt",
                                        "mimeType": "text/plain",
                                        "text": "res-text"
                                    }
                                },
                                {
                                    "type": "resource",
                                    "resource": {
                                        "uri": "file://c.txt",
                                        "mimeType": "text/plain",
                                        "blob": "aGVsbG8="
                                    }
                                }
                            ],
                            "structuredContent": {"k": 1}
                        }
                    })
                    .to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, _seen) = spawn_http_mock(handler);
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let out = client
            .call_tool_with_timeout("media", json!({}), Duration::from_secs(5))
            .expect("call");
        let (text, images) = split_mcp_images(&out);
        assert!(text.contains("hello"), "{text}");
        assert!(text.contains("res-text"), "{text}");
        assert!(text.contains("hello"), "base64 文本资源应解码: {text}");
        assert!(text.contains("\"k\":1"), "structuredContent 应追加: {text}");
        assert_eq!(
            images,
            vec![
                ("image/png".to_string(), "QUJD".to_string()),
                ("image/jpeg".to_string(), "REVG".to_string()),
                ("image/webp".to_string(), "R0hJ".to_string()),
            ]
        );
        client.kill_child();
    }

    #[test]
    fn call_tool_error_branch_drops_images() {
        let handler: MockHttpHandler = Arc::new(|_method, _headers, body| {
            let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let m = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            let id = v.get("id").and_then(|i| i.as_u64()).unwrap_or(1);
            match m {
                "initialize" => (200, vec![], init_result_body("media-err")),
                "tools/call" => (
                    200,
                    vec![],
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "isError": true,
                            "content": [
                                {"type": "text", "text": "boom"},
                                {"type": "image", "data": "QUJD", "mimeType": "image/png"}
                            ]
                        }
                    })
                    .to_string(),
                ),
                _ => (202, vec![], String::new()),
            }
        });
        let (url, _seen) = spawn_http_mock(handler);
        let client = McpClient::connect_http("t", &http_decl(url)).expect("connect");
        let err = match client.call_tool_with_timeout("media", json!({}), Duration::from_secs(5)) {
            Ok(_) => panic!("isError should fail"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("boom"), "{err}");
        assert!(!err.contains(MCP_IMAGES_MARKER), "错误不应附图片标记: {err}");
        assert!(!err.contains("QUJD"), "{err}");
        client.kill_child();
    }

    #[test]
    fn encode_and_split_mcp_images_roundtrip() {
        let images = vec![
            ("image/png".to_string(), "QUJD".to_string()),
            ("image/jpeg".to_string(), "REVG".to_string()),
        ];
        let encoded = encode_mcp_images("正文", &images);
        assert!(encoded.starts_with("正文"));
        let (text, parsed) = split_mcp_images(&encoded);
        assert_eq!(text, "正文");
        assert_eq!(parsed, images);

        // 只有图片没有文本：文本为空，仍能解出图片。
        let encoded = encode_mcp_images("", &images[..1]);
        let (text, parsed) = split_mcp_images(&encoded);
        assert_eq!(text, "");
        assert_eq!(parsed, vec![images[0].clone()]);

        // 无标记原样返回。
        let (text, parsed) = split_mcp_images("plain");
        assert_eq!(text, "plain");
        assert!(parsed.is_empty());

        // 标记损坏：不丢原文。
        let bad = "plain\n[[POINTER_MCP_IMAGES]]not-json";
        let (text, parsed) = split_mcp_images(bad);
        assert_eq!(text, bad);
        assert!(parsed.is_empty());
    }

    #[test]
    fn truncate_mcp_output_truncates_text_but_keeps_images() {
        let images = vec![("image/png".to_string(), "QUJD".to_string())];
        let body = "x".repeat(100);
        let encoded = encode_mcp_images(&body, &images);
        // limit=5 → max_chars=20：文本截断，图片原样保留。
        let truncated = truncate_mcp_output(encoded, Some(5));
        let (text, parsed) = split_mcp_images(&truncated);
        assert!(text.contains("MCP 输出已截断"), "{text}");
        assert!(text.chars().count() < 100);
        assert_eq!(parsed, images);

        // 只有图片（无文本）：截断不丢图片。
        let only_images = encode_mcp_images("", &images);
        let truncated = truncate_mcp_output(only_images, Some(1));
        let (text, parsed) = split_mcp_images(&truncated);
        assert_eq!(text, "");
        assert_eq!(parsed, images);

        // token_limit=None 不截断。
        let encoded = encode_mcp_images(&body, &images);
        assert_eq!(truncate_mcp_output(encoded.clone(), None), encoded);
    }
}
