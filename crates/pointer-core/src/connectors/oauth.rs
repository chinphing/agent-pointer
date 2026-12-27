//! 连接器 OAuth：401 发现、元数据、PKCE、授权 URL、code 交换/刷新与凭据存取
//! （设计文档 §3 / 验收 4）。
//!
//! 流程：
//! 1. 向 MCP 端点发一次 `initialize`，拿 401 的 `WWW-Authenticate: Bearer resource_metadata="..."`；
//! 2. GET `resource_metadata` → 取 `authorization_servers[0]`；
//! 3. GET `{issuer}/.well-known/oauth-authorization-server`（404 时退回 openid-configuration）；
//! 4. 本地生成 PKCE（S256）与 state，拼授权 URL；
//! 5. loopback 收到 code 后 `exchange_code`，token 加密存进 `ConnectorCredentialsStore`；
//! 6. 过期用 `refresh_token` 刷新。

use super::credentials::ConnectorCredentialsStore;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn b64_url_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(20);

/// 最小 HTTP 响应（发现 / token 端点用）。
#[derive(Debug, Clone)]
pub struct HttpResult {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: String,
}

/// 在独立线程里发阻塞 HTTP 请求（避免在 tokio 线程里创建/释放 blocking client）。
fn http_request(
    method: &str,
    url: &str,
    headers: Vec<(String, String)>,
    body: Option<(String, String)>,
    timeout: Duration,
) -> Result<HttpResult> {
    let method = method.to_string();
    let url = url.to_string();
    let (tx, rx) = std::sync::mpsc::channel::<Result<HttpResult>>();
    std::thread::spawn(move || {
        let result = (|| -> Result<HttpResult> {
            let client = reqwest::blocking::Client::builder()
                .timeout(timeout)
                .build()
                .map_err(|e| anyhow!("创建 OAuth HTTP 客户端失败: {e}"))?;
            let m = reqwest::Method::from_bytes(method.as_bytes())
                .map_err(|e| anyhow!("非法 HTTP 方法 `{method}`: {e}"))?;
            let mut req = client.request(m, &url);
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if let Some((content_type, body)) = body {
                req = req.header(reqwest::header::CONTENT_TYPE, content_type).body(body);
            }
            let resp = req.send().map_err(|e| anyhow!("OAuth HTTP 请求 {url} 失败: {e}"))?;
            let status = resp.status().as_u16();
            let mut resp_headers = HashMap::new();
            for (k, v) in resp.headers() {
                if let Ok(s) = v.to_str() {
                    resp_headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                }
            }
            let body = resp
                .text()
                .map_err(|e| anyhow!("读取 OAuth HTTP 响应失败: {e}"))?;
            Ok(HttpResult {
                status,
                headers: resp_headers,
                body,
            })
        })();
        let _ = tx.send(result);
    });
    rx.recv()
        .map_err(|_| anyhow!("OAuth HTTP 请求线程意外退出"))?
}

/// GET SSE 探测：只读响应前缀，避免开放 SSE 流一直保持连接导致 `.text()` 超时。
fn http_get_sse_prefix(
    url: &str,
    headers: Vec<(String, String)>,
    timeout: Duration,
) -> Result<HttpResult> {
    use std::io::Read as _;
    let url = url.to_string();
    let (tx, rx) = std::sync::mpsc::channel::<Result<HttpResult>>();
    std::thread::spawn(move || {
        let result = (|| -> Result<HttpResult> {
            let client = reqwest::blocking::Client::builder()
                .timeout(timeout)
                .build()
                .map_err(|e| anyhow!("创建 OAuth HTTP 客户端失败: {e}"))?;
            let mut req = client.get(&url);
            for (k, v) in &headers {
                req = req.header(k.as_str(), v.as_str());
            }
            let mut resp = req.send().map_err(|e| anyhow!("OAuth HTTP 请求 {url} 失败: {e}"))?;
            let status = resp.status().as_u16();
            let mut resp_headers = HashMap::new();
            for (k, v) in resp.headers() {
                if let Ok(s) = v.to_str() {
                    resp_headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                }
            }
            let body = if status == 200 {
                let mut buf = [0u8; 512];
                let n = resp.read(&mut buf).unwrap_or(0);
                String::from_utf8_lossy(&buf[..n]).into_owned()
            } else {
                resp.text().unwrap_or_default()
            };
            Ok(HttpResult { status, headers: resp_headers, body })
        })();
        let _ = tx.send(result);
    });
    rx.recv()
        .map_err(|_| anyhow!("OAuth HTTP 请求线程意外退出"))?
}

/// 受保护资源元数据（RFC 9728）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProtectedResourceMetadata {
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
}

/// 授权服务器元数据（RFC 8414）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthorizationServerMetadata {
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub authorization_endpoint: String,
    #[serde(default)]
    pub token_endpoint: String,
    #[serde(default)]
    pub registration_endpoint: Option<String>,
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
    /// 服务器支持的 token 端点客户端认证方式（RFC 8414
    /// `token_endpoint_auth_methods_supported`）。为空表示服务器未声明。
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Vec<String>,
    /// RFC 7009 令牌撤销端点；未声明时解绑只清理本地凭据。
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
}

/// 按授权服务器声明的 `token_endpoint_auth_methods_supported` 选择注册时使用的
/// token 端点认证方式。
///
/// - 未声明或声明包含 `none` → `none`（公开客户端 + PKCE）；
/// - 否则声明包含 `client_secret_post` → `client_secret_post`；
/// - 其他声明（当前客户端不支持的认证方式）→ 仍按 `none` 注册。
pub fn negotiate_token_endpoint_auth_method(server: &AuthorizationServerMetadata) -> &'static str {
    let supports = |method: &str| {
        server
            .token_endpoint_auth_methods_supported
            .iter()
            .any(|m| m.trim().eq_ignore_ascii_case(method))
    };
    if server.token_endpoint_auth_methods_supported.is_empty() || supports("none") {
        "none"
    } else if supports("client_secret_post") {
        "client_secret_post"
    } else {
        "none"
    }
}

/// 授权服务器返回的客户端信息（RFC 7591 动态客户端注册 / 持久化复用）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OAuthClient {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
    /// 注册时登记的 redirect_uri（loopback 端口每次可能变化）。
    ///
    /// 旧凭据没有该字段；复用客户端前必须确认与本次 redirect_uri 一致，
    /// 否则重新注册（否则授权服务器会因 redirect_uri 不匹配拒绝授权）。
    #[serde(default)]
    pub redirect_uri: Option<String>,
}

/// 刷新 token 所需的授权服务器元数据（随凭据持久化）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct OAuthMeta {
    pub token_endpoint: String,
    #[serde(default)]
    pub resource: Option<String>,
    /// 授权服务器声明的令牌撤销端点（RFC 7009），解绑时用于撤销远端授权。
    #[serde(default)]
    pub revocation_endpoint: Option<String>,
}

/// 一次完整的发现结果。
#[derive(Debug, Clone)]
pub struct OAuthDiscovery {
    pub resource_metadata_url: String,
    pub protected: ProtectedResourceMetadata,
    pub auth_server_metadata_url: String,
    pub server: AuthorizationServerMetadata,
}

/// 从 `WWW-Authenticate` 头里取 `resource_metadata` / `resource_metadata_uri`。
pub fn parse_resource_metadata_url(header: &str) -> Option<String> {
    for key in ["resource_metadata_uri", "resource_metadata"] {
        if let Some(value) = parse_auth_param(header, key) {
            return Some(value);
        }
    }
    None
}

fn parse_auth_param(header: &str, key: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(key) {
        let idx = from + rel;
        let before_ok = idx == 0 || {
            let b = lower.as_bytes()[idx - 1];
            !b.is_ascii_alphanumeric() && b != b'_'
        };
        let after = idx + key.len();
        if before_ok {
            let rest = header[after..].trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let rest = rest.trim_start();
                let value = if let Some(stripped) = rest.strip_prefix('"') {
                    stripped
                        .find('"')
                        .map(|end| stripped[..end].trim().to_string())
                } else {
                    let end = rest
                        .find(|c: char| c == ',' || c.is_whitespace())
                        .unwrap_or(rest.len());
                    Some(rest[..end].trim().to_string())
                };
                if let Some(value) = value.filter(|v| !v.is_empty()) {
                    return Some(value);
                }
            }
        }
        from = after;
    }
    None
}

fn origin_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let mut origin = format!("{}://{}", parsed.scheme(), host);
    if let Some(port) = parsed.port() {
        origin.push_str(&format!(":{port}"));
    }
    Some(origin)
}

fn origin_and_path(url: &str) -> Option<(String, String)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let origin = origin_of(url)?;
    let path = parsed.path().trim_end_matches('/').to_string();
    Some((origin, path))
}

/// 把 `WWW-Authenticate` 里的资源元数据地址按 MCP URL 解析（支持相对路径）。
fn resolve_metadata_url(base: &str, value: &str) -> String {
    let value = value.trim();
    if let Ok(url) = reqwest::Url::parse(value) {
        return url.to_string();
    }
    if let Ok(base) = reqwest::Url::parse(base) {
        if let Ok(joined) = base.join(value) {
            return joined.to_string();
        }
    }
    value.to_string()
}

fn dedup_urls(urls: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for url in urls {
        if !url.is_empty() && !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

/// 401 后尝试的资源元数据候选：显式 `resource_metadata`，再按 RFC 9728 回退默认 well-known。
fn resource_metadata_candidates(mcp_url: &str, www_authenticate: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(www) = www_authenticate {
        if let Some(metadata_url) = parse_resource_metadata_url(www) {
            out.push(resolve_metadata_url(mcp_url, &metadata_url));
        }
    }
    if let Some((origin, path)) = origin_and_path(mcp_url) {
        out.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
        out.push(format!("{origin}/.well-known/oauth-protected-resource"));
        if !path.is_empty() {
            out.push(format!(
                "{origin}{path}/.well-known/oauth-protected-resource"
            ));
        }
    }
    dedup_urls(out)
}

fn is_sse_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .map(|u| u.path().trim_end_matches('/').ends_with("/sse"))
        .unwrap_or(false)
}

fn initialize_payload() -> String {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "pointer", "version": env!("CARGO_PKG_VERSION") },
        }
    })
    .to_string()
}

