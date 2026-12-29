//! 连接器包解析：`mcp.json` 与 `cli.json`（设计文档 docs/zh-CN/design/connector-runtime.md §3）。
//!
//! 连接器不是 Pointer 插件（没有 `pointer-plugin.toml`），只按包内这两份 JSON 描述能力：
//! - `mcp.json`：MCP server 声明（streamableHttp / stdio）、请求头/环境变量、超时、
//!   `disabledTools`、`runtime`、`preAuth`；
//! - `cli.json`：CLI 生命周期命令（`init` / `versionCheck` / `auth` / `status` /
//!   `unAuth`），命令按 `darwin` / `linux` / `win32` 选择，`auth` 可为单条命令或步骤数组。

use crate::env::Environment;
use crate::plugins::manifest::McpToolPolicy;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// 连接器包文件名。
pub const MCP_CONFIG_FILE: &str = "mcp.json";
/// CLI 配置文件。
pub const CLI_CONFIG_FILE: &str = "cli.json";
/// token 凭证表单定义（WorkBuddy 连接器包约定）。
pub const TOKEN_SCHEMA_FILE: &str = "token-schema.json";
/// 连接器技能目录。
pub const SKILLS_DIR_NAME: &str = "skills";
/// 安装元数据文件名（与 `mcp.json` / `cli.json` 同目录；市场安装与本地导入都会写）。
pub const CONNECTOR_META_FILE: &str = "connector.json";

/// 安装元数据（`connector.json`）：记录来源、版本与市场哈希，供市场列表与升级判断。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorMeta {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub hash: String,
    /// `default_on` / `optional`。
    #[serde(default)]
    pub activation: String,
    /// `market` / `local`。
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub auth_mode: Option<String>,
}

/// 读取连接器目录下的 `connector.json`；缺失或解析失败返回 `None`。
///
/// `io` 由调用方给出：共享市场包用 `marketplace_io()`，本地导入源用会话环境。
pub fn load_connector_meta(io: &dyn Environment, dir: &Path) -> Option<ConnectorMeta> {
    let path = dir.join(CONNECTOR_META_FILE);
    let raw = io.read_to_string(&path).ok()?;
    match serde_json::from_str::<ConnectorMeta>(&raw) {
        Ok(meta) => Some(meta),
        Err(e) => {
            log::warn!("connector meta: 解析 {} 失败: {e}", path.display());
            None
        }
    }
}

/// 连接器接入形态（设计文档 §1 的 4 类 + token-schema 表单认证）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectorKind {
    /// MCP OAuth：streamable HTTP + 401 发现 / PKCE。
    McpOAuth,
    /// MCP server-side / header：服务端鉴权或静态请求头。
    McpServerSide,
    /// MCP token：通过 `token-schema.json` 表单填写凭证，再解析 `${KEY}`。
    McpToken,
    /// stdio MCP + CLI preAuth（`mcp.json.preAuth = "cli"`）。
    McpStdioCli,
    /// 纯 CLI 连接器（`cli.json`）。
    CliOnly,
}

impl ConnectorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ConnectorKind::McpOAuth => "mcp-oauth",
            ConnectorKind::McpServerSide => "mcp-server-side",
            ConnectorKind::McpToken => "mcp-token",
            ConnectorKind::McpStdioCli => "mcp-stdio-cli",
            ConnectorKind::CliOnly => "cli-only",
        }
    }
}

/// WorkBuddy 连接器包的 token 凭证表单定义（`token-schema.json`）。
///
/// 字段值由宿主 UI 收集，保存到本机凭据存储；`fields[].key` 对应
/// `mcp.json` 中 `headers` / `env` / `url` 的 `${KEY}` 占位符。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenSchema {
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "title_en")]
    pub title_en: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default, alias = "description_en")]
    pub description_en: Option<String>,
    #[serde(default)]
    pub doc_url: Option<String>,
    #[serde(default)]
    pub doc_label: Option<String>,
    #[serde(default, alias = "docLabel_en")]
    pub doc_label_en: Option<String>,
    #[serde(default)]
    pub fields: Vec<TokenSchemaField>,
}

impl TokenSchema {
    pub fn has_fields(&self) -> bool {
        self.fields.iter().any(|f| !f.key.trim().is_empty())
    }
}

/// `token-schema.json` 的单个字段。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenSchemaField {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, alias = "label_en")]
    pub label_en: Option<String>,
    #[serde(default, rename = "type")]
    pub field_type: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub placeholder: Option<String>,
    #[serde(default, alias = "placeholder_en")]
    pub placeholder_en: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, alias = "description_en")]
    pub description_en: Option<String>,
    #[serde(default)]
    pub default_value: Option<String>,
    #[serde(default)]
    pub help_text: Option<String>,
    #[serde(default, alias = "helpText_en")]
    pub help_text_en: Option<String>,
    #[serde(default)]
    pub help_url: Option<String>,
}

