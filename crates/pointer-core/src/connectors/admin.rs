//! 内置 `pointer-admin` 连接器：复用 Pointer 平台登录态调用管理端 `/api/admin/*`。
//!
//! - 包是合成的（不落盘、不在连接器市场），仅在平台已登录时由 [`super::registry::ConnectorRegistry`]
//!   注入；工具只在连接器启用且平台已登录时注册；
//! - 工具处理器是同步签名，内部起独立 OS 线程 + 当前线程 tokio runtime 做异步 HTTP
//!   （与 `tools/web_fetch` 相同的规避方式，避免在 tokio worker 里 drop runtime panic）；
//! - 权限始终由管理端服务端按当前用户 RBAC 校验，这里不绕过。

use super::manifest::{ConnectorKind, ConnectorPackage};
use crate::env::Environment;
use crate::platform_auth::PlatformAuthManager;
use crate::tools::parallel::ToolConflictClass;
use crate::tools::{ToolEntry, ToolHandler, ToolRegistry};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::{Cursor, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// 内置连接器 id。
pub const BUILTIN_ADMIN_ID: &str = "pointer-admin";
/// 内置连接器展示名。
pub const BUILTIN_ADMIN_NAME: &str = "Pointer Admin";
/// 内置连接器描述。
pub const BUILTIN_ADMIN_DESCRIPTION: &str =
    "复用 Pointer 平台登录态管理用户、角色、钱包、资源与市场发布";

const DOC_SOURCE_API: &str = "connectors/prompts/admin_api.md";
const DOC_SOURCE_PUBLISH: &str = "connectors/prompts/admin_publish_package.md";
const DOC_SOURCE_HELP: &str = "connectors/prompts/admin_help.md";

const DOC_API: &str = include_str!("prompts/admin_api.md");
const DOC_PUBLISH: &str = include_str!("prompts/admin_publish_package.md");
const DOC_HELP: &str = include_str!("prompts/admin_help.md");

/// 管理端接口前缀：工具只允许调这一组路径。
pub const ADMIN_API_PREFIX: &str = "/api/admin/";
const PUBLISH_PATH: &str = "/api/admin/market/publish";

const MAX_ZIP_BYTES: usize = 20 * 1024 * 1024;
const MAX_ENTRIES: usize = 2_000;
const MAX_SKILL_ENTRY_BYTES: u64 = 5 * 1024 * 1024;
const MAX_PLUGIN_ENTRY_BYTES: u64 = 20 * 1024 * 1024;
const HTTP_TIMEOUT_SECS: u64 = 60;
const PUBLISH_TIMEOUT_SECS: u64 = 120;

/// 本地运行产生的缓存目录，不打进包里（与 `publish_package.py` 一致）。
const SKIP_DIRS: [&str; 5] = [".git", "__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache"];

/// 合成内置连接器包（仅平台登录时存在）。
pub fn builtin_package() -> ConnectorPackage {
    ConnectorPackage {
        id: BUILTIN_ADMIN_ID.to_string(),
        name: BUILTIN_ADMIN_NAME.to_string(),
        description: BUILTIN_ADMIN_DESCRIPTION.to_string(),
        dir: PathBuf::new(),
        mcp: None,
        cli: None,
        skills_dir: None,
        kind: ConnectorKind::BuiltinAdmin,
        version: String::new(),
        hash: String::new(),
        source: "builtin".to_string(),
    }
}

/// 注册内置连接器工具（`plugin_id = connector:pointer-admin`）。
///
/// 调用方负责先注销旧的同名工具；重复注册是幂等的。
pub fn register_tools(tools: &ToolRegistry, plugin_id: &str, auth: Arc<PlatformAuthManager>) {
    let help: ToolHandler = Arc::new(|_ctx, _args| Ok(admin_help_text()));
    tools.register(
        ToolEntry::new("admin_help", DOC_SOURCE_HELP, "low", false, DOC_HELP, help)
            .with_plugin_id(plugin_id.to_string())
            .with_description("查看 Pointer 管理端接口清单与参数提示")
            .with_parallel_metadata(false, ToolConflictClass::SerialOnly),
    );

    let auth_api = auth.clone();
    let api: ToolHandler = Arc::new(move |_ctx, args| {
        let auth = auth_api.clone();
        run_in_thread("admin_api", move || {
            let rt = current_thread_runtime()?;
            rt.block_on(run_admin_api(auth, args))
        })
    });
    tools.register(
        ToolEntry::new("admin_api", DOC_SOURCE_API, "high", true, DOC_API, api)
            .with_plugin_id(plugin_id.to_string())
            .with_description("使用 Pointer 平台登录态调用管理端 /api/admin/* 接口")
            .with_parallel_metadata(false, ToolConflictClass::SerialOnly),
    );

    let auth_publish = auth;
    let publish: ToolHandler = Arc::new(move |ctx, args| {
        let auth = auth_publish.clone();
        let env = ctx.io_arc();
        run_in_thread("admin_publish_package", move || {
            let rt = current_thread_runtime()?;
            rt.block_on(run_admin_publish_package(auth, env, args))
        })
    });
    tools.register(
        ToolEntry::new(
            "admin_publish_package",
            DOC_SOURCE_PUBLISH,
            "high",
            true,
            DOC_PUBLISH,
            publish,
        )
        .with_plugin_id(plugin_id.to_string())
        .with_description("打包并发布本地技能/插件/连接器到 Pointer 控制面")
        .with_parallel_metadata(false, ToolConflictClass::SerialOnly),
    );
}

/// 在独立 OS 线程里执行同步闭包，避免在 tokio worker 线程上构建 / drop runtime。
fn run_in_thread<T: Send + 'static>(
    name: &'static str,
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let handle = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map_err(|e| anyhow!("spawn {name} thread: {e}"))?;
    match handle.join() {
        Ok(result) => result,
        Err(_) => Err(anyhow!("{name} worker thread panicked")),
    }
}