fn jsonrpc_has_result(body: &str) -> bool {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        return value.get("result").is_some();
    }
    // SSE：逐行找 `data: {...}` 里的 JSON-RPC result。
    for line in body.lines() {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            continue;
        };
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(data.trim()) {
            if value.get("result").is_some() {
                return true;
            }
        }
    }
    false
}

/// MCP 端点 `initialize` 探测结果。
#[derive(Debug, Clone)]
pub enum McpEndpointProbe {
    /// `initialize` 成功（返回 JSON-RPC result）：端点无需 OAuth，可直接启用。
    Open,
    /// 401：需要 OAuth（可能带 `WWW-Authenticate`）。
    NeedsOAuth { www_authenticate: Option<String> },
    /// 网络错误或非预期响应（含 405 / 500 / HTML / JSON-RPC error）。
    Failed { status: Option<u16>, body: String },
}

/// 向 MCP 端点发一次 `initialize`，判断是免 OAuth 还是需要 OAuth。
///
/// SSE 端点 POST 返回 400/404/405/406 时回退为 `GET Accept: text/event-stream` 探测 401。
pub fn probe_mcp_endpoint(
    mcp_url: &str,
    headers: &HashMap<String, String>,
    timeout: Duration,
) -> McpEndpointProbe {
    let mut req_headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    req_headers.push((
        "Accept".to_string(),
        "application/json, text/event-stream".to_string(),
    ));
    let resp = match http_request(
        "POST",
        mcp_url,
        req_headers,
        Some(("application/json".to_string(), initialize_payload())),
        timeout,
    ) {
        Ok(resp) => resp,
        Err(e) => {
            return McpEndpointProbe::Failed {
                status: None,
                body: e.to_string(),
            }
        }
    };
    if resp.status == 401 {
        return McpEndpointProbe::NeedsOAuth {
            www_authenticate: resp.headers.get("www-authenticate").cloned(),
        };
    }
    if matches!(resp.status, 400 | 404 | 405 | 406) && is_sse_url(mcp_url) {
        let mut get_headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        get_headers.push(("Accept".to_string(), "text/event-stream".to_string()));
        match http_get_sse_prefix(mcp_url, get_headers, timeout) {
            Ok(get_resp) if get_resp.status == 401 => {
                return McpEndpointProbe::NeedsOAuth {
                    www_authenticate: get_resp.headers.get("www-authenticate").cloned(),
                }
            }
            Ok(get_resp)
                if get_resp.status == 200
                    && (jsonrpc_has_result(&get_resp.body)
                        || (get_resp
                            .headers
                            .get("content-type")
                            .is_some_and(|ct| ct.contains("text/event-stream"))
                            && get_resp.body.contains("data:"))) =>
            {
                return McpEndpointProbe::Open
            }
            Ok(get_resp) => {
                return McpEndpointProbe::Failed {
                    status: Some(get_resp.status),
                    body: get_resp.body.chars().take(300).collect(),
                }
            }
            Err(e) => {
                return McpEndpointProbe::Failed {
                    status: None,
                    body: e.to_string(),
                }
            }
        }
    }
    if matches!(resp.status, 200 | 202) && jsonrpc_has_result(&resp.body) {
        return McpEndpointProbe::Open;
    }
    McpEndpointProbe::Failed {
        status: Some(resp.status),
        body: resp.body.chars().take(300).collect(),
    }
}

fn discovery_from_auth_metadata(
    url: &str,
    value: &serde_json::Value,
) -> Option<OAuthDiscovery> {
    let server: AuthorizationServerMetadata = serde_json::from_value(value.clone()).ok()?;
    if server.authorization_endpoint.trim().is_empty() || server.token_endpoint.trim().is_empty() {
        return None;
    }
    let mut protected: ProtectedResourceMetadata =
        serde_json::from_value(value.clone()).unwrap_or_default();
    if protected.authorization_servers.is_empty() {
        if let Some(issuer) = server.issuer.clone().filter(|s| !s.trim().is_empty()) {
            protected.authorization_servers.push(issuer);
        }
    }
    Some(OAuthDiscovery {
        resource_metadata_url: url.to_string(),
        protected,
        auth_server_metadata_url: url.to_string(),
        server,
    })
}

fn is_resource_metadata_json(value: &serde_json::Value) -> bool {
    value
        .get("authorization_servers")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
        || value
            .get("resource")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
}

fn resolve_from_protected(
    resource_metadata_url: &str,
    protected: ProtectedResourceMetadata,
    fallback_issuer: Option<String>,
    timeout: Duration,
) -> Result<OAuthDiscovery> {
    let issuer = protected
        .authorization_servers
        .first()
        .cloned()
        .or_else(|| protected.resource.as_deref().and_then(origin_of))
        .or(fallback_issuer)
        .ok_or_else(|| anyhow!("资源元数据缺少 authorization_servers"))?;
    let (auth_server_metadata_url, server) =
        fetch_authorization_server_metadata(&issuer, timeout)?;
    Ok(OAuthDiscovery {
        resource_metadata_url: resource_metadata_url.to_string(),
        protected,
        auth_server_metadata_url,
        server,
    })
}

/// 由 401 的 `WWW-Authenticate` 头完成全部发现。
pub fn discover_from_www_authenticate(
    www_authenticate: &str,
    timeout: Duration,
) -> Result<OAuthDiscovery> {
    let metadata_url = parse_resource_metadata_url(www_authenticate)
        .ok_or_else(|| anyhow!("401 WWW-Authenticate 缺少 resource_metadata: {www_authenticate}"))?;
    discover_from_resource_metadata_url(&metadata_url, timeout)
}

/// GET `resource_metadata` 并继续发现授权服务器元数据。
///
/// 兼容两种返回：
/// - 标准 RFC 9728 资源元数据（`authorization_servers` / `resource`）；
/// - 直接返回 RFC 8414 授权服务器元数据（`authorization_endpoint` + `token_endpoint`）。
pub fn discover_from_resource_metadata_url(
    resource_metadata_url: &str,
    timeout: Duration,
) -> Result<OAuthDiscovery> {
    let resp = http_request(
        "GET",
        resource_metadata_url,
        vec![("Accept".into(), "application/json".into())],
        None,
        timeout,
    )?;
    if resp.status != 200 {
        return Err(anyhow!(
            "获取 OAuth 资源元数据失败（{}）：{}",
            resp.status,
            resp.body.chars().take(200).collect::<String>()
        ));
    }
    let value: serde_json::Value = serde_json::from_str(&resp.body)
        .with_context(|| format!("解析资源元数据失败: {resource_metadata_url}"))?;
    if let Some(discovery) = discovery_from_auth_metadata(resource_metadata_url, &value) {
        return Ok(discovery);
    }
    let protected: ProtectedResourceMetadata = serde_json::from_value(value)
        .with_context(|| format!("解析资源元数据失败: {resource_metadata_url}"))?;
    resolve_from_protected(
        resource_metadata_url,
        protected,
        origin_of(resource_metadata_url),
        timeout,
    )
}

/// 按候选顺序探测资源元数据，并继续发现授权服务器元数据。
fn discover_with_fallback(
    mcp_url: &str,
    www_authenticate: Option<&str>,
    timeout: Duration,
) -> Result<OAuthDiscovery> {
    let candidates = resource_metadata_candidates(mcp_url, www_authenticate);
    let mut last_err: Option<anyhow::Error> = None;
    for candidate in candidates {
        let resp = match http_request(
            "GET",
            &candidate,
            vec![("Accept".into(), "application/json".into())],
            None,
            timeout,
        ) {
            Ok(resp) => resp,
            Err(e) => {
                last_err = Some(e);
                continue;
            }
        };
        if resp.status != 200 {
            last_err = Some(anyhow!(
                "获取 OAuth 资源元数据失败（{candidate} → {}）",
                resp.status
            ));
            continue;
        }
        let value: serde_json::Value = match serde_json::from_str(&resp.body) {
            Ok(v) => v,
            Err(e) => {
                last_err = Some(anyhow!("解析资源元数据失败（{candidate}）: {e}"));
                continue;
            }
        };
        if let Some(discovery) = discovery_from_auth_metadata(&candidate, &value) {
            return Ok(discovery);
        }
        if !is_resource_metadata_json(&value) {
            last_err = Some(anyhow!("资源元数据缺少 authorization_servers（{candidate}）"));
            continue;
        }
        let protected: ProtectedResourceMetadata = match serde_json::from_value(value) {
            Ok(p) => p,
            Err(e) => {
                last_err = Some(anyhow!("解析资源元数据失败（{candidate}）: {e}"));
                continue;
            }
        };
        match resolve_from_protected(&candidate, protected, origin_of(mcp_url), timeout) {
            Ok(discovery) => return Ok(discovery),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("无法发现 OAuth 资源元数据: {mcp_url}")))
}

fn auth_metadata_candidates(issuer: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((origin, path)) = origin_and_path(issuer) {
        // RFC 8414：issuer 带路径时，well-known 段插在 origin 与 issuer path 之间。
        if !path.is_empty() {
            out.push(format!(
                "{origin}/.well-known/oauth-authorization-server{path}"
            ));
            out.push(format!("{origin}/.well-known/openid-configuration{path}"));
        }
        out.push(format!("{origin}{path}/.well-known/oauth-authorization-server"));
        out.push(format!("{origin}{path}/.well-known/openid-configuration"));
    }
    dedup_urls(out)
}