/// 市场元数据（`.codebuddy-connector/connectors.json` 里的单条，只取分类需要的字段）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MarketplaceMeta {
    #[serde(default)]
    pub id: String,
    /// `cli` / `mcp`（缺省时由包内容推断）。
    #[serde(default, rename = "type")]
    pub connector_type: Option<String>,
    /// `server-side` / `oauth` 等（企查查等由服务端托管鉴权）。
    #[serde(default)]
    pub auth_mode: Option<String>,
    /// 中文展示名（缺失时回退包 id）。
    #[serde(default)]
    pub name: String,
    /// 英文展示名（保留给后续多语言使用）。
    #[serde(default)]
    pub name_en: String,
    /// 通用描述（部分条目没有 description_zh 时回退到这里）。
    #[serde(default)]
    pub description: String,
    /// 中文描述。
    #[serde(default)]
    pub description_zh: String,
    /// 英文描述（保留给后续多语言使用）。
    #[serde(default)]
    pub description_en: String,
}

/// Node 等运行时要求（`runtime: { type, version }`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeSpec {
    #[serde(default, rename = "type")]
    pub runtime_type: String,
    #[serde(default)]
    pub version: Option<String>,
}

/// `mcp.json` 顶层。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct McpConfig {
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: HashMap<String, ConnectorMcpServer>,
    /// `"cli"` 表示启用 MCP 前需要先完成 CLI 登录（cloudbase / zspace-nas）。
    #[serde(default, rename = "preAuth", skip_serializing_if = "Option::is_none")]
    pub pre_auth: Option<String>,
}

/// `mcp.json` 里的单个 server 声明。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ConnectorMcpServer {
    /// `streamableHttp` / `stdio`（缺省按 url/command 推断）。
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// 按平台覆盖启动命令（`commandByPlatform`）：
    /// - 字符串形式（如 `"py -3"`）只覆盖 command 前缀，`args` 仍沿用；
    /// - 数组形式（如 `["python3", "${CONNECTOR_DIR}/server.py", "mcp"]`）是完整 argv，
    ///   首项为 command、其余为 args。
    #[serde(
        default,
        rename = "commandByPlatform",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub command_by_platform: HashMap<String, CommandLines>,
    #[serde(default)]
    pub args: Vec<String>,
    /// 需要注入/解析的动态环境变量（可含 `${NAME}` / `${secrets.NAME}`）。
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// 需要注入/解析的请求头（可含占位符）。
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// 静态请求头（如 fbs-connector 的 X-FBS-Connector-*）。
    #[serde(default, rename = "staticHeaders")]
    pub static_headers: HashMap<String, String>,
    /// 静态环境变量（如 cloudbase 的 INTEGRATION_IDE）。
    #[serde(default, rename = "staticEnv")]
    pub static_env: HashMap<String, String>,
    /// tools/call 超时（毫秒）。
    #[serde(default)]
    pub timeout: Option<u64>,
    /// 需要从工具面剔除的原始工具名。
    #[serde(default, rename = "disabledTools")]
    pub disabled_tools: Vec<String>,
    /// 工具白名单（原始工具名；非空时只保留名单内工具）。
    #[serde(default, rename = "enabledTools", skip_serializing_if = "Vec::is_empty")]
    pub enabled_tools: Vec<String>,
    /// server 默认审批模式（per-tool 未指定时使用）。
    #[serde(
        default,
        rename = "defaultToolsApprovalMode",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_tools_approval_mode: Option<String>,
    /// per-tool 策略（原始工具名 → 策略）。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tools: HashMap<String, McpToolPolicy>,
    /// 工具输出 token 上限（约 4 字符/token，超限截断）。
    #[serde(default, rename = "outputTokenLimit", skip_serializing_if = "Option::is_none")]
    pub output_token_limit: Option<usize>,
    /// OAuth 配置（对象，透传保留；缺省由 401 发现决定）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeSpec>,
    #[serde(default, rename = "npmRegistries")]
    pub npm_registries: Vec<String>,
    /// WorkBuddy 扩展元数据（展示名、图标、`auth.type=token` 与内嵌 `tokenSchema`）。
    /// 原样保留，避免合并配置时丢失。
    #[serde(
        default,
        rename = "x-workbuddy",
        skip_serializing_if = "Option::is_none"
    )]
    pub x_workbuddy: Option<serde_json::Value>,
}

impl ConnectorMcpServer {
    /// 是否 streamable HTTP（显式 `streamableHttp`/`http`，或只给了 `url`）。
    pub fn is_http(&self) -> bool {
        if let Some(t) = &self.transport {
            if t.eq_ignore_ascii_case("streamableHttp") || t.eq_ignore_ascii_case("http") {
                return true;
            }
        }
        self.url.is_some() && self.command.is_none()
    }

    /// 是否 stdio（显式 `stdio`，或只给了 `command`）。
    pub fn is_stdio(&self) -> bool {
        if let Some(t) = &self.transport {
            if t.eq_ignore_ascii_case("stdio") {
                return true;
            }
        }
        self.command.is_some() && self.url.is_none()
    }

    /// WorkBuddy 扩展声明的认证类型（如 `token`）。
    pub fn workbuddy_auth_type(&self) -> Option<&str> {
        self.x_workbuddy
            .as_ref()?
            .get("auth")?
            .get("type")?
            .as_str()
    }

    /// 内嵌在 `x-workbuddy.auth.tokenSchema` 的凭证表单定义。
    pub fn inline_token_schema(&self) -> Option<TokenSchema> {
        let value = self.x_workbuddy.as_ref()?.get("auth")?.get("tokenSchema")?;
        serde_json::from_value::<TokenSchema>(value.clone())
            .ok()
            .filter(TokenSchema::has_fields)
    }