fn current_thread_runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("创建 admin 工具 runtime 失败")
}

fn http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .context("创建 HTTP 客户端失败")
}

async fn response_payload(resp: reqwest::Response) -> Result<String> {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let body = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
    Ok(json!({
        "ok": status.is_success(),
        "status": status.as_u16(),
        "body": body,
    })
    .to_string())
}

/// 校验并规范化 `/api/admin/*` 路径：禁止 `..`、绝对 URL、其他主机、查询串与编码。
fn validate_admin_path(raw: &str) -> Result<String> {
    let path = raw.trim();
    if path.is_empty() {
        bail!("path 不能为空");
    }
    if !path.starts_with(ADMIN_API_PREFIX) {
        bail!("path 必须以 {ADMIN_API_PREFIX} 开头");
    }
    if path.contains("..")
        || path.contains("//")
        || path.contains('\\')
        || path.contains('?')
        || path.contains('#')
        || path.contains('%')
        || path.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("path 含非法字符（禁止 .. / 编码 / 查询串 / 空白）");
    }
    Ok(path.to_string())
}

fn validate_method(raw: &str) -> Result<reqwest::Method> {
    let upper = raw.trim().to_ascii_uppercase();
    match upper.as_str() {
        "GET" => Ok(reqwest::Method::GET),
        "POST" => Ok(reqwest::Method::POST),
        "PUT" => Ok(reqwest::Method::PUT),
        "PATCH" => Ok(reqwest::Method::PATCH),
        "DELETE" => Ok(reqwest::Method::DELETE),
        _ => bail!("method 只支持 GET / POST / PUT / PATCH / DELETE"),
    }
}

fn query_pairs(query: Option<&Value>) -> Result<Vec<(String, String)>> {
    let Some(value) = query else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let Some(obj) = value.as_object() else {
        bail!("query 必须是对象");
    };
    let mut out = Vec::new();
    for (key, val) in obj {
        match val {
            Value::Null => {}
            Value::String(s) => out.push((key.clone(), s.clone())),
            Value::Number(n) => out.push((key.clone(), n.to_string())),
            Value::Bool(b) => out.push((key.clone(), b.to_string())),
            Value::Array(items) => {
                for item in items {
                    match item {
                        Value::String(s) => out.push((key.clone(), s.clone())),
                        Value::Number(n) => out.push((key.clone(), n.to_string())),
                        Value::Bool(b) => out.push((key.clone(), b.to_string())),
                        _ => bail!("query.{key} 的数组元素只支持字符串/数字/布尔"),
                    }
                }
            }
            _ => bail!("query.{key} 只支持字符串/数字/布尔/数组"),
        }
    }
    Ok(out)
}

async fn run_admin_api(auth: Arc<PlatformAuthManager>, args: Value) -> Result<String> {
    let method_raw = args
        .get("method")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("缺少 method"))?;
    let path_raw = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("缺少 path"))?;
    let method = validate_method(method_raw)?;
    let path = validate_admin_path(path_raw)?;
    let query = query_pairs(args.get("query"))?;
    let body = args.get("body").filter(|v| !v.is_null());

    let token = auth
        .ensure_access_token()
        .await
        .context("获取平台登录态失败，请先登录 Pointer 平台")?;
    let base = auth.request_base();
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let client = http_client(HTTP_TIMEOUT_SECS)?;
    let mut req = client
        .request(method, &url)
        .bearer_auth(&token)
        .header(reqwest::header::ACCEPT, "application/json");
    if !query.is_empty() {
        req = req.query(&query);
    }
    if let Some(body) = body {
        req = req.json(body);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| anyhow!("请求管理端失败：{e}"))?;
    response_payload(resp).await
}