fn fetch_authorization_server_metadata(
    issuer: &str,
    timeout: Duration,
) -> Result<(String, AuthorizationServerMetadata)> {
    let candidates = auth_metadata_candidates(issuer);
    let mut last_err: Option<anyhow::Error> = None;
    for url in candidates {
        match http_request(
            "GET",
            &url,
            vec![("Accept".into(), "application/json".into())],
            None,
            timeout,
        ) {
            Ok(resp) if resp.status == 200 => match serde_json::from_str::<AuthorizationServerMetadata>(&resp.body) {
                Ok(server)
                    if !server.authorization_endpoint.trim().is_empty()
                        && !server.token_endpoint.trim().is_empty() =>
                {
                    return Ok((url, server));
                }
                Ok(_) => {
                    last_err = Some(anyhow!("授权服务器元数据缺少端点（{url}）"));
                }
                Err(e) => last_err = Some(anyhow!("解析授权服务器元数据失败（{url}）: {e}")),
            },
            Ok(resp) => {
                last_err = Some(anyhow!(
                    "获取授权服务器元数据失败（{url} → {}）",
                    resp.status
                ))
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("无法发现授权服务器元数据: {issuer}")))
}

/// 向 MCP 端点发一次 `initialize`，从 401 响应完成 OAuth 发现。
pub fn discover_from_mcp_endpoint(
    mcp_url: &str,
    headers: &HashMap<String, String>,
    timeout: Duration,
) -> Result<OAuthDiscovery> {
    match probe_mcp_endpoint(mcp_url, headers, timeout) {
        McpEndpointProbe::Open => Err(anyhow!("MCP 端点无需 OAuth（initialize 成功）")),
        McpEndpointProbe::NeedsOAuth { www_authenticate } => {
            discover_with_fallback(mcp_url, www_authenticate.as_deref(), timeout)
        }
        McpEndpointProbe::Failed { status, body } => Err(anyhow!(
            "MCP 端点响应异常（status={}）：{}",
            status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "网络错误".to_string()),
            body.chars().take(200).collect::<String>()
        )),
    }
}

/// PKCE（S256）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

/// 生成 PKCE verifier/challenge（与 `platform_auth` 同一算法：32 字节随机 → base64url）。
pub fn generate_pkce() -> Pkce {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let verifier = b64_url_encode(&bytes);
    let challenge = b64_url_encode(&Sha256::digest(verifier.as_bytes()));
    Pkce {
        verifier,
        challenge,
    }
}

/// 生成 OAuth `state`。
pub fn generate_state() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    b64_url_encode(&bytes)
}

/// 拼授权 URL。
pub fn build_authorize_url(
    server: &AuthorizationServerMetadata,
    client_id: &str,
    redirect_uri: &str,
    pkce: &Pkce,
    state: &str,
    scopes: &[String],
    resource: Option<&str>,
) -> String {
    let mut params: Vec<(&str, String)> = vec![
        ("response_type", "code".to_string()),
        ("client_id", client_id.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
        ("code_challenge", pkce.challenge.clone()),
        ("code_challenge_method", "S256".to_string()),
        ("state", state.to_string()),
    ];
    if !scopes.is_empty() {
        params.push(("scope", scopes.join(" ")));
    }
    if let Some(r) = resource {
        params.push(("resource", r.to_string()));
    }
    let query = params
        .iter()
        .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    if server.authorization_endpoint.contains('?') {
        format!("{}&{query}", server.authorization_endpoint)
    } else {
        format!("{}?{query}", server.authorization_endpoint)
    }
}

/// RFC 7591 动态客户端注册（公开客户端 + PKCE）。
///
/// 请求体按 `token_endpoint_auth_method`（由 [`negotiate_token_endpoint_auth_method`]
/// 依据服务器元数据选出）声明认证方式。若服务器返回 `client_secret`，
/// 换 token / 刷新时以 `client_secret_post` 一并带上。
pub fn register_client(
    registration_endpoint: &str,
    redirect_uris: &[String],
    client_name: &str,
    scopes: &[String],
    token_endpoint_auth_method: &str,
    timeout: Duration,
) -> Result<OAuthClient> {
    let mut body = serde_json::json!({
        "client_name": client_name,
        "redirect_uris": redirect_uris,
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": token_endpoint_auth_method,
    });
    if !scopes.is_empty() {
        body["scope"] = serde_json::Value::String(scopes.join(" "));
    }
    let resp = http_request(
        "POST",
        registration_endpoint,
        vec![("Accept".to_string(), "application/json".to_string())],
        Some(("application/json".to_string(), body.to_string())),
        timeout,
    )?;
    if resp.status != 200 && resp.status != 201 {
        return Err(anyhow!(
            "OAuth 动态客户端注册失败（{}）: {}",
            resp.status,
            resp.body.chars().take(300).collect::<String>()
        ));
    }
    let client: OAuthClient = serde_json::from_str(&resp.body).with_context(|| {
        format!(
            "解析动态客户端注册响应失败: {}",
            resp.body.chars().take(200).collect::<String>()
        )
    })?;
    if client.client_id.trim().is_empty() {
        return Err(anyhow!("动态客户端注册响应缺少 client_id"));
    }
    // 响应未回显认证方式时按请求声明的方式回填，供后续复用判断。
    let mut client = client;
    if client
        .token_endpoint_auth_method
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        client.token_endpoint_auth_method = Some(token_endpoint_auth_method.to_string());
    }
    Ok(client)
}

/// OAuth token（持久化到加密凭据文件的结构）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OAuthToken {
    pub access_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub scope: Option<String>,
    /// 绝对过期时间（unix 秒；由 `expires_in` 推出）。
    #[serde(default)]
    pub expires_at: Option<u64>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn form_encode(pairs: &[(&str, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn post_token_request(
    token_endpoint: &str,
    form: &[(&str, String)],
    timeout: Duration,
) -> Result<OAuthToken> {
    let resp = http_request(
        "POST",
        token_endpoint,
        vec![(
            "Accept".to_string(),
            "application/json".to_string(),
        )],
        Some((
            "application/x-www-form-urlencoded".to_string(),
            form_encode(form),
        )),
        timeout,
    )?;
    if resp.status != 200 {
        return Err(anyhow!(
            "OAuth token 端点返回 {}: {}",
            resp.status,
            resp.body.chars().take(300).collect::<String>()
        ));
    }
    let mut token: OAuthToken = serde_json::from_str(&resp.body)
        .with_context(|| format!("解析 token 响应失败: {}", resp.body.chars().take(200).collect::<String>()))?;
    if token.access_token.trim().is_empty() {
        return Err(anyhow!("token 响应缺少 access_token"));
    }
    if let Some(expires_in) = token.expires_in {
        token.expires_at = Some(now_secs().saturating_add(expires_in));
    }
    Ok(token)
}

/// 用授权码换 token（PKCE）。
///
/// `client_secret` 仅在动态注册返回了 secret 时传入（`client_secret_post`）。
#[allow(clippy::too_many_arguments)]
pub fn exchange_code(
    token_endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
    resource: Option<&str>,
    timeout: Duration,
) -> Result<OAuthToken> {
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "authorization_code".to_string()),
        ("code", code.to_string()),
        ("client_id", client_id.to_string()),
        ("code_verifier", code_verifier.to_string()),
        ("redirect_uri", redirect_uri.to_string()),
    ];
    if let Some(secret) = client_secret.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("client_secret", secret.to_string()));
    }
    if let Some(r) = resource {
        form.push(("resource", r.to_string()));
    }
    post_token_request(token_endpoint, &form, timeout)
}

/// 用 refresh_token 刷新 access_token（响应未带 refresh_token 时保留旧值）。
pub fn refresh_access_token(
    token_endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
    resource: Option<&str>,
    timeout: Duration,
) -> Result<OAuthToken> {
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.to_string()),
        ("client_id", client_id.to_string()),
    ];
    if let Some(secret) = client_secret.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("client_secret", secret.to_string()));
    }
    if let Some(r) = resource {
        form.push(("resource", r.to_string()));
    }
    let mut token = post_token_request(token_endpoint, &form, timeout)?;
    if token.refresh_token.is_none() {
        token.refresh_token = Some(refresh_token.to_string());
    }
    Ok(token)
}

/// RFC 7009 令牌撤销：POST 到授权服务器的 `revocation_endpoint`。
///
/// 客户端认证方式与 token 端点一致：动态注册返回了 `client_secret` 时以
/// `client_secret_post` 一并提交。成功状态码为 200 或 204。
pub fn revoke_token(
    revocation_endpoint: &str,
    client_id: &str,
    client_secret: Option<&str>,
    token: &str,
    token_type_hint: &str,
    timeout: Duration,
) -> Result<()> {
    let mut form: Vec<(&str, String)> = vec![
        ("token", token.to_string()),
        ("token_type_hint", token_type_hint.to_string()),
        ("client_id", client_id.to_string()),
    ];
    if let Some(secret) = client_secret.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("client_secret", secret.to_string()));
    }
    let resp = http_request(
        "POST",
        revocation_endpoint,
        vec![(
            "Accept".to_string(),
            "application/json".to_string(),
        )],
        Some((
            "application/x-www-form-urlencoded".to_string(),
            form_encode(&form),
        )),
        timeout,
    )?;
    if resp.status != 200 && resp.status != 204 {
        return Err(anyhow!(
            "OAuth 撤销端点返回 {}: {}",
            resp.status,
            resp.body.chars().take(300).collect::<String>()
        ));
    }
    Ok(())
}

/// token 是否已过期（预留 `skew_secs` 余量）。
pub fn token_is_expired(token: &OAuthToken, now: u64, skew_secs: u64) -> bool {
    match token.expires_at {
        Some(exp) => now.saturating_add(skew_secs) >= exp,
        None => false,
    }
}

/// 把 token 加密写入连接器凭据文件。
pub fn save_token(
    store: &ConnectorCredentialsStore,
    connector_id: &str,
    token: &OAuthToken,
) -> Result<()> {
    let value = serde_json::to_value(token).context("序列化 OAuth token 失败")?;
    store.save(connector_id, &value)
}

/// 读取连接器 OAuth token（不存在返回 `None`）。
pub fn load_token(
    store: &ConnectorCredentialsStore,
    connector_id: &str,
) -> Result<Option<OAuthToken>> {
    let Some(value) = store.load(connector_id)? else {
        return Ok(None);
    };
    parse_token_value(value)
}