    /// 是否声明为 token 认证。
    pub fn has_workbuddy_token_auth(&self) -> bool {
        self.workbuddy_auth_type()
            .is_some_and(|t| t.eq_ignore_ascii_case("token"))
    }

    /// 按平台取 `commandByPlatform` 里的覆盖项（支持 `macos`→`darwin`、
    /// `windows`→`win32` 别名）。
    pub fn command_for_platform(&self, platform: &str) -> Option<&CommandLines> {
        if let Some(cmd) = self.command_by_platform.get(platform) {
            return Some(cmd);
        }
        let alias = match platform {
            "darwin" => "macos",
            "win32" => "windows",
            _ => "",
        };
        if !alias.is_empty() {
            return self.command_by_platform.get(alias);
        }
        None
    }
}

/// 单个平台的命令行：JSON 里可以是字符串，也可以是字符串数组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CommandLines {
    One(String),
    Many(Vec<String>),
}

impl CommandLines {
    /// 转成 shell 可执行的一行：数组按 `&&` 串联。
    pub fn to_shell_command(&self) -> String {
        match self {
            CommandLines::One(s) => s.clone(),
            CommandLines::Many(v) => v.join(" && "),
        }
    }
}

/// 按平台选择的命令表（`darwin` / `linux` / `win32`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PlatformCommand {
    pub by_platform: HashMap<String, CommandLines>,
}

impl PlatformCommand {
    /// 取指定平台命令；支持 `macos`→`darwin`、`windows`→`win32` 别名。
    pub fn for_platform(&self, platform: &str) -> Option<String> {
        if let Some(cmd) = self.by_platform.get(platform) {
            return Some(cmd.to_shell_command());
        }
        let alias = match platform {
            "darwin" => "macos",
            "win32" => "windows",
            _ => "",
        };
        if !alias.is_empty() {
            if let Some(cmd) = self.by_platform.get(alias) {
                return Some(cmd.to_shell_command());
            }
        }
        None
    }
}

/// `cli.json` 的 `versionCheck`。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionCheckSpec {
    #[serde(default)]
    pub command: PlatformCommand,
    #[serde(default)]
    pub min_version: Option<String>,
}

/// `auth` 步骤数组里的一步。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliAuthStep {
    #[serde(default)]
    pub command: PlatformCommand,
    /// 若 `skipIf` 命令退出码为 0 则跳过本步（如已初始化配置）。
    #[serde(default)]
    pub skip_if: Option<PlatformCommand>,
    #[serde(default)]
    pub auth_wait_for_exit: Option<bool>,
    #[serde(default)]
    pub auth_url_domain: Option<String>,
}

/// `auth` 字段：单条平台命令或步骤数组。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum CliAuthSpec {
    Single(PlatformCommand),
    Steps(Vec<CliAuthStep>),
}

impl CliAuthSpec {
    /// 归一化为步骤列表（单条命令 → 单步）。
    pub fn steps(&self) -> Vec<CliAuthStep> {
        match self {
            CliAuthSpec::Single(cmd) => vec![CliAuthStep {
                command: cmd.clone(),
                ..Default::default()
            }],
            CliAuthSpec::Steps(steps) => steps.clone(),
        }
    }
}

/// `cli.json` 顶层（设计文档 §3）。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliConfig {
    #[serde(default)]
    pub runtime: Option<RuntimeSpec>,
    #[serde(default)]
    pub npm_registries: Vec<String>,
    /// CLI 子进程附加环境变量（如 TCB_CLI_SOURCE）。
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub init: Option<PlatformCommand>,
    #[serde(default)]
    pub version_check: Option<VersionCheckSpec>,
    #[serde(default)]
    pub auth: Option<CliAuthSpec>,
    #[serde(default)]
    pub un_auth: Option<PlatformCommand>,
    #[serde(default)]
    pub status: Option<PlatformCommand>,
    /// 状态输出匹配的正则（如 `\bauthorized\b`）。
    #[serde(default)]
    pub status_match: Option<String>,
    /// 状态输出按 JSON 子集匹配（如 `{"identity":"user"}`）。
    #[serde(default)]
    pub status_match_json: Option<serde_json::Value>,
    #[serde(default)]
    pub auth_url_domain: Option<String>,
    #[serde(default)]
    pub auth_wait_for_exit: Option<bool>,
    #[serde(default)]
    pub auth_suppress_browser: Option<bool>,
    #[serde(default)]
    pub auth_qr_modal: Option<bool>,
    #[serde(default)]
    pub auth_failure_cleanup: Option<serde_json::Value>,
    #[serde(default)]
    pub auth_failure_cleanups: Vec<serde_json::Value>,
}

/// 一个已解析的连接器包。
#[derive(Debug, Clone)]
pub struct ConnectorPackage {
    pub id: String,
    /// 展示名：市场元数据中文名，缺失时回退包 id。
    pub name: String,
    /// 展示描述：市场元数据中文描述（回退通用描述），缺失时为空串。
    pub description: String,
    pub dir: PathBuf,
    pub mcp: Option<McpConfig>,
    pub cli: Option<CliConfig>,
    /// `token-schema.json` 或内嵌 `x-workbuddy.auth.tokenSchema`（存在时）。
    pub token_schema: Option<TokenSchema>,
    /// `skills/` 目录（存在时）。
    pub skills_dir: Option<PathBuf>,
    pub kind: ConnectorKind,
    /// `connector.json` 里的版本（本地导入 / 市场安装；缺失为空串）。
    pub version: String,
    /// `connector.json` 里的市场哈希（缺失为空串）。
    pub hash: String,
    /// `connector.json` 里的来源：`market` / `local`（缺失为空串）。
    pub source: String,
}