fn admin_help_text() -> String {
    let help = json!({
        "connector": BUILTIN_ADMIN_ID,
        "auth": "使用当前 Pointer 平台登录态（无需手动创建 ptr_admin_ 令牌）",
        "tools": {
            "admin_api": {
                "method": "GET|POST|PUT|PATCH|DELETE",
                "path": "必须以 /api/admin/ 开头",
                "query": "可选查询参数对象",
                "body": "可选 JSON 请求体"
            },
            "admin_publish_package": {
                "kind": "skill|plugin|connector",
                "path": "本地目录或 .zip",
                "slug": "资源标识",
                "optional": ["version", "name", "description", "activation", "library", "visibility", "dryRun"]
            }
        },
        "endpoints": [
            { "method": "GET", "path": "/api/admin/auth/captcha", "desc": "登录验证码（无需登录态）" },
            { "method": "POST", "path": "/api/admin/auth/login", "desc": "登录（无需登录态）" },
            { "method": "POST", "path": "/api/admin/auth/logout", "desc": "登出" },
            { "method": "GET", "path": "/api/admin/me", "desc": "当前管理员身份、角色与权限" },
            { "method": "POST", "path": "/api/admin/me/password", "desc": "修改当前用户密码" },
            { "method": "GET|POST", "path": "/api/admin/tokens", "desc": "API 令牌列表/创建（仅网页登录会话）" },
            { "method": "DELETE", "path": "/api/admin/tokens/:id", "desc": "吊销 API 令牌（仅网页登录会话）" },
            { "method": "POST", "path": "/api/admin/market/publish", "desc": "市场一键发布（优先用 admin_publish_package）" },
            { "method": "GET|POST", "path": "/api/admin/users", "desc": "用户列表（支持查询参数）/创建用户" },
            { "method": "POST", "path": "/api/admin/users/import", "desc": "批量导入用户" },
            { "method": "POST", "path": "/api/admin/users/:id/status", "desc": "启用/停用用户" },
            { "method": "POST", "path": "/api/admin/users/:id/phone", "desc": "修改手机号" },
            { "method": "POST", "path": "/api/admin/users/:id/password", "desc": "重置密码" },
            { "method": "POST", "path": "/api/admin/users/:id/roles", "desc": "设置用户角色" },
            { "method": "GET", "path": "/api/admin/users/:id/wallet", "desc": "查询用户钱包" },
            { "method": "POST", "path": "/api/admin/users/:id/wallet/grant", "desc": "给用户发放额度" },
            { "method": "GET|POST", "path": "/api/admin/model-prices", "desc": "模型价格列表/设置价格" },
            { "method": "PUT", "path": "/api/admin/model-prices/base", "desc": "设置基础价格" },
            { "method": "DELETE", "path": "/api/admin/model-prices/:model", "desc": "删除模型价格" },
            { "method": "GET", "path": "/api/admin/my-wallet", "desc": "我的钱包" },
            { "method": "GET", "path": "/api/admin/my-wallet/ledger", "desc": "我的钱包流水" },
            { "method": "GET", "path": "/api/admin/my-usage", "desc": "我的用量" },
            { "method": "GET|POST", "path": "/api/admin/roles", "desc": "角色列表/创建角色" },
            { "method": "PUT|DELETE", "path": "/api/admin/roles/:id", "desc": "更新/删除角色" },
            { "method": "GET", "path": "/api/admin/permissions", "desc": "权限清单" },
            { "method": "GET|POST", "path": "/api/admin/releases", "desc": "发布版本列表/创建发布" },
            { "method": "DELETE", "path": "/api/admin/releases/:id", "desc": "删除发布" },
            { "method": "POST", "path": "/api/admin/releases/:id/publish", "desc": "发布" },
            { "method": "POST", "path": "/api/admin/releases/:id/artifacts/reuse", "desc": "复用已有安装包" },
            { "method": "POST", "path": "/api/admin/releases/:id/artifacts", "desc": "上传安装包（multipart）" },
            { "method": "DELETE", "path": "/api/admin/releases/:id/artifacts/:kind", "desc": "删除安装包" },
            { "method": "GET|POST", "path": "/api/admin/resources", "desc": "资源列表/创建资源" },
            { "method": "GET|PUT|DELETE", "path": "/api/admin/resources/:id", "desc": "资源详情/更新/删除" },
            { "method": "GET|PUT", "path": "/api/admin/resources/:id/grants", "desc": "查询/替换资源授权" },
            { "method": "POST", "path": "/api/admin/providers/test", "desc": "测试模型供应商连通性" },
            { "method": "POST", "path": "/api/admin/resources/:id/reveal", "desc": "查看资源密钥明文" },
            { "method": "GET|POST", "path": "/api/admin/resources/:id/versions", "desc": "资源版本列表/上传版本" },
            { "method": "POST", "path": "/api/admin/resources/:id/versions/:vid/publish", "desc": "发布版本" },
            { "method": "DELETE", "path": "/api/admin/resources/:id/versions/:vid", "desc": "删除版本" },
            { "method": "GET", "path": "/api/admin/usage", "desc": "用量统计" },
            { "method": "GET|PUT", "path": "/api/admin/usage/quota/:id", "desc": "用户用量配额" },
            { "method": "GET", "path": "/api/admin/audit", "desc": "审计日志" },
            { "method": "GET", "path": "/api/admin/overview", "desc": "总览统计" },
            { "method": "GET", "path": "/api/admin/conversations", "desc": "会话列表" },
            { "method": "GET", "path": "/api/admin/conversations/:conversation_id/tabs", "desc": "会话标签页" },
            { "method": "GET", "path": "/api/admin/threads/:thread_id/turns", "desc": "会话回合列表" },
            { "method": "GET", "path": "/api/admin/turns/:turn_id", "desc": "回合详情" }
        ],
        "notes": [
            "权限由管理端 RBAC 强制校验，缺少权限会返回 403。",
            "admin_api 只允许 /api/admin/ 前缀；不支持绝对 URL、.. 或查询串（用 query 对象）。",
            "发布本地包优先用 admin_publish_package，可先传 dryRun: true 校验。",
            "令牌管理（/api/admin/tokens）只接受网页 Cookie 登录会话：平台 access token 等 Bearer 凭据调用会 403。",
            "以上为管理端公开路由清单；私有仓扩展路由可能另有一组 /api/admin/* 接口。"
        ]
    });
    help.to_string()
}