/// 从凭据快照读取连接器 OAuth token（列表批量构建用，不重复读凭据文件）。
pub fn load_token_from_snapshot(
    snapshot: &crate::connectors::credentials::ConnectorCredentialsSnapshot,
    connector_id: &str,
) -> Result<Option<OAuthToken>> {
    let Some(value) = snapshot.load(connector_id)? else {
        return Ok(None);
    };
    parse_token_value(value)
}

fn parse_token_value(value: serde_json::Value) -> Result<Option<OAuthToken>> {
    let token: OAuthToken =
        serde_json::from_value(value).context("解析已存 OAuth token 失败")?;
    Ok(Some(token))
}

/// 等待 loopback 回调拿到授权码（复用 `platform_auth` 的 loopback 监听与 state 校验）。
///
/// 返回 `(code, redirect_uri)`；`redirect_uri` 即本次监听端口对应的回调地址，
/// 必须与授权 URL 里的 `redirect_uri` 一致。
pub async fn wait_for_loopback_code(
    expected_state: &str,
    timeout_secs: u64,
) -> Result<(String, String)> {
    let (listener, port) = crate::platform_auth::bind_loopback_listener()
        .await
        .map_err(|e| anyhow!("绑定 OAuth loopback 监听失败: {e:#}"))?;
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let cancel = tokio_util::sync::CancellationToken::new();
    let (code, _listener) = crate::platform_auth::wait_loopback_on_listener(
        listener,
        expected_state,
        timeout_secs,
        cancel,
    )
    .await
    .map_err(|e| anyhow!("等待 OAuth 回调失败: {e:#}"))?;
    Ok((code, redirect_uri))
}

/// 客户端信息在凭据文件里的 key（与 token 分开存）。
pub fn oauth_client_key(connector_id: &str) -> String {
    format!("oauth_client:{connector_id}")
}

/// 刷新元数据在凭据文件里的 key。
pub fn oauth_meta_key(connector_id: &str) -> String {
    format!("oauth_meta:{connector_id}")
}

/// 保存动态注册的客户端信息（加密写入 `.credentials.v3.json`）。
pub fn save_client(
    store: &ConnectorCredentialsStore,
    connector_id: &str,
    client: &OAuthClient,
) -> Result<()> {
    let value = serde_json::to_value(client).context("序列化 OAuth 客户端信息失败")?;
    store.save(&oauth_client_key(connector_id), &value)
}

/// 读取已保存的客户端信息。
pub fn load_client(
    store: &ConnectorCredentialsStore,
    connector_id: &str,
) -> Result<Option<OAuthClient>> {
    let Some(value) = store.load(&oauth_client_key(connector_id))? else {
        return Ok(None);
    };
    let client: OAuthClient =
        serde_json::from_value(value).context("解析已存 OAuth 客户端信息失败")?;
    Ok(Some(client))
}

/// 保存刷新 token 所需的授权服务器元数据。
pub fn save_meta(
    store: &ConnectorCredentialsStore,
    connector_id: &str,
    meta: &OAuthMeta,
) -> Result<()> {
    let value = serde_json::to_value(meta).context("序列化 OAuth 元数据失败")?;
    store.save(&oauth_meta_key(connector_id), &value)
}

/// 读取刷新 token 所需的授权服务器元数据。
pub fn load_meta(
    store: &ConnectorCredentialsStore,
    connector_id: &str,
) -> Result<Option<OAuthMeta>> {
    let Some(value) = store.load(&oauth_meta_key(connector_id))? else {
        return Ok(None);
    };
    let meta: OAuthMeta = serde_json::from_value(value).context("解析已存 OAuth 元数据失败")?;
    Ok(Some(meta))
}

/// token 过期判定提前量（秒）。
pub const TOKEN_EXPIRY_SKEW_SECS: u64 = 60;

/// 读取 token；已过期且有 `refresh_token` 时自动刷新并落盘。
///
/// 返回：
/// - `Ok(None)`：没有 token（非 OAuth 连接器或尚未授权）；
/// - `Ok(Some(token))`：未过期或刷新成功；
/// - `Err`：已过期但无法刷新（缺 refresh_token / 客户端信息 / 刷新失败）——
///   调用方应跳过装配，绝不发送过期 token。
pub fn ensure_fresh_token(
    store: &ConnectorCredentialsStore,
    connector_id: &str,
    timeout: Duration,
) -> Result<Option<OAuthToken>> {
    let Some(token) = load_token(store, connector_id)? else {
        return Ok(None);
    };
    if !token_is_expired(&token, now_secs(), TOKEN_EXPIRY_SKEW_SECS) {
        return Ok(Some(token));
    }
    let refresh_token = token
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("access_token 已过期且没有 refresh_token"))?;
    let client = load_client(store, connector_id)?
        .ok_or_else(|| anyhow!("access_token 已过期但缺少已注册客户端信息"))?;
    let meta = load_meta(store, connector_id)?
        .ok_or_else(|| anyhow!("access_token 已过期但缺少 token_endpoint 元数据"))?;
    let refreshed = refresh_access_token(
        &meta.token_endpoint,
        &client.client_id,
        client.client_secret.as_deref(),
        refresh_token,
        meta.resource.as_deref(),
        timeout,
    )?;
    save_token(store, connector_id, &refreshed)?;
    log::info!("connector {connector_id}: access_token 已刷新");
    Ok(Some(refreshed))
}

/// 发起授权流程的参数。
#[derive(Debug, Clone)]
pub struct ConnectorAuthorizeRequest<'a> {
    pub connector_id: &'a str,
    pub mcp_url: &'a str,
    /// 发现阶段附带的请求头（静态头 / 已解析的 headers）。
    pub headers: &'a HashMap<String, String>,
    /// 额外申请的 scope（为空时用资源元数据的 `scopes_supported`）。
    pub scopes: &'a [String],
    /// 资源标识（缺省用资源元数据的 `resource`，再退回 MCP 端点 URL）。
    pub resource: Option<&'a str>,
    pub client_name: &'a str,
    pub timeout: Duration,
    pub callback_timeout_secs: u64,
}

/// 返回给前端 / 调用方的授权启动信息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorAuthorizeStart {
    pub connector_id: String,
    pub authorize_url: String,
    pub state: String,
    /// 端点免 OAuth（`initialize` 直接成功）：后端已启用，前端无需打开授权 URL。
    #[serde(default)]
    pub no_auth: bool,
}

/// 已发起、等待浏览器回调的授权会话（交给 [`complete_authorization`] 收尾）。
pub struct PendingAuthorization {
    pub connector_id: String,
    pub authorize_url: String,
    pub state: String,
    pub redirect_uri: String,
    pkce: Pkce,
    discovery: OAuthDiscovery,
    client: OAuthClient,
    resource: Option<String>,
    timeout: Duration,
    callback_timeout_secs: u64,
    listener: tokio::net::TcpListener,
}

impl PendingAuthorization {
    /// 给调用方的启动信息（不含监听器 / PKCE 等内部状态）。
    pub fn start_info(&self) -> ConnectorAuthorizeStart {
        ConnectorAuthorizeStart {
            connector_id: self.connector_id.clone(),
            authorize_url: self.authorize_url.clone(),
            state: self.state.clone(),
            no_auth: false,
        }
    }
}

/// 已保存的客户端能否复用：`client_id` 非空、登记的 `redirect_uri` 与本次一致，
/// 且 token 端点认证方式与本次协商结果一致。
///
/// 旧凭据没有 `redirect_uri`（`None`）或认证方式不一致（例如旧版固定按 `none`
/// 注册的客户端，而服务器现在声明 `client_secret_post`）时不复用，重新注册一次。
fn reusable_client(
    stored: Option<OAuthClient>,
    redirect_uri: &str,
    token_endpoint_auth_method: &str,
) -> Option<OAuthClient> {
    stored.filter(|c| {
        !c.client_id.trim().is_empty()
            && c.redirect_uri.as_deref() == Some(redirect_uri)
            && c.token_endpoint_auth_method.as_deref() == Some(token_endpoint_auth_method)
    })
}