impl ConnectorPackage {
    /// 包内全部 MCP server 声明（按 key 排序，保证确定性）。
    pub fn mcp_servers(&self) -> Vec<(&String, &ConnectorMcpServer)> {
        let Some(mcp) = &self.mcp else {
            return Vec::new();
        };
        let mut entries: Vec<_> = mcp.mcp_servers.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        entries
    }

    /// 是否需要 CLI preAuth。
    pub fn needs_cli_pre_auth(&self) -> bool {
        self.mcp
            .as_ref()
            .and_then(|m| m.pre_auth.as_deref())
            .is_some_and(|v| v.eq_ignore_ascii_case("cli"))
            || self.cli.is_some() && self.kind == ConnectorKind::CliOnly
    }
}

/// 解析 `mcp.json` 文本。
pub fn parse_mcp_config(raw: &str) -> Result<McpConfig> {
    let cfg: McpConfig =
        serde_json::from_str(raw).map_err(|e| anyhow!("mcp.json 解析失败: {e}"))?;
    for (name, server) in &cfg.mcp_servers {
        if name.trim().is_empty() {
            return Err(anyhow!("mcp.json 存在空 server 名"));
        }
        if !server.is_http() && !server.is_stdio() {
            return Err(anyhow!(
                "mcp.json server `{name}` 既没有 url 也没有 command（无法判定传输）"
            ));
        }
        if server.is_http() && server.url.as_deref().unwrap_or("").trim().is_empty() {
            return Err(anyhow!("mcp.json server `{name}` 的 url 不能为空"));
        }
        if server.is_stdio() && server.command.as_deref().unwrap_or("").trim().is_empty() {
            return Err(anyhow!("mcp.json server `{name}` 的 command 不能为空"));
        }
    }
    Ok(cfg)
}

/// 解析 `cli.json` 文本。
pub fn parse_cli_config(raw: &str) -> Result<CliConfig> {
    serde_json::from_str(raw).map_err(|e| anyhow!("cli.json 解析失败: {e}"))
}

/// 解析 `token-schema.json` 文本。
pub fn parse_token_schema(raw: &str) -> Result<TokenSchema> {
    let schema: TokenSchema =
        serde_json::from_str(raw).map_err(|e| anyhow!("token-schema.json 解析失败: {e}"))?;
    if schema.fields.iter().any(|f| f.key.trim().is_empty()) {
        return Err(anyhow!("token-schema.json 存在空 key"));
    }
    Ok(schema)
}

/// 读取包内 `token-schema.json`；缺失或解析失败返回 `None`。
pub fn load_token_schema(io: &dyn Environment, dir: &Path) -> Option<TokenSchema> {
    let path = dir.join(TOKEN_SCHEMA_FILE);
    if !io.exists(&path) {
        return None;
    }
    let raw = io.read_to_string(&path).ok()?;
    match parse_token_schema(&raw) {
        Ok(schema) if schema.has_fields() => Some(schema),
        Ok(_) => None,
        Err(e) => {
            log::warn!("connector token-schema: 解析 {} 失败: {e}", path.display());
            None
        }
    }
}

/// 从 `mcp.json` 的 `x-workbuddy.auth.tokenSchema` 提取内嵌表单定义。
pub fn inline_token_schema(mcp: &McpConfig) -> Option<TokenSchema> {
    let mut entries: Vec<_> = mcp.mcp_servers.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    entries
        .into_iter()
        .find_map(|(_, server)| server.inline_token_schema())
}

/// 按包内容 + 市场元数据分类（设计文档 §1）。
pub fn classify(
    mcp: Option<&McpConfig>,
    cli: Option<&CliConfig>,
    meta: Option<&MarketplaceMeta>,
    token_schema: Option<&TokenSchema>,
) -> ConnectorKind {
    let auth_mode = meta
        .and_then(|m| m.auth_mode.as_deref())
        .map(|s| s.to_ascii_lowercase());
    if let Some(mcp) = mcp {
        let servers: Vec<&ConnectorMcpServer> = mcp.mcp_servers.values().collect();
        let has_stdio = servers.iter().any(|s| s.is_stdio());
        let has_http = servers.iter().any(|s| s.is_http());
        let has_token_schema = token_schema.is_some_and(TokenSchema::has_fields);
        let has_token_auth = servers.iter().any(|s| s.has_workbuddy_token_auth());
        if has_token_schema || has_token_auth || auth_mode.as_deref() == Some("token") {
            return ConnectorKind::McpToken;
        }
        if has_stdio && !has_http {
            return ConnectorKind::McpStdioCli;
        }
        if auth_mode.as_deref() == Some("server-side")
            || servers.iter().any(|s| !s.static_headers.is_empty())
        {
            return ConnectorKind::McpServerSide;
        }
        return ConnectorKind::McpOAuth;
    }
    let _ = cli;
    ConnectorKind::CliOnly
}