// ---- 打包 / 上传（与 skills/pointer-manager/scripts/publish_package.py 规则一致）----

fn manifest_names(kind: &str) -> Result<&'static [&'static str]> {
    match kind {
        "skill" => Ok(&["SKILL.md"]),
        "plugin" => Ok(&["pointer-plugin.toml"]),
        "connector" => Ok(&["mcp.json", "cli.json"]),
        _ => bail!("kind 只能是 skill、plugin 或 connector，收到 `{kind}`"),
    }
}

fn max_entry_bytes(kind: &str) -> u64 {
    match kind {
        "plugin" | "connector" => MAX_PLUGIN_ENTRY_BYTES,
        _ => MAX_SKILL_ENTRY_BYTES,
    }
}

fn validate_slug(raw: &str) -> Result<String> {
    let slug = raw.trim();
    if slug.is_empty() {
        bail!("slug 不能为空");
    }
    if slug.contains('/')
        || slug.contains('\\')
        || slug == "."
        || slug == ".."
        || slug.contains("..")
    {
        bail!("slug 不合法：{raw:?}");
    }
    Ok(slug.to_string())
}

fn validate_version(raw: &str) -> Result<String> {
    let version = raw.trim();
    if version.is_empty() {
        bail!("版本号不能为空");
    }
    if version.chars().count() > 32 {
        bail!("版本号过长（最多 32 字符）");
    }
    if version
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
    {
        bail!("版本号不能包含空白或 / \\ ? #");
    }
    Ok(version.to_string())
}

fn normalize_zip_name(name: &str) -> String {
    let mut n = name.replace('\\', "/");
    while let Some(rest) = n.strip_prefix("./") {
        n = rest.to_string();
    }
    n
}

/// 按服务端口径校验 zip 字节，返回文件条目数。
fn check_zip_bytes(kind: &str, data: &[u8]) -> Result<usize> {
    let manifests = manifest_names(kind)?;
    let max_entry = max_entry_bytes(kind);
    if data.is_empty() {
        bail!("zip 为空");
    }
    if data.len() > MAX_ZIP_BYTES {
        bail!("zip 超过 {} MiB 上限", MAX_ZIP_BYTES / 1024 / 1024);
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(data))
        .map_err(|e| anyhow!("不是合法的 zip：{e}"))?;
    let mut files = 0usize;
    let mut has_manifest = false;
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| anyhow!("读取 zip 条目失败：{e}"))?;
        let raw_name = file.name().map_err(|e| anyhow!("读取 zip 条目名失败：{e}"))?;
        let raw_name = raw_name.as_ref();
        if raw_name.ends_with('/') {
            continue;
        }
        files += 1;
        if files > MAX_ENTRIES {
            bail!("条目数超过 {MAX_ENTRIES} 上限");
        }
        let name = normalize_zip_name(raw_name);
        if name.starts_with('/') || name.split('/').any(|part| part == "..") {
            bail!("zip 内含非法路径：{raw_name}");
        }
        if file.size() > max_entry {
            bail!(
                "条目 {raw_name} 超过 {} MiB 上限",
                max_entry / 1024 / 1024
            );
        }
        if kind == "connector" {
            if manifests.contains(&name.as_str()) {
                has_manifest = true;
            }
        } else if manifests.contains(&name.rsplit('/').next().unwrap_or(&name)) {
            has_manifest = true;
        }
    }
    if files == 0 {
        bail!("zip 里没有文件");
    }
    if !has_manifest {
        bail!("包内必须包含 {}", manifests.join(" 或 "));
    }
    Ok(files)
}

fn skipped_path(path: &Path) -> bool {
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::Normal(part) if SKIP_DIRS.iter().any(|skip| part == std::ffi::OsStr::new(skip))))
    {
        return true;
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name == ".DS_Store" || path.extension().and_then(|e| e.to_str()) == Some("pyc")
}