/// 授权第 1 步：401 发现 → 绑定 loopback → 复用/动态注册客户端 → 拼授权 URL。
///
/// 返回的 [`PendingAuthorization`] 持有 loopback 监听器，必须交给
/// [`complete_authorization`] 等待回调并换 token；丢弃则监听器随之关闭。
pub async fn start_authorization(
    req: &ConnectorAuthorizeRequest<'_>,
    store: &ConnectorCredentialsStore,
) -> Result<PendingAuthorization> {
    // 1) 401 发现（阻塞 HTTP 放到独立线程，避免占住 tokio worker）。
    let mcp_url = req.mcp_url.to_string();
    let headers = req.headers.clone();
    let timeout = req.timeout;
    let discovery = tokio::task::spawn_blocking(move || {
        discover_from_mcp_endpoint(&mcp_url, &headers, timeout)
    })
    .await
    .map_err(|e| anyhow!("OAuth 发现任务失败: {e}"))??;

    // 2) 先绑定 loopback 监听，拿到本次 redirect_uri。
    let (listener, port) = crate::platform_auth::bind_loopback_listener()
        .await
        .map_err(|e| anyhow!("绑定 OAuth loopback 监听失败: {e:#}"))?;
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    // 3) 复用已注册客户端；没有则按 RFC 7591 动态注册。
    let scopes: Vec<String> = if req.scopes.is_empty() {
        discovery.protected.scopes_supported.clone()
    } else {
        req.scopes.to_vec()
    };
    let stored_client = load_client(store, req.connector_id)?;
    let token_endpoint_auth_method = negotiate_token_endpoint_auth_method(&discovery.server);
    let client = match reusable_client(
        stored_client.clone(),
        &redirect_uri,
        token_endpoint_auth_method,
    ) {
        Some(c) => c,
        None => {
            if let Some(old) = &stored_client {
                if !old.client_id.trim().is_empty() {
                    log::info!(
                        "connector {}: 已存客户端不可复用（redirect_uri 已存 {:?} → 本次 {}；token 认证方式 已存 {:?} → 期望 {}），重新注册客户端",
                        req.connector_id,
                        old.redirect_uri,
                        redirect_uri,
                        old.token_endpoint_auth_method,
                        token_endpoint_auth_method
                    );
                }
            }
            let endpoint = discovery
                .server
                .registration_endpoint
                .clone()
                .ok_or_else(|| anyhow!("授权服务器未声明 registration_endpoint，无法动态注册客户端"))?;
            let redirect_uris = vec![redirect_uri.clone()];
            let client_name = req.client_name.to_string();
            let scopes_for_reg = scopes.clone();
            let auth_method = token_endpoint_auth_method.to_string();
            let timeout = req.timeout;
            let mut client = tokio::task::spawn_blocking(move || {
                register_client(
                    &endpoint,
                    &redirect_uris,
                    &client_name,
                    &scopes_for_reg,
                    &auth_method,
                    timeout,
                )
            })
            .await
            .map_err(|e| anyhow!("OAuth 动态客户端注册任务失败: {e}"))??;
            client.redirect_uri = Some(redirect_uri.clone());
            save_client(store, req.connector_id, &client)?;
            client
        }
    };

    let resource = req
        .resource
        .map(str::to_string)
        .or_else(|| discovery.protected.resource.clone())
        .or_else(|| Some(req.mcp_url.to_string()));
    save_meta(
        store,
        req.connector_id,
        &OAuthMeta {
            token_endpoint: discovery.server.token_endpoint.clone(),
            resource: resource.clone(),
            revocation_endpoint: discovery.server.revocation_endpoint.clone(),
        },
    )?;

    let pkce = generate_pkce();
    let state = generate_state();
    let authorize_url = build_authorize_url(
        &discovery.server,
        &client.client_id,
        &redirect_uri,
        &pkce,
        &state,
        &scopes,
        resource.as_deref(),
    );
    Ok(PendingAuthorization {
        connector_id: req.connector_id.to_string(),
        authorize_url,
        state,
        redirect_uri,
        pkce,
        discovery,
        client,
        resource,
        timeout: req.timeout,
        callback_timeout_secs: req.callback_timeout_secs,
        listener,
    })
}

/// 授权第 2 步：等待 loopback 回调 → 换 token → 加密保存。
pub async fn complete_authorization(
    pending: PendingAuthorization,
    store: &ConnectorCredentialsStore,
) -> Result<OAuthToken> {
    let cancel = tokio_util::sync::CancellationToken::new();
    let (code, _listener) = crate::platform_auth::wait_loopback_on_listener(
        pending.listener,
        &pending.state,
        pending.callback_timeout_secs,
        cancel,
    )
    .await
    .map_err(|e| anyhow!("等待 OAuth 回调失败: {e:#}"))?;
    let token_endpoint = pending.discovery.server.token_endpoint.clone();
    let client = pending.client.clone();
    let verifier = pending.pkce.verifier.clone();
    let redirect_uri = pending.redirect_uri.clone();
    let resource = pending.resource.clone();
    let timeout = pending.timeout;
    let token = tokio::task::spawn_blocking(move || {
        exchange_code(
            &token_endpoint,
            &client.client_id,
            client.client_secret.as_deref(),
            &code,
            &verifier,
            &redirect_uri,
            resource.as_deref(),
            timeout,
        )
    })
    .await
    .map_err(|e| anyhow!("OAuth 换 token 任务失败: {e}"))??;
    save_token(store, &pending.connector_id, &token)?;
    log::info!(
        "connector {}: OAuth 授权完成，token 已保存",
        pending.connector_id
    );
    Ok(token)
}

/// 一步到位的完整授权：发起 → 打开浏览器 → 等回调 → 换 token → 保存。
///
/// `open_browser` 由调用方注入（生产用 `platform_auth::open_url_in_browser`；
/// 测试可捕获 URL 或模拟浏览器回调）。
pub async fn authorize_connector<F>(
    req: &ConnectorAuthorizeRequest<'_>,
    store: &ConnectorCredentialsStore,
    open_browser: F,
) -> Result<OAuthToken>
where
    F: FnOnce(&str) -> Result<()>,
{
    let pending = start_authorization(req, store).await?;
    open_browser(&pending.authorize_url)?;
    complete_authorization(pending, store).await
}