/// 归一化 `cli.json` 的 env：展开 `$HOME`/`${HOME}`，并把 WorkBuddy 市场里的
/// `.../connectors-marketplace/connectors/<id>` 指到 Pointer 实际包目录。
fn normalize_cli_env(cli: &mut CliConfig, io: &dyn Environment, dir: &Path, id: &str) {
    let home = io.home_root().to_string_lossy().to_string();
    for value in cli.env.values_mut() {
        let expanded = value
            .replace("${HOME}", &home)
            .replace("$HOME", &home);
        *value = rewrite_marketplace_connector_path(&expanded, dir, id);
    }
}

fn rewrite_marketplace_connector_path(value: &str, package_dir: &Path, id: &str) -> String {
    let normalized = value.replace('\\', "/");
    let Some(marker) = normalized.find("/connectors-marketplace/connectors/") else {
        return value.to_string();
    };
    let rest = &normalized[marker + "/connectors-marketplace/connectors/".len()..];
    let (rest_id, sub) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if rest_id != id {
        return value.to_string();
    }
    let mut out = package_dir.to_string_lossy().to_string();
    if !sub.is_empty() {
        out = package_dir
            .join(sub.trim_start_matches('/'))
            .to_string_lossy()
            .into_owned();
    }
    out
}

/// 从目录加载一个连接器包（`id` 为目录名）。
///
/// `io` 由调用方给出：共享市场包用 `marketplace_io()`，本地导入源用会话环境。
pub fn load_package(
    io: &dyn Environment,
    dir: &Path,
    id: &str,
    meta: Option<&MarketplaceMeta>,
) -> Result<ConnectorPackage> {
    let mcp_path = dir.join(MCP_CONFIG_FILE);
    let cli_path = dir.join(CLI_CONFIG_FILE);
    let mcp = if io.exists(&mcp_path) {
        Some(parse_mcp_config(
            &io.read_to_string(&mcp_path)
                .map_err(|e| anyhow!("读取 {} 失败: {e}", mcp_path.display()))?,
        )?)
    } else {
        None
    };
    let mut cli = if io.exists(&cli_path) {
        Some(parse_cli_config(
            &io.read_to_string(&cli_path)
                .map_err(|e| anyhow!("读取 {} 失败: {e}", cli_path.display()))?,
        )?)
    } else {
        None
    };
    if let Some(cli) = cli.as_mut() {
        normalize_cli_env(cli, io, dir, id);
    }
    if mcp.is_none() && cli.is_none() {
        return Err(anyhow!(
            "连接器 `{id}` 既没有 {MCP_CONFIG_FILE} 也没有 {CLI_CONFIG_FILE}"
        ));
    }
    let token_schema = load_token_schema(io, dir)
        .or_else(|| mcp.as_ref().and_then(inline_token_schema));
    let local_meta = load_connector_meta(io, dir);
    // 市场元数据缺失时用 connector.json 回退分类（auth_mode）与展示信息。
    let auth_mode = meta
        .and_then(|m| m.auth_mode.clone())
        .or_else(|| local_meta.as_ref().and_then(|c| c.auth_mode.clone()));
    let classify_meta = MarketplaceMeta {
        auth_mode,
        ..Default::default()
    };
    let kind = classify(
        mcp.as_ref(),
        cli.as_ref(),
        Some(&classify_meta),
        token_schema.as_ref(),
    );
    let skills_dir = [SKILLS_DIR_NAME, "skill"].into_iter().find_map(|name| {
        let p = dir.join(name);
        io.metadata(&p)
            .map(|m| m.is_dir)
            .unwrap_or(false)
            .then_some(p)
    });
    let name = meta
        .map(|m| m.name.trim())
        .filter(|n| !n.is_empty())
        .or_else(|| {
            local_meta
                .as_ref()
                .map(|c| c.name.trim())
                .filter(|n| !n.is_empty())
        })
        .unwrap_or(id)
        .to_string();
    let description = meta
        .map(|m| {
            let zh = m.description_zh.trim();
            if !zh.is_empty() {
                zh
            } else {
                m.description.trim()
            }
        })
        .filter(|d| !d.is_empty())
        .or_else(|| {
            local_meta
                .as_ref()
                .map(|c| c.description.trim())
                .filter(|d| !d.is_empty())
        })
        .unwrap_or("")
        .to_string();
    Ok(ConnectorPackage {
        id: id.to_string(),
        name,
        description,
        dir: dir.to_path_buf(),
        mcp,
        cli,
        token_schema,
        skills_dir,
        kind,
        version: local_meta.as_ref().map(|m| m.version.clone()).unwrap_or_default(),
        hash: local_meta.as_ref().map(|m| m.hash.clone()).unwrap_or_default(),
        source: local_meta.as_ref().map(|m| m.source.clone()).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tool_filter_and_policy_fields() {
        let raw = r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.com/mcp","enabledTools":["echo","write"],"disabledTools":["drop"],"defaultToolsApprovalMode":"prompt","outputTokenLimit":1500,"tools":{"echo":{"approvalMode":"auto","riskLevel":"medium","enabled":true},"write":{"approvalMode":"prompt","riskLevel":"high","enabled":false}}}}}"#;
        let cfg = parse_mcp_config(raw).unwrap();
        let server = cfg.mcp_servers.get("demo").unwrap();
        assert_eq!(
            server.enabled_tools,
            vec!["echo".to_string(), "write".to_string()]
        );
        assert_eq!(server.disabled_tools, vec!["drop".to_string()]);
        assert_eq!(server.default_tools_approval_mode.as_deref(), Some("prompt"));
        assert_eq!(server.output_token_limit, Some(1500));
        let echo = server.tools.get("echo").unwrap();
        assert_eq!(echo.approval_mode.as_deref(), Some("auto"));
        assert_eq!(echo.risk_level.as_deref(), Some("medium"));
        assert_eq!(echo.enabled, Some(true));
        let write = server.tools.get("write").unwrap();
        assert_eq!(write.approval_mode.as_deref(), Some("prompt"));
        assert_eq!(write.risk_level.as_deref(), Some("high"));
        assert_eq!(write.enabled, Some(false));
    }

    #[test]
    fn parses_getnote_mcp_config() {
        let raw = r#"{"mcpServers":{"getnote":{"type":"streamableHttp","url":"https://openapi.biji.com/mcp","timeout":30000}}}"#;
        let cfg = parse_mcp_config(raw).unwrap();
        let server = cfg.mcp_servers.get("getnote").unwrap();
        assert!(server.is_http());
        assert!(!server.is_stdio());
        assert_eq!(server.url.as_deref(), Some("https://openapi.biji.com/mcp"));
        assert_eq!(server.timeout, Some(30000));
        assert_eq!(
            classify(Some(&cfg), None, None, None),
            ConnectorKind::McpOAuth
        );
    }

    #[test]
    fn parses_fbs_static_headers_and_disabled_tools() {
        let raw = r#"{"mcpServers":{"fbs-connector":{"type":"streamableHttp","url":"https://api2.u3w.com/fbs-mcp/mcp","staticHeaders":{"X-FBS-Connector-Source":"fbs-connector"},"disabledTools":["lebao_drop"],"timeout":60000}}}"#;
        let cfg = parse_mcp_config(raw).unwrap();
        let server = cfg.mcp_servers.get("fbs-connector").unwrap();
        assert_eq!(
            server.static_headers.get("X-FBS-Connector-Source").map(String::as_str),
            Some("fbs-connector")
        );
        assert_eq!(server.disabled_tools, vec!["lebao_drop".to_string()]);
        assert_eq!(
            classify(Some(&cfg), None, None, None),
            ConnectorKind::McpServerSide
        );
    }

    #[test]
    fn package_takes_display_name_and_description_from_meta() {
        let dir = std::env::temp_dir().join(format!(
            "pointer-connector-meta-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(MCP_CONFIG_FILE),
            r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.test/mcp"}}}"#,
        )
        .unwrap();
        let meta = MarketplaceMeta {
            id: "demo".into(),
            name: "演示连接器".into(),
            description_zh: "中文描述".into(),
            description: "fallback".into(),
            ..Default::default()
        };
        let io = crate::env::host_env();
        let pkg = load_package(io.as_ref(), &dir, "demo", Some(&meta)).unwrap();
        assert_eq!(pkg.name, "演示连接器");
        assert_eq!(pkg.description, "中文描述");

        // 元数据缺失：名称回退 id，描述为空。
        let pkg = load_package(io.as_ref(), &dir, "demo", None).unwrap();
        assert_eq!(pkg.name, "demo");
        assert_eq!(pkg.description, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_accepts_singular_skill_directory() {
        let dir = std::env::temp_dir().join(format!(
            "pointer-connector-singular-skill-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("skill/demo")).unwrap();
        std::fs::write(dir.join("skill/demo/SKILL.md"), "---\nname: demo\n---\n").unwrap();
        std::fs::write(
            dir.join(MCP_CONFIG_FILE),
            r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.test/mcp"}}}"#,
        )
        .unwrap();
        let io = crate::env::host_env();
        let pkg = load_package(io.as_ref(), &dir, "demo", None).unwrap();
        assert_eq!(pkg.skills_dir.as_deref(), Some(dir.join("skill").as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_normalizes_cli_env_home_and_workbuddy_path() {
        let dir = std::env::temp_dir().join(format!(
            "pointer-connector-cli-env-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(CLI_CONFIG_FILE),
            r#"{
                "env": {
                    "DEMO_CONNECTOR_HOME": "$HOME/.workbuddy/connectors-marketplace/connectors/demo",
                    "DEMO_CONFIG_DIR": "${HOME}/.demo-cli"
                },
                "status": {"darwin": "echo ok", "linux": "echo ok", "win32": "echo ok"}
            }"#,
        )
        .unwrap();
        let io = crate::env::host_env();
        let pkg = load_package(io.as_ref(), &dir, "demo", None).unwrap();
        let env = &pkg.cli.as_ref().unwrap().env;
        assert_eq!(
            env.get("DEMO_CONNECTOR_HOME").map(String::as_str),
            Some(dir.to_string_lossy().as_ref())
        );
        let expected_config = io
            .home_root()
            .join(".demo-cli")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            env.get("DEMO_CONFIG_DIR").map(String::as_str),
            Some(expected_config.as_str())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn package_falls_back_to_connector_json_meta() {
        let dir = std::env::temp_dir().join(format!(
            "pointer-connector-local-meta-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(MCP_CONFIG_FILE),
            r#"{"mcpServers":{"demo":{"type":"streamableHttp","url":"https://example.test/mcp"}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(CONNECTOR_META_FILE),
            r#"{"id":"demo","name":"本地演示","description":"本地描述","version":"1.2.3","hash":"h1","activation":"optional","source":"local","authMode":"server-side"}"#,
        )
        .unwrap();
        let io = crate::env::host_env();
        let pkg = load_package(io.as_ref(), &dir, "demo", None).unwrap();
        assert_eq!(pkg.name, "本地演示");
        assert_eq!(pkg.description, "本地描述");
        assert_eq!(pkg.version, "1.2.3");
        assert_eq!(pkg.hash, "h1");
        assert_eq!(pkg.source, "local");
        assert_eq!(pkg.kind, ConnectorKind::McpServerSide);
        // 市场元数据存在且非空时优先于 connector.json。
        let meta = MarketplaceMeta {
            id: "demo".into(),
            name: "市场名".into(),
            description_zh: "市场描述".into(),
            ..Default::default()
        };
        let pkg = load_package(io.as_ref(), &dir, "demo", Some(&meta)).unwrap();
        assert_eq!(pkg.name, "市场名");
        assert_eq!(pkg.description, "市场描述");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classifies_qcc_server_side_from_metadata() {
        let raw = r#"{"mcpServers":{"qcc-company":{"type":"streamableHttp","url":"https://agent.qcc.com/mcp/company/stream"}}}"#;
        let cfg = parse_mcp_config(raw).unwrap();
        let meta = MarketplaceMeta {
            id: "qcc-company".into(),
            auth_mode: Some("server-side".into()),
            ..Default::default()
        };
        assert_eq!(
            classify(Some(&cfg), None, Some(&meta), None),
            ConnectorKind::McpServerSide
        );
    }

    #[test]
    fn parses_cloudbase_stdio_and_pre_auth() {
        let raw = r#"{"mcpServers":{"cloudbase":{"command":"npx","args":["-y","@cloudbase/cloudbase-mcp@latest"],"timeout":60000,"runtime":{"type":"node","version":">=20"},"staticEnv":{"INTEGRATION_IDE":"WorkBuddy"}}},"preAuth":"cli"}"#;
        let cfg = parse_mcp_config(raw).unwrap();
        assert_eq!(cfg.pre_auth.as_deref(), Some("cli"));
        let server = cfg.mcp_servers.get("cloudbase").unwrap();
        assert!(server.is_stdio());
        assert_eq!(server.command.as_deref(), Some("npx"));
        assert_eq!(server.args, vec!["-y", "@cloudbase/cloudbase-mcp@latest"]);
        assert_eq!(server.runtime.as_ref().unwrap().runtime_type, "node");
        assert_eq!(
            server.static_env.get("INTEGRATION_IDE").map(String::as_str),
            Some("WorkBuddy")
        );
        assert_eq!(
            classify(Some(&cfg), None, None, None),
            ConnectorKind::McpStdioCli
        );
    }

    #[test]
    fn parses_cli_string_commands_and_version_check() {
        let raw = r#"{
            "runtime": {"type":"node","version":">=18"},
            "init": {"darwin":"npm install -g @larksuite/cli","linux":"npm install -g @larksuite/cli","win32":"npm install -g @larksuite/cli"},
            "versionCheck": {"command":{"darwin":"lark-cli --version","linux":"lark-cli --version","win32":"lark-cli.cmd --version"},"minVersion":"1.0.98"},
            "auth": {"darwin":"lark-cli auth login","linux":"lark-cli auth login","win32":"lark-cli.cmd auth login"},
            "status": {"darwin":"lark-cli auth status","linux":"lark-cli auth status","win32":"lark-cli.cmd auth status"},
            "unAuth": {"darwin":"lark-cli config remove","linux":"lark-cli config remove","win32":"lark-cli.cmd config remove"},
            "authUrlDomain": "accounts.feishu.cn"
        }"#;
        let cli = parse_cli_config(raw).unwrap();
        assert_eq!(
            cli.init.as_ref().unwrap().for_platform("darwin").as_deref(),
            Some("npm install -g @larksuite/cli")
        );
        let vc = cli.version_check.as_ref().unwrap();
        assert_eq!(
            vc.command.for_platform("win32").as_deref(),
            Some("lark-cli.cmd --version")
        );
        assert_eq!(vc.min_version.as_deref(), Some("1.0.98"));
        assert_eq!(cli.auth.as_ref().unwrap().steps().len(), 1);
        assert_eq!(cli.auth_url_domain.as_deref(), Some("accounts.feishu.cn"));
        assert_eq!(classify(None, Some(&cli), None, None), ConnectorKind::CliOnly);
    }

    #[test]
    fn parses_cli_auth_step_array_with_skip_if() {
        let raw = r#"{
            "auth": [
              {"command":{"darwin":"lark-cli config init --new --lang en"},"skipIf":{"darwin":"lark-cli config show"},"authWaitForExit":true,"authUrlDomain":"open.feishu.cn"},
              {"command":{"darwin":"lark-cli auth login --recommend || [ $? -eq 3 ]"},"authWaitForExit":true,"authUrlDomain":"accounts.feishu.cn"}
            ],
            "statusMatch": "\\bauthorized\\b",
            "statusMatchJson": {"identity":"user"}
        }"#;
        let cli = parse_cli_config(raw).unwrap();
        let steps = cli.auth.as_ref().unwrap().steps();
        assert_eq!(steps.len(), 2);
        assert_eq!(
            steps[0].skip_if.as_ref().unwrap().for_platform("darwin").as_deref(),
            Some("lark-cli config show")
        );
        assert_eq!(steps[0].auth_url_domain.as_deref(), Some("open.feishu.cn"));
        assert_eq!(steps[1].auth_wait_for_exit, Some(true));
        assert_eq!(cli.status_match.as_deref(), Some("\\bauthorized\\b"));
        assert_eq!(
            cli.status_match_json.as_ref().unwrap()["identity"],
            serde_json::json!("user")
        );
    }

    #[test]
    fn rejects_mcp_server_without_url_or_command() {
        let err = parse_mcp_config(r#"{"mcpServers":{"bad":{}}}"#).unwrap_err();
        assert!(err.to_string().contains("url"), "unexpected: {err}");
    }

    #[test]
    fn platform_command_aliases_and_arrays() {
        let raw = r#"{"windows":["echo a","echo b"],"macos":"echo mac"}"#;
        let cmd: PlatformCommand = serde_json::from_str(raw).unwrap();
        assert_eq!(cmd.for_platform("win32").as_deref(), Some("echo a && echo b"));
        assert_eq!(cmd.for_platform("darwin").as_deref(), Some("echo mac"));
        assert_eq!(cmd.for_platform("linux"), None);
    }

    #[test]
    fn mcp_server_parses_command_by_platform_string_and_array() {
        let raw = r#"{
            "mcpServers": {
              "pointer-admin": {
                "type": "stdio",
                "command": "python3",
                "commandByPlatform": {
                  "darwin": "python3",
                  "win32": "py -3",
                  "linux": ["python3", "${CONNECTOR_DIR}/server.py", "mcp"]
                },
                "args": ["${CONNECTOR_DIR}/server.py", "mcp"]
              }
            }
        }"#;
        let cfg = parse_mcp_config(raw).unwrap();
        let server = cfg.mcp_servers.get("pointer-admin").unwrap();
        assert_eq!(
            server.command_for_platform("darwin"),
            Some(&CommandLines::One("python3".to_string()))
        );
        assert_eq!(
            server.command_for_platform("win32"),
            Some(&CommandLines::One("py -3".to_string()))
        );
        assert_eq!(
            server.command_for_platform("linux"),
            Some(&CommandLines::Many(vec![
                "python3".to_string(),
                "${CONNECTOR_DIR}/server.py".to_string(),
                "mcp".to_string()
            ]))
        );
        assert_eq!(server.command_for_platform("freebsd"), None);
        assert_eq!(server.command.as_deref(), Some("python3"));
    }

    #[test]
    fn parses_token_schema_and_classifies_as_token() {
        let dir = std::env::temp_dir().join(format!(
            "pointer-connector-token-schema-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(MCP_CONFIG_FILE),
            r#"{
              "mcpServers": {
                "itjuzi-mcp": {
                  "type": "streamableHttp",
                  "url": "https://mcp.itjuzi.com/mcp",
                  "headers": {"Authorization": "Bearer ${ITJUZI_MCP_API_KEY}"}
                }
              }
            }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(TOKEN_SCHEMA_FILE),
            r#"{
              "title": "IT桔子 MCP 连接配置",
              "title_en": "ITJuzi MCP Connection Configuration",
              "description": "请输入 API Key",
              "docUrl": "https://example.test/doc",
              "docLabel": "查看接入说明",
              "fields": [{
                "key": "ITJUZI_MCP_API_KEY",
                "label": "API Key",
                "label_en": "API Key",
                "type": "password",
                "required": true,
                "placeholder": "请输入 API Key",
                "description": "用于访问远程 MCP 服务"
              }]
            }"#,
        )
        .unwrap();
        let io = crate::env::host_env();
        let pkg = load_package(io.as_ref(), &dir, "itjuzi-mcp", None).unwrap();
        let schema = pkg.token_schema.as_ref().expect("token schema");
        assert_eq!(schema.title, "IT桔子 MCP 连接配置");
        assert_eq!(schema.title_en.as_deref(), Some("ITJuzi MCP Connection Configuration"));
        assert_eq!(schema.fields.len(), 1);
        assert_eq!(schema.fields[0].key, "ITJUZI_MCP_API_KEY");
        assert_eq!(schema.fields[0].field_type.as_deref(), Some("password"));
        assert!(schema.fields[0].required);
        assert_eq!(pkg.kind, ConnectorKind::McpToken);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inline_workbuddy_token_schema_is_used_when_file_absent() {
        let raw = r#"{
          "mcpServers": {
            "demo": {
              "type": "streamableHttp",
              "url": "https://example.test/mcp",
              "headers": {"Authorization": "Bearer ${DEMO_TOKEN}"},
              "x-workbuddy": {
                "auth": {
                  "type": "token",
                  "tokenSchema": {
                    "title": "Demo",
                    "fields": [{"key": "DEMO_TOKEN", "label": "Token", "type": "password", "required": true}]
                  }
                }
              }
            }
          }
        }"#;
        let cfg = parse_mcp_config(raw).unwrap();
        let schema = inline_token_schema(&cfg).expect("inline schema");
        assert_eq!(schema.fields[0].key, "DEMO_TOKEN");
        assert_eq!(
            classify(Some(&cfg), None, None, Some(&schema)),
            ConnectorKind::McpToken
        );
        assert_eq!(
            classify(Some(&cfg), None, None, None),
            ConnectorKind::McpToken
        );
    }
}