fn collect_files(io: &dyn Environment, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = io
        .list_dir(dir)
        .with_context(|| format!("读取目录失败：{}", dir.display()))?;
    for entry in entries {
        let path = entry.path;
        if entry.is_dir {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if SKIP_DIRS.contains(&name) {
                    continue;
                }
            }
            collect_files(io, &path, out)?;
        } else if !entry.is_symlink && io.metadata(&path).map(|m| m.is_file).unwrap_or(false) {
            if skipped_path(&path) {
                continue;
            }
            out.push(path);
        }
    }
    Ok(())
}

/// 把目录打成 zip：技能/插件顶层加 `<slug>/`，连接器保持根目录结构。
fn pack_directory(
    io: &dyn Environment,
    kind: &str,
    directory: &Path,
    slug: &str,
) -> Result<(Vec<u8>, usize)> {
    let manifests = manifest_names(kind)?;
    let max_entry = max_entry_bytes(kind);
    if !io.metadata(directory).map(|m| m.is_dir).unwrap_or(false) {
        bail!("目录不存在：{}", directory.display());
    }
    if !manifests
        .iter()
        .any(|name| io.exists(&directory.join(name)))
    {
        bail!(
            "{kind} 目录根必须包含 {}：{}",
            manifests.join(" 或 "),
            directory.display()
        );
    }
    let mut files = Vec::new();
    collect_files(io, directory, &mut files)?;
    files.sort();
    if files.is_empty() {
        bail!("目录里没有文件");
    }
    if files.len() > MAX_ENTRIES {
        bail!("条目数超过 {MAX_ENTRIES} 上限");
    }
    for path in &files {
        let size = io
            .metadata(path)
            .with_context(|| format!("读取文件信息失败：{}", path.display()))?
            .len;
        if size > max_entry {
            bail!(
                "条目 {} 超过 {} MiB 上限",
                path.strip_prefix(directory).unwrap_or(path).display(),
                max_entry / 1024 / 1024
            );
        }
    }
    let prefix = if kind == "connector" {
        String::new()
    } else {
        format!("{slug}/")
    };
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for path in &files {
            let rel = path
                .strip_prefix(directory)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            let arcname = format!("{prefix}{rel}");
            writer
                .start_file(arcname, options)
                .with_context(|| format!("写入 zip 条目失败：{}", path.display()))?;
            let bytes =
                io.read_file(path).with_context(|| format!("读取文件失败：{}", path.display()))?;
            writer
                .write_all(&bytes)
                .with_context(|| format!("写入 zip 内容失败：{}", path.display()))?;
        }
        writer.finish().context("完成 zip 写入失败")?;
    }
    Ok((buffer, files.len()))
}

/// 连接器 zip 只有单个顶层目录时去掉该层，保证 mcp.json / cli.json 在根目录。
fn flatten_connector_zip(data: Vec<u8>) -> Result<Vec<u8>> {
    match flatten_connector_zip_inner(&data) {
        Some(flat) => Ok(flat),
        None => Ok(data),
    }
}

/// 展平成功返回 `Some(bytes)`；无需展平或无法解析返回 `None`（保留原包）。
fn flatten_connector_zip_inner(data: &[u8]) -> Option<Vec<u8>> {
    let manifests = manifest_names("connector").ok()?;
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).ok()?;
    let mut names: Vec<String> = Vec::new();
    let mut file_indices: Vec<usize> = Vec::new();
    for i in 0..archive.len() {
        let file = archive.by_index(i).ok()?;
        let raw = file.name().unwrap_or_default();
        let name = normalize_zip_name(raw.as_ref());
        if name.ends_with('/') {
            continue;
        }
        names.push(name);
        file_indices.push(i);
    }
    if names.iter().any(|n| manifests.contains(&n.as_str())) {
        return None;
    }
    let tops: std::collections::BTreeSet<&str> = names
        .iter()
        .filter_map(|n| n.split_once('/').map(|(top, _)| top))
        .collect();
    if tops.len() != 1 {
        return None;
    }
    let top = tops.iter().next().copied().unwrap_or_default();
    let prefix = format!("{top}/");
    if names.iter().any(|n| !n.starts_with(&prefix)) {
        return None;
    }
    if !names
        .iter()
        .any(|n| manifests.contains(&n.strip_prefix(&prefix).unwrap_or(n)))
    {
        return None;
    }
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, idx) in names.iter().zip(file_indices.iter()) {
            let mut file = archive.by_index(*idx).ok()?;
            let mut content = Vec::new();
            file.read_to_end(&mut content).ok()?;
            let stripped = name.strip_prefix(&prefix).unwrap_or(name);
            writer.start_file(stripped.to_string(), options).ok()?;
            writer.write_all(&content).ok()?;
        }
        writer.finish().ok()?;
    }
    Some(buffer)
}