/// 默认 HTTP 超时（供调用方复用）。
pub fn default_http_timeout() -> Duration {
    DEFAULT_HTTP_TIMEOUT
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::sync::{Arc, Mutex};

    /// 最小同步 HTTP mock 的响应：(status, headers, body)。
    type MockResponse = (u16, Vec<(String, String)>, String);
    /// mock 请求记录：(request_line, headers, body)。
    type MockSeen = Arc<Mutex<Vec<(String, String, String)>>>;
    /// mock handler：`(request_line, headers, body) -> response`。
    type MockHandler = Arc<dyn Fn(&str, &str, &str) -> MockResponse + Send + Sync>;

    /// 最小同步 HTTP mock：handler 返回 (status, headers, body)。
    fn spawn_mock(handler: MockHandler) -> (String, MockSeen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                // 先读到请求头结束。
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                }
                let header_end = buf
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(buf.len());
                let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let want_len = header_text
                    .split("\r\n")
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                // 再补读完整 body。
                while buf.len() < header_end + want_len {
                    let n = match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(_) => break,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                let mut lines = text.split("\r\n");
                let request_line = lines.next().unwrap_or_default().to_string();
                let mut content_length = 0usize;
                let mut headers = String::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                        headers.push_str(line);
                        headers.push('\n');
                    }
                }
                let body_start = text
                    .find("\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(text.len())
                    .min(text.len());
                let body: String = text[body_start..].chars().take(content_length).collect();
                let (status, hdrs, resp_body) = handler(&request_line, &headers, &body);
                let mut resp = format!("HTTP/1.1 {status} OK\r\n");
                for (k, v) in &hdrs {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                ));
                seen2.lock().unwrap().push((request_line, headers, body));
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(resp_body.as_bytes());
            }
        });
        (format!("http://{addr}"), seen)
    }

    #[test]
    fn parses_www_authenticate_resource_metadata() {
        assert_eq!(
            parse_resource_metadata_url(
                r#"Bearer realm="mcp", resource_metadata="https://auth.example.com/.well-known/oauth-protected-resource""#
            )
            .as_deref(),
            Some("https://auth.example.com/.well-known/oauth-protected-resource")
        );
        assert_eq!(
            parse_resource_metadata_url("Bearer resource_metadata=https://a.test/meta").as_deref(),
            Some("https://a.test/meta")
        );
        assert_eq!(parse_resource_metadata_url("Bearer realm=\"mcp\""), None);
    }

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let pkce = generate_pkce();
        assert!(pkce.verifier.len() >= 43);
        let expected = b64_url_encode(&Sha256::digest(pkce.verifier.as_bytes()));
        assert_eq!(pkce.challenge, expected);
        assert_ne!(generate_state(), generate_state());
        // 每次 PKCE 都不同。
        assert_ne!(generate_pkce().verifier, pkce.verifier);
    }

    #[test]
    fn authorize_url_contains_pkce_and_state() {
        let server = AuthorizationServerMetadata {
            authorization_endpoint: "https://auth.example.com/authorize".into(),
            token_endpoint: "https://auth.example.com/token".into(),
            ..Default::default()
        };
        let pkce = Pkce {
            verifier: "v".into(),
            challenge: "challenge-x".into(),
        };
        let url = build_authorize_url(
            &server,
            "pointer",
            "http://127.0.0.1:19427/callback",
            &pkce,
            "state-1",
            &["read".into(), "write".into()],
            Some("https://mcp.example.com"),
        );
        assert!(url.starts_with("https://auth.example.com/authorize?"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("code_challenge=challenge-x"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=state-1"));
        assert!(url.contains("scope=read%20write"));
        assert!(url.contains("resource=https%3A%2F%2Fmcp.example.com"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A19427%2Fcallback"));
    }

    #[test]
    fn discovers_from_401_through_metadata() {
        let base = Arc::new(Mutex::new(String::new()));
        let base2 = base.clone();
        let (url, seen) = spawn_mock(Arc::new(move |request_line, _headers, _body| {
            let base = base2.lock().unwrap().clone();
            if request_line.starts_with("POST /mcp") {
                (
                    401,
                    vec![(
                        "WWW-Authenticate".to_string(),
                        format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""),
                    )],
                    String::new(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-protected-resource") {
                (
                    200,
                    vec![("Content-Type".into(), "application/json".into())],
                    serde_json::json!({
                        "resource": format!("{base}/mcp"),
                        "authorization_servers": [base],
                        "scopes_supported": ["notes:read"]
                    })
                    .to_string(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-authorization-server") {
                (
                    200,
                    vec![("Content-Type".into(), "application/json".into())],
                    serde_json::json!({
                        "issuer": base,
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"),
                        "code_challenge_methods_supported": ["S256"]
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], "not found".to_string())
            }
        }));
        *base.lock().unwrap() = url.clone();
        let discovery = discover_from_mcp_endpoint(
            &format!("{url}/mcp"),
            &HashMap::new(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(discovery.protected.authorization_servers, vec![url.clone()]);
        assert_eq!(discovery.server.authorization_endpoint, format!("{url}/authorize"));
        assert_eq!(discovery.server.token_endpoint, format!("{url}/token"));
        assert_eq!(discovery.protected.scopes_supported, vec!["notes:read"]);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3, "initialize + resource metadata + auth server metadata");
    }

    #[test]
    fn discovers_via_openid_configuration_fallback() {
        let base = Arc::new(Mutex::new(String::new()));
        let base2 = base.clone();
        let (url, _seen) = spawn_mock(Arc::new(move |request_line, _headers, _body| {
            let base = base2.lock().unwrap().clone();
            if request_line.starts_with("GET /.well-known/oauth-protected-resource") {
                (
                    200,
                    vec![],
                    serde_json::json!({"authorization_servers":[base]}).to_string(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-authorization-server") {
                (404, vec![], "nope".into())
            } else if request_line.starts_with("GET /.well-known/openid-configuration") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token")
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        *base.lock().unwrap() = url.clone();
        let discovery = discover_from_resource_metadata_url(
            &format!("{url}/.well-known/oauth-protected-resource"),
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(discovery
            .auth_server_metadata_url
            .ends_with("/.well-known/openid-configuration"));
        assert_eq!(discovery.server.token_endpoint, format!("{url}/token"));
    }

    #[test]
    fn exchanges_and_refreshes_token_against_mock() {
        let (url, seen) = spawn_mock(Arc::new(|request_line, headers, body| {
            if request_line.starts_with("POST /token") {
                assert!(headers.to_ascii_lowercase().contains("application/x-www-form-urlencoded"));
                if body.contains("grant_type=authorization_code") {
                    (
                        200,
                        vec![],
                        serde_json::json!({
                            "access_token":"at-1",
                            "token_type":"Bearer",
                            "refresh_token":"rt-1",
                            "expires_in":3600,
                            "scope":"read"
                        })
                        .to_string(),
                    )
                } else if body.contains("grant_type=refresh_token") {
                    (
                        200,
                        vec![],
                        serde_json::json!({
                            "access_token":"at-2",
                            "token_type":"Bearer",
                            "expires_in":7200
                        })
                        .to_string(),
                    )
                } else {
                    (400, vec![], "bad grant".into())
                }
            } else {
                (404, vec![], String::new())
            }
        }));
        let endpoint = format!("{url}/token");
        let token = exchange_code(
            &endpoint,
            "pointer",
            None,
            "code-1",
            "verifier-1",
            "http://127.0.0.1:19427/callback",
            Some("https://mcp.example.com"),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(token.access_token, "at-1");
        assert_eq!(token.refresh_token.as_deref(), Some("rt-1"));
        assert!(token.expires_at.is_some());
        assert_eq!(token.scope.as_deref(), Some("read"));
        {
            let seen = seen.lock().unwrap();
            assert!(seen[0].2.contains("code_verifier=verifier-1"));
            assert!(seen[0].2.contains("code=code-1"));
            assert!(seen[0].2.contains("resource=https%3A%2F%2Fmcp.example.com"));
        }

        let refreshed = refresh_access_token(
            &endpoint,
            "pointer",
            None,
            "rt-1",
            Some("https://mcp.example.com"),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(refreshed.access_token, "at-2");
        // 响应未带 refresh_token → 保留旧值。
        assert_eq!(refreshed.refresh_token.as_deref(), Some("rt-1"));
        let seen = seen.lock().unwrap();
        assert!(seen[1].2.contains("grant_type=refresh_token"));
        assert!(seen[1].2.contains("refresh_token=rt-1"));
    }

    #[test]
    fn revokes_token_with_client_secret_post() {
        let (url, seen) = spawn_mock(Arc::new(|request_line, headers, _body| {
            if request_line.starts_with("POST /revoke") {
                assert!(headers.to_ascii_lowercase().contains("application/x-www-form-urlencoded"));
                (200, vec![], String::new())
            } else {
                (404, vec![], String::new())
            }
        }));
        let endpoint = format!("{url}/revoke");
        revoke_token(
            &endpoint,
            "tapd-client",
            Some("tapd-secret"),
            "rt-1",
            "refresh_token",
            Duration::from_secs(5),
        )
        .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let body = &seen[0].2;
        assert!(body.contains("token=rt-1"), "{body}");
        assert!(body.contains("token_type_hint=refresh_token"), "{body}");
        assert!(body.contains("client_id=tapd-client"), "{body}");
        assert!(body.contains("client_secret=tapd-secret"), "{body}");
    }

    #[test]
    fn token_roundtrip_through_encrypted_store() {
        let temp = tempfile::tempdir().unwrap();
        let store = ConnectorCredentialsStore::in_dir(temp.path().to_path_buf(), "alice");
        let token = OAuthToken {
            access_token: "at-secret".into(),
            token_type: Some("Bearer".into()),
            refresh_token: Some("rt-secret".into()),
            expires_in: Some(3600),
            scope: None,
            expires_at: Some(now_secs() + 3600),
        };
        save_token(&store, "getnote", &token).unwrap();
        let loaded = load_token(&store, "getnote").unwrap().unwrap();
        assert_eq!(loaded, token);
        assert!(load_token(&store, "other").unwrap().is_none());
        assert!(!token_is_expired(&token, now_secs(), 60));
        assert!(token_is_expired(&token, now_secs() + 3600, 60));
    }

    #[test]
    fn registers_client_dynamically_against_mock() {
        let (url, seen) = spawn_mock(Arc::new(|request_line, headers, body| {
            if request_line.starts_with("POST /register") {
                if body.contains("bad-client") {
                    return (400, vec![], r#"{"error":"invalid_client_metadata"}"#.into());
                }
                assert!(
                    headers.to_ascii_lowercase().contains("application/json"),
                    "注册请求需带 JSON Content-Type: {headers}"
                );
                (
                    201,
                    vec![("Content-Type".into(), "application/json".into())],
                    serde_json::json!({
                        "client_id": "dyn-client",
                        "client_secret": "dyn-secret",
                        "token_endpoint_auth_method": "client_secret_post"
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        let endpoint = format!("{url}/register");
        let redirects = vec!["http://127.0.0.1:19427/callback".to_string()];
        let client = register_client(
            &endpoint,
            &redirects,
            "Pointer",
            &["notes:read".to_string()],
            "none",
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(client.client_id, "dyn-client");
        assert_eq!(client.client_secret.as_deref(), Some("dyn-secret"));
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            let body = &seen[0].2;
            assert!(body.contains("\"redirect_uris\":[\"http://127.0.0.1:19427/callback\"]"), "{body}");
            assert!(body.contains("\"grant_types\":[\"authorization_code\",\"refresh_token\"]"), "{body}");
            assert!(body.contains("\"token_endpoint_auth_method\":\"none\""), "{body}");
            assert!(body.contains("\"scope\":\"notes:read\""), "{body}");
        }
        // 非 2xx 必须报错。
        let err = register_client(
            &endpoint,
            &redirects,
            "bad-client",
            &[],
            "none",
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("400"), "{err:#}");
    }

    #[test]
    fn reusable_client_requires_matching_redirect_uri() {
        let client = OAuthClient {
            client_id: "cid".into(),
            token_endpoint_auth_method: Some("none".into()),
            redirect_uri: Some("http://127.0.0.1:19427/callback".into()),
            ..Default::default()
        };
        assert_eq!(
            reusable_client(Some(client.clone()), "http://127.0.0.1:19427/callback", "none"),
            Some(client.clone())
        );
        // 端口变化 → redirect_uri 不一致 → 不复用。
        assert_eq!(
            reusable_client(Some(client.clone()), "http://127.0.0.1:19428/callback", "none"),
            None
        );
        // 旧凭据没有 redirect_uri → 不复用（重新注册一次）。
        let legacy = OAuthClient {
            client_id: "legacy".into(),
            token_endpoint_auth_method: Some("none".into()),
            ..Default::default()
        };
        assert_eq!(
            reusable_client(Some(legacy), "http://127.0.0.1:19427/callback", "none"),
            None
        );
        // 空 client_id 不复用。
        let empty = OAuthClient {
            client_id: "  ".into(),
            token_endpoint_auth_method: Some("none".into()),
            redirect_uri: Some("http://127.0.0.1:19427/callback".into()),
            ..Default::default()
        };
        assert_eq!(
            reusable_client(Some(empty), "http://127.0.0.1:19427/callback", "none"),
            None
        );
        assert_eq!(reusable_client(None, "http://127.0.0.1:19427/callback", "none"), None);
    }

    #[test]
    fn reusable_client_requires_matching_token_endpoint_auth_method() {
        // 旧版按 none 注册并保存的客户端，服务器现在要求 client_secret_post → 不复用。
        let legacy_none = OAuthClient {
            client_id: "cid".into(),
            token_endpoint_auth_method: Some("none".into()),
            redirect_uri: Some("http://127.0.0.1:19427/callback".into()),
            ..Default::default()
        };
        assert_eq!(
            reusable_client(
                Some(legacy_none),
                "http://127.0.0.1:19427/callback",
                "client_secret_post"
            ),
            None
        );
        // 旧凭据没有认证方式字段 → 不复用（重新注册一次）。
        let legacy_unknown = OAuthClient {
            client_id: "cid".into(),
            redirect_uri: Some("http://127.0.0.1:19427/callback".into()),
            ..Default::default()
        };
        assert_eq!(
            reusable_client(
                Some(legacy_unknown),
                "http://127.0.0.1:19427/callback",
                "none"
            ),
            None
        );
        // 认证方式一致 → 复用。
        let post = OAuthClient {
            client_id: "cid".into(),
            client_secret: Some("sec".into()),
            token_endpoint_auth_method: Some("client_secret_post".into()),
            redirect_uri: Some("http://127.0.0.1:19427/callback".into()),
        };
        assert_eq!(
            reusable_client(
                Some(post.clone()),
                "http://127.0.0.1:19427/callback",
                "client_secret_post"
            ),
            Some(post)
        );
    }

    #[test]
    fn negotiates_token_endpoint_auth_method_from_server_metadata() {
        let server = |methods: &[&str]| AuthorizationServerMetadata {
            token_endpoint_auth_methods_supported: methods
                .iter()
                .map(|m| m.to_string())
                .collect(),
            ..Default::default()
        };
        // 未声明 → none。
        assert_eq!(negotiate_token_endpoint_auth_method(&server(&[])), "none");
        // 声明包含 none → none。
        assert_eq!(
            negotiate_token_endpoint_auth_method(&server(&["none", "client_secret_post"])),
            "none"
        );
        // 仅声明 client_secret_post（如 TAPD）→ client_secret_post。
        assert_eq!(
            negotiate_token_endpoint_auth_method(&server(&["client_secret_post"])),
            "client_secret_post"
        );
        // 其他不支持的认证方式 → 仍按 none。
        assert_eq!(
            negotiate_token_endpoint_auth_method(&server(&["client_secret_basic"])),
            "none"
        );
    }

    #[test]
    fn registers_client_with_declared_client_secret_post_auth_method() {
        let (url, seen) = spawn_mock(Arc::new(|request_line, _headers, _body| {
            if request_line.starts_with("POST /register") {
                (
                    201,
                    vec![("Content-Type".into(), "application/json".into())],
                    serde_json::json!({
                        "client_id": "tapd-client",
                        "client_secret": "tapd-secret"
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        let endpoint = format!("{url}/register");
        let redirects = vec!["http://127.0.0.1:19427/callback".to_string()];
        let client = register_client(
            &endpoint,
            &redirects,
            "Pointer",
            &[],
            "client_secret_post",
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(client.client_id, "tapd-client");
        assert_eq!(client.client_secret.as_deref(), Some("tapd-secret"));
        // 响应未回显认证方式 → 回填请求声明的 client_secret_post。
        assert_eq!(
            client.token_endpoint_auth_method.as_deref(),
            Some("client_secret_post")
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let body = &seen[0].2;
        assert!(
            body.contains("\"token_endpoint_auth_method\":\"client_secret_post\""),
            "{body}"
        );
    }

    /// 从授权 URL 的 query 里取指定参数（已 URL 解码）。
    fn query_param(url: &str, name: &str) -> Option<String> {
        let query = url.split_once('?')?.1;
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k == name {
                return Some(
                    urlencoding::decode(v)
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| v.to_string()),
                );
            }
        }
        None
    }

    #[tokio::test]
    async fn full_authorization_flow_registers_authorizes_exchanges_and_refreshes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let base = Arc::new(Mutex::new(String::new()));
        let base2 = base.clone();
        let registers = Arc::new(AtomicUsize::new(0));
        let registers2 = registers.clone();
        let (url, _seen) = spawn_mock(Arc::new(move |request_line, _headers, body| {
            let base = base2.lock().unwrap().clone();
            if request_line.starts_with("POST /mcp") {
                (
                    401,
                    vec![(
                        "WWW-Authenticate".to_string(),
                        format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""),
                    )],
                    String::new(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-protected-resource") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "resource": format!("{base}/mcp"),
                        "authorization_servers": [base],
                        "scopes_supported": ["notes:read"]
                    })
                    .to_string(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-authorization-server") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "issuer": base,
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"),
                        "registration_endpoint": format!("{base}/register"),
                        "code_challenge_methods_supported": ["S256"]
                    })
                    .to_string(),
                )
            } else if request_line.starts_with("POST /register") {
                registers2.fetch_add(1, Ordering::SeqCst);
                (
                    201,
                    vec![],
                    serde_json::json!({
                        "client_id": "dyn-client",
                        "client_secret": "dyn-secret"
                    })
                    .to_string(),
                )
            } else if request_line.starts_with("POST /token") {
                if body.contains("grant_type=authorization_code") {
                    assert!(body.contains("client_id=dyn-client"), "{body}");
                    assert!(body.contains("client_secret=dyn-secret"), "{body}");
                    assert!(body.contains("code=auth-code-1"), "{body}");
                    assert!(body.contains("code_verifier="), "{body}");
                    assert!(body.contains("redirect_uri=http%3A%2F%2F127.0.0.1"), "{body}");
                    (
                        200,
                        vec![],
                        serde_json::json!({
                            "access_token": "at-1",
                            "token_type": "Bearer",
                            "refresh_token": "rt-1",
                            "expires_in": 3600
                        })
                        .to_string(),
                    )
                } else if body.contains("grant_type=refresh_token") {
                    assert!(body.contains("refresh_token=rt-1"), "{body}");
                    assert!(body.contains("client_secret=dyn-secret"), "{body}");
                    (
                        200,
                        vec![],
                        serde_json::json!({
                            "access_token": "at-2",
                            "token_type": "Bearer",
                            "expires_in": 3600
                        })
                        .to_string(),
                    )
                } else {
                    (400, vec![], "bad grant".into())
                }
            } else {
                (404, vec![], String::new())
            }
        }));
        *base.lock().unwrap() = url.clone();

        let temp = tempfile::tempdir().unwrap();
        let store = ConnectorCredentialsStore::in_dir(temp.path().to_path_buf(), "alice");
        let headers = HashMap::new();
        let mcp_url = format!("{url}/mcp");
        let req = ConnectorAuthorizeRequest {
            connector_id: "getnote",
            mcp_url: &mcp_url,
            headers: &headers,
            scopes: &[],
            resource: None,
            client_name: "Pointer",
            timeout: Duration::from_secs(5),
            callback_timeout_secs: 5,
        };

        // 模拟浏览器：从授权 URL 取 state / redirect_uri，回调 loopback。
        let token = authorize_connector(&req, &store, |authorize_url| {
            assert!(authorize_url.contains("client_id=dyn-client"), "{authorize_url}");
            assert!(authorize_url.contains("code_challenge_method=S256"), "{authorize_url}");
            assert!(authorize_url.contains("scope=notes%3Aread"), "{authorize_url}");
            let state = query_param(authorize_url, "state").expect("state");
            let redirect = query_param(authorize_url, "redirect_uri").expect("redirect_uri");
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                let hostport = redirect
                    .strip_prefix("http://")
                    .unwrap_or(&redirect)
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let mut stream = std::net::TcpStream::connect(&hostport).unwrap();
                let line = format!(
                    "GET /callback?code=auth-code-1&state={state} HTTP/1.1\r\nHost: {hostport}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(line.as_bytes()).unwrap();
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
            });
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(token.access_token, "at-1");
        assert_eq!(token.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(registers.load(Ordering::SeqCst), 1);

        // 凭据文件里同时有 token / client / meta。
        let saved = load_token(&store, "getnote").unwrap().unwrap();
        assert_eq!(saved.access_token, "at-1");
        let client = load_client(&store, "getnote").unwrap().unwrap();
        assert_eq!(client.client_id, "dyn-client");
        assert_eq!(client.client_secret.as_deref(), Some("dyn-secret"));
        let first_redirect = client.redirect_uri.clone().expect("应保存注册时的 redirect_uri");
        assert!(
            first_redirect.starts_with("http://127.0.0.1:") && first_redirect.ends_with("/callback"),
            "{first_redirect}"
        );
        let meta = load_meta(&store, "getnote").unwrap().unwrap();
        assert_eq!(meta.token_endpoint, format!("{url}/token"));
        assert_eq!(meta.resource.as_deref(), Some(format!("{url}/mcp").as_str()));

        // 再次发起授权：loopback 端口轮换导致 redirect_uri 变化 → 必须重新注册客户端
        // （端口极端情况下相同则复用，不重复注册）。
        let before = registers.load(Ordering::SeqCst);
        let pending = start_authorization(&req, &store).await.unwrap();
        let expected = if pending.redirect_uri == first_redirect {
            before
        } else {
            before + 1
        };
        assert_eq!(registers.load(Ordering::SeqCst), expected);
        assert!(pending.authorize_url.contains("client_id=dyn-client"));
        let saved_after = load_client(&store, "getnote").unwrap().unwrap();
        assert_eq!(
            saved_after.redirect_uri.as_deref(),
            Some(pending.redirect_uri.as_str())
        );
        let start_info = pending.start_info();
        assert_eq!(start_info.connector_id, "getnote");
        let json = serde_json::to_value(&start_info).unwrap();
        assert!(json.get("authorizeUrl").is_some(), "{json}");
        drop(pending);

        // 过期 token 自动刷新（刷新请求带 client_secret；保存新 token）。
        let mut expired = saved.clone();
        expired.expires_at = Some(now_secs().saturating_sub(10));
        save_token(&store, "getnote", &expired).unwrap();
        let refreshed = ensure_fresh_token(&store, "getnote", Duration::from_secs(5))
            .unwrap()
            .expect("应刷新成功");
        assert_eq!(refreshed.access_token, "at-2");
        assert_eq!(refreshed.refresh_token.as_deref(), Some("rt-1"));
        let reloaded = load_token(&store, "getnote").unwrap().unwrap();
        assert_eq!(reloaded.access_token, "at-2");
        assert!(reloaded.expires_at.unwrap() > now_secs());

        // 未过期 token 直接复用（不请求 token 端点）。
        let again = ensure_fresh_token(&store, "getnote", Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(again.access_token, "at-2");

        // 无 token → None；过期且无 refresh_token → 错误（不发送过期 token）。
        assert!(ensure_fresh_token(&store, "unknown", Duration::from_secs(5))
            .unwrap()
            .is_none());
        let no_refresh = OAuthToken {
            access_token: "old".into(),
            expires_at: Some(now_secs().saturating_sub(1)),
            ..Default::default()
        };
        save_token(&store, "no-refresh", &no_refresh).unwrap();
        let err = ensure_fresh_token(&store, "no-refresh", Duration::from_secs(5)).unwrap_err();
        assert!(format!("{err:#}").contains("refresh_token"), "{err:#}");
    }

    #[tokio::test]
    async fn tapd_like_server_registers_with_client_secret_post_and_replaces_old_none_client() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let base = Arc::new(Mutex::new(String::new()));
        let base2 = base.clone();
        let registers = Arc::new(AtomicUsize::new(0));
        let registers2 = registers.clone();
        let (url, _seen) = spawn_mock(Arc::new(move |request_line, _headers, body| {
            let base = base2.lock().unwrap().clone();
            if request_line.starts_with("POST /mcp") {
                (
                    401,
                    vec![(
                        "WWW-Authenticate".to_string(),
                        format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource\""),
                    )],
                    String::new(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-protected-resource") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "resource": format!("{base}/mcp"),
                        "authorization_servers": [base],
                    })
                    .to_string(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-authorization-server") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "issuer": base,
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"),
                        "registration_endpoint": format!("{base}/register"),
                        "code_challenge_methods_supported": ["S256"],
                        "token_endpoint_auth_methods_supported": ["client_secret_post"]
                    })
                    .to_string(),
                )
            } else if request_line.starts_with("POST /register") {
                registers2.fetch_add(1, Ordering::SeqCst);
                assert!(
                    body.contains("\"token_endpoint_auth_method\":\"client_secret_post\""),
                    "应按服务器声明以 client_secret_post 注册: {body}"
                );
                (
                    201,
                    vec![],
                    serde_json::json!({
                        "client_id": "tapd-client",
                        "client_secret": "tapd-secret"
                    })
                    .to_string(),
                )
            } else if request_line.starts_with("POST /token") {
                assert!(body.contains("client_id=tapd-client"), "{body}");
                assert!(body.contains("client_secret=tapd-secret"), "{body}");
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "access_token": "at-1",
                        "token_type": "Bearer",
                        "refresh_token": "rt-1",
                        "expires_in": 3600
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        *base.lock().unwrap() = url.clone();

        let temp = tempfile::tempdir().unwrap();
        let store = ConnectorCredentialsStore::in_dir(temp.path().to_path_buf(), "alice");
        // 旧版固定按 none 注册并保存的客户端。
        save_client(
            &store,
            "tapd",
            &OAuthClient {
                client_id: "old-none-client".into(),
                token_endpoint_auth_method: Some("none".into()),
                redirect_uri: Some("http://127.0.0.1:1/callback".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let headers = HashMap::new();
        let mcp_url = format!("{url}/mcp");
        let req = ConnectorAuthorizeRequest {
            connector_id: "tapd",
            mcp_url: &mcp_url,
            headers: &headers,
            scopes: &[],
            resource: None,
            client_name: "Pointer",
            timeout: Duration::from_secs(5),
            callback_timeout_secs: 5,
        };
        let token = authorize_connector(&req, &store, |authorize_url| {
            assert!(authorize_url.contains("client_id=tapd-client"), "{authorize_url}");
            let state = query_param(authorize_url, "state").expect("state");
            let redirect = query_param(authorize_url, "redirect_uri").expect("redirect_uri");
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                let hostport = redirect
                    .strip_prefix("http://")
                    .unwrap_or(&redirect)
                    .split('/')
                    .next()
                    .unwrap_or("")
                    .to_string();
                let mut stream = std::net::TcpStream::connect(&hostport).unwrap();
                let line = format!(
                    "GET /callback?code=auth-code-1&state={state} HTTP/1.1\r\nHost: {hostport}\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(line.as_bytes()).unwrap();
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
            });
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(token.access_token, "at-1");
        assert_eq!(registers.load(Ordering::SeqCst), 1);

        let client = load_client(&store, "tapd").unwrap().unwrap();
        assert_eq!(client.client_id, "tapd-client");
        assert_eq!(client.client_secret.as_deref(), Some("tapd-secret"));
        assert_eq!(
            client.token_endpoint_auth_method.as_deref(),
            Some("client_secret_post")
        );
    }

    #[test]
    fn parses_resource_metadata_uri_and_relative_value() {
        assert_eq!(
            parse_resource_metadata_url(
                r#"Bearer resource_metadata_uri="/.well-known/oauth-protected-resource/mcp""#
            )
            .as_deref(),
            Some("/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(
            parse_resource_metadata_url(
                r#"Bearer resource_metadata_uri="https://a.test/meta", scope="mcp""#
            )
            .as_deref(),
            Some("https://a.test/meta")
        );
    }

    #[test]
    fn discovers_with_relative_resource_metadata_and_path_aware_auth_metadata() {
        let base = Arc::new(Mutex::new(String::new()));
        let base2 = base.clone();
        let (url, _seen) = spawn_mock(Arc::new(move |request_line, _headers, _body| {
            let base = base2.lock().unwrap().clone();
            if request_line.starts_with("POST /mcp") {
                (
                    401,
                    vec![(
                        "WWW-Authenticate".to_string(),
                        r#"Bearer resource_metadata_uri="/meta""#.to_string(),
                    )],
                    String::new(),
                )
            } else if request_line.starts_with("GET /meta") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "resource": format!("{base}/mcp"),
                        "authorization_servers": [format!("{base}/tenant")]
                    })
                    .to_string(),
                )
            } else if request_line
                .starts_with("GET /.well-known/oauth-authorization-server/tenant")
            {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "issuer": format!("{base}/tenant"),
                        "authorization_endpoint": format!("{base}/tenant/authorize"),
                        "token_endpoint": format!("{base}/tenant/token")
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], "not found".to_string())
            }
        }));
        *base.lock().unwrap() = url.clone();
        let discovery = discover_from_mcp_endpoint(
            &format!("{url}/mcp"),
            &HashMap::new(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(discovery.resource_metadata_url, format!("{url}/meta"));
        assert_eq!(
            discovery.auth_server_metadata_url,
            format!("{url}/.well-known/oauth-authorization-server/tenant")
        );
        assert_eq!(
            discovery.server.token_endpoint,
            format!("{url}/tenant/token")
        );
    }

    #[test]
    fn discovers_default_well_known_when_www_authenticate_has_no_resource_metadata() {
        let base = Arc::new(Mutex::new(String::new()));
        let base2 = base.clone();
        let (url, _seen) = spawn_mock(Arc::new(move |request_line, _headers, _body| {
            let base = base2.lock().unwrap().clone();
            if request_line.starts_with("POST /mcp") {
                (
                    401,
                    vec![("WWW-Authenticate".to_string(), "Bearer".to_string())],
                    String::new(),
                )
            } else if request_line
                .starts_with("GET /.well-known/oauth-protected-resource/mcp")
            {
                (
                    200,
                    vec![],
                    serde_json::json!({"authorization_servers": [base]}).to_string(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-authorization-server") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token")
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        *base.lock().unwrap() = url.clone();
        let discovery = discover_from_mcp_endpoint(
            &format!("{url}/mcp"),
            &HashMap::new(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            discovery.resource_metadata_url,
            format!("{url}/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(discovery.server.authorization_endpoint, format!("{url}/authorize"));
    }

    #[test]
    fn discovers_when_resource_metadata_returns_auth_server_metadata() {
        let base = Arc::new(Mutex::new(String::new()));
        let base2 = base.clone();
        let (url, seen) = spawn_mock(Arc::new(move |request_line, _headers, _body| {
            let base = base2.lock().unwrap().clone();
            if request_line.starts_with("POST /mcp") {
                (
                    401,
                    vec![(
                        "WWW-Authenticate".to_string(),
                        format!(
                            "Bearer resource_metadata=\"{base}/.well-known/oauth-authorization-server\""
                        ),
                    )],
                    String::new(),
                )
            } else if request_line.starts_with("GET /.well-known/oauth-authorization-server") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "authorization_endpoint": format!("{base}/authorize"),
                        "token_endpoint": format!("{base}/token"),
                        "registration_endpoint": format!("{base}/register")
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        *base.lock().unwrap() = url.clone();
        let discovery = discover_from_mcp_endpoint(
            &format!("{url}/mcp"),
            &HashMap::new(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            discovery.resource_metadata_url,
            format!("{url}/.well-known/oauth-authorization-server")
        );
        assert_eq!(discovery.auth_server_metadata_url, discovery.resource_metadata_url);
        assert_eq!(
            discovery.server.registration_endpoint.as_deref(),
            Some(format!("{url}/register").as_str())
        );
        assert_eq!(seen.lock().unwrap().len(), 2, "initialize + 元数据");
    }

    #[test]
    fn probe_detects_open_endpoint() {
        let (url, _seen) = spawn_mock(Arc::new(|request_line, _headers, _body| {
            if request_line.starts_with("POST /mcp") {
                (
                    200,
                    vec![],
                    serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": {"protocolVersion": "2024-11-05"}
                    })
                    .to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        let probe = probe_mcp_endpoint(
            &format!("{url}/mcp"),
            &HashMap::new(),
            Duration::from_secs(5),
        );
        assert!(matches!(probe, McpEndpointProbe::Open), "unexpected: {probe:?}");
        let err = discover_from_mcp_endpoint(
            &format!("{url}/mcp"),
            &HashMap::new(),
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.to_string().contains("无需 OAuth"), "{err:#}");
    }

    #[test]
    fn probe_falls_back_to_sse_get_on_405() {
        let (url, _seen) = spawn_mock(Arc::new(|request_line, headers, _body| {
            if request_line.starts_with("POST /sse") {
                (405, vec![], "method not allowed".to_string())
            } else if request_line.starts_with("GET /sse") {
                assert!(
                    headers.to_ascii_lowercase().contains("accept: text/event-stream"),
                    "headers={headers}"
                );
                (
                    401,
                    vec![(
                        "WWW-Authenticate".to_string(),
                        "Bearer resource_metadata=\"https://a.test/meta\"".to_string(),
                    )],
                    String::new(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        let probe = probe_mcp_endpoint(
            &format!("{url}/sse"),
            &HashMap::new(),
            Duration::from_secs(5),
        );
        match probe {
            McpEndpointProbe::NeedsOAuth { www_authenticate } => {
                assert_eq!(
                    www_authenticate.as_deref(),
                    Some("Bearer resource_metadata=\"https://a.test/meta\"")
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn probe_treats_open_sse_stream_as_open() {
        let (url, _seen) = spawn_mock(Arc::new(|request_line, _headers, _body| {
            if request_line.starts_with("POST /sse") {
                (405, vec![], "method not allowed".to_string())
            } else if request_line.starts_with("GET /sse") {
                (
                    200,
                    vec![("Content-Type".to_string(), "text/event-stream".to_string())],
                    "event: endpoint\ndata: /message?sessionId=abc\n\n".to_string(),
                )
            } else {
                (404, vec![], String::new())
            }
        }));
        let probe = probe_mcp_endpoint(
            &format!("{url}/sse"),
            &HashMap::new(),
            Duration::from_secs(5),
        );
        assert!(matches!(probe, McpEndpointProbe::Open), "unexpected: {probe:?}");
    }
}