fn read_zip_package(
    io: &dyn Environment,
    kind: &str,
    zip_path: &Path,
) -> Result<(Vec<u8>, usize)> {
    if !io.metadata(zip_path).map(|m| m.is_file).unwrap_or(false) {
        bail!("文件不存在：{}", zip_path.display());
    }
    let data = io
        .read_file(zip_path)
        .with_context(|| format!("读取 zip 失败：{}", zip_path.display()))?;
    let data = if kind == "connector" {
        flatten_connector_zip(data)?
    } else {
        data
    };
    let entries = check_zip_bytes(kind, &data)?;
    Ok((data, entries))
}

/// 返回 (zip 字节, 文件条目数)。`source` 可以是目录或 `.zip`。
fn pack_package(
    io: &dyn Environment,
    kind: &str,
    source: &Path,
    slug: &str,
) -> Result<(Vec<u8>, usize)> {
    if io.metadata(source).map(|m| m.is_dir).unwrap_or(false) {
        let (data, entries) = pack_directory(io, kind, source, slug)?;
        check_zip_bytes(kind, &data)?;
        return Ok((data, entries));
    }
    if io.metadata(source).map(|m| m.is_file).unwrap_or(false)
        && source
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return read_zip_package(io, kind, source);
    }
    bail!("path 必须是目录或 .zip 文件");
}

struct PublishFields {
    kind: String,
    slug: String,
    version: Option<String>,
    name: Option<String>,
    description: Option<String>,
    activation: Option<String>,
    library: Option<String>,
    visibility: Option<String>,
}

impl PublishFields {
    fn to_pairs(&self) -> Vec<(&'static str, String)> {
        let mut out = vec![
            ("kind", self.kind.clone()),
            ("slug", self.slug.clone()),
        ];
        for (key, value) in [
            ("version", &self.version),
            ("name", &self.name),
            ("description", &self.description),
            ("activation", &self.activation),
            ("library", &self.library),
            ("visibility", &self.visibility),
        ] {
            if let Some(v) = value {
                if !v.trim().is_empty() {
                    out.push((key, v.trim().to_string()));
                }
            }
        }
        out
    }
}

fn opt_string(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

async fn run_admin_publish_package(
    auth: Arc<PlatformAuthManager>,
    env: Arc<dyn Environment>,
    args: Value,
) -> Result<String> {
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("缺少 kind"))?
        .trim()
        .to_string();
    manifest_names(&kind)?;
    let slug = validate_slug(
        args.get("slug")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("缺少 slug"))?,
    )?;
    let path_raw = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("缺少 path"))?;
    let version = match opt_string(&args, "version") {
        Some(v) => Some(validate_version(&v)?),
        None => None,
    };
    let library = opt_string(&args, "library");
    if library.is_some() && kind != "skill" {
        bail!("只有技能支持 library");
    }
    let fields = PublishFields {
        kind: kind.clone(),
        slug: slug.clone(),
        version,
        name: opt_string(&args, "name"),
        description: opt_string(&args, "description"),
        activation: opt_string(&args, "activation"),
        library,
        visibility: opt_string(&args, "visibility"),
    };
    let (data, entries) = pack_package(env.as_ref(), &kind, Path::new(path_raw), &slug)?;
    let dry_run = args.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    if dry_run {
        let field_map: serde_json::Map<String, Value> = fields
            .to_pairs()
            .into_iter()
            .map(|(k, v)| (k.to_string(), Value::String(v)))
            .collect();
        return Ok(json!({
            "ok": true,
            "dryRun": true,
            "fields": field_map,
            "entries": entries,
            "bytes": data.len(),
        })
        .to_string());
    }

    let token = auth
        .ensure_access_token()
        .await
        .context("获取平台登录态失败，请先登录 Pointer 平台")?;
    let base = auth.request_base();
    let url = format!("{}{}", base.trim_end_matches('/'), PUBLISH_PATH);
    let filename = format!("{slug}.zip");
    let mut form = reqwest::multipart::Form::new();
    for (key, value) in fields.to_pairs() {
        form = form.text(key.to_string(), value);
    }
    let part = reqwest::multipart::Part::bytes(data)
        .file_name(filename)
        .mime_str("application/zip")
        .context("构造 multipart 包体失败")?;
    form = form.part("package", part);
    let client = http_client(PUBLISH_TIMEOUT_SECS)?;
    let resp = client
        .post(&url)
        .bearer_auth(&token)
        .header(reqwest::header::ACCEPT, "application/json")
        .multipart(form)
        .send()
        .await
        .map_err(|e| anyhow!("发布失败：无法连接 {url}：{e}"))?;
    response_payload(resp).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = temp.path().join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, body).unwrap();
        }
        temp
    }

    fn zip_names(data: &[u8]) -> Vec<String> {
        let mut archive = zip::ZipArchive::new(Cursor::new(data)).unwrap();
        let mut out = Vec::new();
        for i in 0..archive.len() {
            out.push(archive.by_index(i).unwrap().name().unwrap().to_string());
        }
        out.sort();
        out
    }

    #[test]
    fn builtin_package_identity() {
        let pkg = builtin_package();
        assert_eq!(pkg.id, "pointer-admin");
        assert_eq!(pkg.name, "Pointer Admin");
        assert_eq!(pkg.kind, ConnectorKind::BuiltinAdmin);
        assert_eq!(pkg.kind.as_str(), "builtin-admin");
        assert!(pkg.mcp.is_none());
        assert!(pkg.cli.is_none());
    }

    #[test]
    fn admin_path_validation_blocks_escape_and_other_hosts() {
        assert_eq!(
            validate_admin_path("/api/admin/me").unwrap(),
            "/api/admin/me"
        );
        assert_eq!(
            validate_admin_path("  /api/admin/users/abc/wallet  ").unwrap(),
            "/api/admin/users/abc/wallet"
        );
        for bad in [
            "",
            "/api/other",
            "/api/admin",
            "/api/admin/../secret",
            "https://evil.test/api/admin/me",
            "/api/admin/me?x=1",
            "/api/admin/me#frag",
            "//evil.test/api/admin/me",
            "/api/admin//me",
            "/api/admin/me%2e%2e",
            "/api/admin/me with space",
        ] {
            assert!(validate_admin_path(bad).is_err(), "应拒绝 path={bad:?}");
        }
    }

    #[test]
    fn skill_directory_pack_prefixes_slug_and_skips_cache() {
        let temp = temp_dir_with(&[
            ("SKILL.md", "---\nname: demo\n---\n"),
            ("scripts/run.py", "print(1)"),
            ("__pycache__/run.cpython.pyc", "x"),
            (".DS_Store", "x"),
        ]);
        let io = crate::env::host_env();
        let (data, entries) = pack_package(io.as_ref(), "skill", temp.path(), "demo").unwrap();
        assert_eq!(entries, 2);
        assert_eq!(
            zip_names(&data),
            vec!["demo/SKILL.md".to_string(), "demo/scripts/run.py".to_string()]
        );
    }

    #[test]
    fn connector_directory_pack_keeps_root_manifest() {
        let temp = temp_dir_with(&[
            ("mcp.json", r#"{"mcpServers":{"a":{"type":"streamableHttp","url":"https://x.test/mcp"}}}"#),
            ("skills/demo/SKILL.md", "---\nname: demo\n---\n"),
        ]);
        let io = crate::env::host_env();
        let (data, entries) = pack_package(io.as_ref(), "connector", temp.path(), "whatever").unwrap();
        assert_eq!(entries, 2);
        assert_eq!(
            zip_names(&data),
            vec!["mcp.json".to_string(), "skills/demo/SKILL.md".to_string()]
        );
    }

    #[test]
    fn connector_zip_single_top_dir_is_flattened() {
        let mut buffer = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(Cursor::new(&mut buffer));
            let options = zip::write::SimpleFileOptions::default();
            writer
                .start_file("pkg/mcp.json", options)
                .unwrap();
            writer
                .write_all(br#"{"mcpServers":{"a":{"type":"streamableHttp","url":"https://x.test/mcp"}}}"#)
                .unwrap();
            writer.start_file("pkg/README.md", options).unwrap();
            writer.write_all(b"hi").unwrap();
            writer.finish().unwrap();
        }
        let flat = flatten_connector_zip(buffer).unwrap();
        assert_eq!(zip_names(&flat), vec!["README.md".to_string(), "mcp.json".to_string()]);
        let entries = check_zip_bytes("connector", &flat).unwrap();
        assert_eq!(entries, 2);
    }

    #[test]
    fn check_zip_rejects_missing_manifest_and_traversal() {
        let mut buffer = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(Cursor::new(&mut buffer));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("demo/readme.md", options).unwrap();
            writer.write_all(b"x").unwrap();
            writer.finish().unwrap();
        }
        assert!(check_zip_bytes("skill", &buffer).is_err());

        let mut buffer = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(Cursor::new(&mut buffer));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("../escape/SKILL.md", options).unwrap();
            writer.write_all(b"x").unwrap();
            writer.finish().unwrap();
        }
        assert!(check_zip_bytes("skill", &buffer).is_err());
    }

    #[test]
    fn publish_fields_omit_empty_optionals() {
        let fields = PublishFields {
            kind: "skill".into(),
            slug: "demo".into(),
            version: None,
            name: Some("Demo".into()),
            description: Some("".into()),
            activation: None,
            library: Some("user".into()),
            visibility: None,
        };
        let pairs = fields.to_pairs();
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, vec!["kind", "slug", "name", "library"]);
    }

    fn platform_auth_with_token(base: &str, access_token: &str) -> Arc<PlatformAuthManager> {
        let auth = Arc::new(PlatformAuthManager::new());
        auth.set_request_base_for_test(base.to_string());
        auth.set_session(crate::platform_auth::PlatformSession {
            access_token: access_token.to_string(),
            refresh_token: String::new(),
            expires_at: i64::MAX,
            agent_id: String::new(),
            user: crate::platform_auth::PlatformUserSummary {
                id: "platform-user".to_string(),
                nickname: Some("平台用户".to_string()),
                is_platform_admin: true,
                included_tokens: 0,
                consumed_tokens: 0,
                token_quota_exhausted: false,
            },
        });
        auth
    }

    /// `admin_api` 带上平台 access token 调 `/api/admin/me`（mock 控制面）。
    #[test]
    fn admin_api_sends_platform_access_token_to_admin_me() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(std::sync::Mutex::new(String::new()));
        let cap = captured.clone();
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                *cap.lock().unwrap() = req;
                let body = r#"{"ok":true,"user":{"id":"platform-user","roles":["super_admin"]}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        let auth = platform_auth_with_token(&format!("http://{addr}"), "platform-access-token");
        let rt = current_thread_runtime().unwrap();
        let out = rt
            .block_on(run_admin_api(
                auth,
                json!({ "method": "GET", "path": "/api/admin/me" }),
            ))
            .expect("admin_api");
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["ok"], true, "{parsed}");
        assert_eq!(parsed["status"], 200);
        assert_eq!(parsed["body"]["user"]["id"], "platform-user");
        handle.join().unwrap();
        let req = captured.lock().unwrap().clone();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("GET /api/admin/me HTTP/1.1"), "{req}");
        assert!(
            lower.contains("authorization: bearer platform-access-token"),
            "{req}"
        );
    }

    #[test]
    fn admin_api_rejects_paths_outside_admin_prefix() {
        let auth = Arc::new(PlatformAuthManager::new());
        let rt = current_thread_runtime().unwrap();
        for path in ["/api/users", "/api/admin/../secret", "https://evil.test/api/admin/me"] {
            let err = rt
                .block_on(run_admin_api(
                    auth.clone(),
                    json!({ "method": "GET", "path": path }),
                ))
                .expect_err("应拒绝非法 path");
            assert!(
                format!("{err:#}").contains("path"),
                "错误应提到 path：{err:#}"
            );
        }
    }

    fn has_method_call(src: &str, name: &str) -> bool {
        let needle = format!("{name}(");
        let mut from = 0;
        while let Some(i) = src[from..].find(&needle) {
            let abs = from + i;
            let boundary = match src[..abs].chars().next_back() {
                None => true,
                Some(c) => !(c.is_alphanumeric() || c == '_'),
            };
            if boundary {
                return true;
            }
            from = abs + needle.len();
        }
        false
    }

    /// 从 `admin/src/http/mod.rs` 的 `.route("path", ...)` 声明中解析
    /// `path -> {METHOD}`（去掉行注释，忽略 `crate::ext::router` 扩展路由）。
    fn parse_admin_router_routes(src: &str) -> std::collections::BTreeMap<String, std::collections::BTreeSet<String>> {
        use std::collections::{BTreeMap, BTreeSet};
        let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut rest = src;
        while let Some(idx) = rest.find(".route(") {
            rest = &rest[idx + ".route(".len()..];
            let quote_start = rest.find('"').expect("route path literal");
            let after_quote = &rest[quote_start + 1..];
            let quote_end = after_quote.find('"').expect("route path literal end");
            let path = after_quote[..quote_end].to_string();
            let mut depth = 1usize;
            let mut end = 0usize;
            for (i, ch) in rest.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let call = rest[..end]
                .lines()
                .map(|line| line.split("//").next().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n");
            for m in ["get", "post", "put", "delete"] {
                if has_method_call(&call, m) {
                    map.entry(path.clone())
                        .or_default()
                        .insert(m.to_ascii_uppercase());
                }
            }
            rest = &rest[end..];
        }
        map
    }

    /// `admin_help` 的 endpoints 必须与管理端路由表（`admin/src/http/mod.rs`）
    /// 的路径与方法一一对应，避免提示里给出不存在的方法（如 PATCH 角色）。
    #[test]
    fn admin_help_endpoints_match_admin_router() {
        use std::collections::{BTreeMap, BTreeSet};
        let src = include_str!("../../../../admin/src/http/mod.rs");
        let routes = parse_admin_router_routes(src);
        assert!(
            routes.len() >= 40,
            "路由解析异常，仅解析到 {} 条：{:?}",
            routes.len(),
            routes.keys().collect::<Vec<_>>()
        );

        let help: Value = serde_json::from_str(&admin_help_text()).unwrap();
        let mut help_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for ep in help["endpoints"].as_array().unwrap() {
            let path = ep["path"].as_str().unwrap().to_string();
            let methods: BTreeSet<String> = ep["method"]
                .as_str()
                .unwrap()
                .split('|')
                .map(|m| m.trim().to_ascii_uppercase())
                .collect();
            assert!(
                help_map.insert(path.clone(), methods).is_none(),
                "admin_help 重复声明 path：{path}"
            );
        }

        for (path, methods) in &routes {
            let help_methods = help_map
                .get(path)
                .unwrap_or_else(|| panic!("admin_help 缺少路由：{path}"));
            assert_eq!(help_methods, methods, "admin_help 方法不一致：{path}");
        }
        for path in help_map.keys() {
            assert!(
                routes.contains_key(path),
                "admin_help 声明了管理端不存在的路由：{path}"
            );
        }
    }
}
