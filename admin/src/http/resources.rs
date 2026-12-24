//! 资源管理 API：CRUD + 授权 + 密钥查看。

use axum::Extension;
use axum::extract::{Path, Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::audit::{self, AuditInput};
use crate::crypto::{decrypt_secret, encrypt_secret, EncryptedSecret};
use crate::grants::{self, Principal};
use crate::http::auth::AdminAuth;
use crate::http::error::{ApiError, ApiResult};
use crate::resources::{self, Resource};
use crate::state::Shared;

/// 每类资源对应哪三个权限（读 / 写 / 删）。
fn perms_for(kind: &str) -> (&'static str, &'static str, &'static str) {
    match kind {
        resources::KIND_PROVIDER => ("provider:read", "provider:write", "provider:delete"),
        resources::KIND_MODEL | resources::KIND_TIER_PROFILE => {
            ("model:read", "model:write", "model:delete")
        }
        resources::KIND_SKILL => ("skill:read", "skill:write", "skill:delete"),
        resources::KIND_PLUGIN => ("plugin:read", "plugin:write", "plugin:delete"),
        resources::KIND_CONNECTOR => ("connector:read", "connector:write", "connector:delete"),
        resources::KIND_MCP => ("mcp:read", "mcp:write", "mcp:write"),
        _ => ("system:read", "system:read", "system:read"),
    }
}

/// 密钥脱敏：留头 3 位和尾 4 位，中间打码。
///
/// 明文只在 `reveal_secret` 里出（`provider:reveal` 权限 + 审计）；
/// 这里是给编辑界面「看得出配了什么、但看不到全部」用的。
pub fn mask_secret(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    // 尾部 4 位始终露出：这是管理员辨认「是哪把密钥」的唯一依据。
    // 长度够就再露开头 3 位（`sk-` 这类前缀一眼能认出来）。
    if chars.len() <= 4 {
        return "••••••••".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    if chars.len() >= 16 {
        let head: String = chars[..3].iter().collect();
        format!("{head}••••{tail}")
    } else {
        format!("••••{tail}")
    }
}

fn secret_mask(resource: &Resource) -> Option<String> {
    let enc = EncryptedSecret::from_stored(resource.secret_enc.as_deref()?).ok()?;
    let plain = decrypt_secret(&enc).ok()?;
    Some(mask_secret(&plain))
}

fn view(resource: &Resource) -> Value {
    let payload: Value =
        serde_json::from_str(&resource.payload_json).unwrap_or(serde_json::Value::Null);
    json!({
        "id": resource.id,
        "kind": resource.kind,
        "slug": resource.slug,
        "name": resource.name,
        "description": resource.description,
        "parentId": resource.parent_id,
        "enabled": resource.enabled,
        "payload": payload,
        "hasSecret": resource.has_secret,
        // 脱敏值，给编辑界面回显用；明文仍只在 reveal 接口
        "secretMask": secret_mask(resource),
        "activation": resource.activation,
        // 通用 scope（技能 / 连接器）；`library` 是技能旧字段的兼容别名。
        "scope": resource.scope,
        "library": resource.scope,
        "createdAt": resource.created_at,
        "updatedAt": resource.updated_at,
    })
}

async fn load(state: &Shared, id: &str) -> ApiResult<Resource> {
    resources::get(&state.store, id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("资源不存在：{id}")))
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub kind: Option<String>,
}

pub async fn list_resources(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Value>> {

    let kinds: Vec<&str> = match query.kind.as_deref().filter(|k| !k.is_empty()) {
        Some(kind) => {
            if !resources::is_known_kind(kind) {
                return Err(ApiError::BadRequest(format!("未知资源类型：{kind}")));
            }
            auth.require(perms_for(kind).0)?;
            vec![kind]
        }
        None => resources::KNOWN_KINDS
            .iter()
            .copied()
            .filter(|k| auth.has(perms_for(k).0))
            .collect(),
    };

    // 一个请求一条连接：翻多个 kind 时不重复 acquire（`?kind=` 只有一次，
    // 不带 kind 时最多 6 次——正好是日志里 `queries=` 的来源）。
    let backend = state.store.backend();
    let tenant_id = state.config.tenant_id.clone();
    let kinds: Vec<String> = kinds.into_iter().map(str::to_string).collect();
    let items: Vec<Value> = state
        .store
        .with_conn(move |conn| {
            Box::pin(async move {
                let mut items: Vec<Value> = Vec::new();
                for kind in &kinds {
                    for resource in
                        resources::list_conn(backend, &mut *conn, &tenant_id, Some(kind.as_str()))
                            .await?
                    {
                        items.push(view(&resource));
                    }
                }
                Ok(items)
            })
        })
        .await?;
    Ok(Json(json!({ "items": items, "total": items.len() })))
}

pub async fn get_resource(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let resource = load(&state, &id).await?;
    auth.require(perms_for(&resource.kind).0)?;
    Ok(Json(view(&resource)))
}

#[derive(Debug, Deserialize)]
pub struct CreateBody {
    pub kind: String,
    pub slug: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "parentId", alias = "parent_id")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    /// `optional`（默认）/ `default_on`：下发后客户端是否默认启用。
    #[serde(default)]
    pub activation: Option<String>,
    /// 资源 scope：`user` / `org`（技能默认 user，连接器默认 org）。
    #[serde(default)]
    pub scope: Option<String>,
    /// 技能的兼容别名（等同 `scope`）。
    #[serde(default)]
    pub library: Option<String>,
}

pub async fn create_resource(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Json(body): Json<CreateBody>,
) -> ApiResult<Json<Value>> {
    auth.require(perms_for(&body.kind).1)?;

    let payload_json = match body.payload.as_ref() {
        Some(value) => serde_json::to_string(value).map_err(ApiError::internal)?,
        None => "{}".to_string(),
    };
    // 模型的能力四项必须显式声明（客户端只查表、不做启发）；种子数据不走这里。
    if body.kind == resources::KIND_MODEL {
        resources::validate_model_capabilities(&payload_json)
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    let encrypted = match body.secret.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(secret) => Some(encrypt_secret(secret).map_err(ApiError::internal)?),
        None => None,
    };
    let scope = resources::resolve_scope_input(
        &body.kind,
        body.scope.as_deref(),
        body.library.as_deref(),
    )
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let resource = resources::create(
        &state.store,
        &state.config.tenant_id,
        &body.kind,
        &body.slug,
        &body.name,
        &body.description,
        body.parent_id.as_deref(),
        &payload_json,
        encrypted.as_ref(),
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    if body.enabled {
        resources::set_enabled(&state.store, &resource.id, true).await?;
    }
    if let Some(activation) = body.activation.as_deref() {
        resources::set_activation(&state.store, &resource.id, activation)
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    if let Some(scope) = scope {
        resources::set_scope(&state.store, &resource.id, &scope)
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "resource.create",
            target_type: &resource.kind,
            target_id: &resource.id,
            before_json: None,
            after_json: Some(&payload_json),
        },
    )
    .await?;

    let resource = load(&state, &resource.id).await?;
    Ok(Json(view(&resource)))
}

#[derive(Debug, Deserialize)]
pub struct UpdateBody {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
    /// 传了就轮换；传空字符串等于清除。
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// `optional` / `default_on`。
    #[serde(default)]
    pub activation: Option<String>,
    /// 资源 scope：`org` / `user`（技能与连接器）。
    #[serde(default)]
    pub scope: Option<String>,
    /// 技能的兼容别名（等同 `scope`）。
    #[serde(default)]
    pub library: Option<String>,
}

pub async fn update_resource(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
    Json(body): Json<UpdateBody>,
) -> ApiResult<Json<Value>> {
    let existing = load(&state, &id).await?;
    auth.require(perms_for(&existing.kind).1)?;

    let payload_json = match body.payload.as_ref() {
        Some(value) => serde_json::to_string(value).map_err(ApiError::internal)?,
        None => existing.payload_json.clone(),
    };
    let name = body.name.clone().unwrap_or_else(|| existing.name.clone());
    let description = body
        .description
        .clone()
        .unwrap_or_else(|| existing.description.clone());

    resources::update_meta(&state.store, &id, &name, &description, &payload_json).await?;

    if let Some(secret) = body.secret.as_deref() {
        let encrypted = if secret.trim().is_empty() {
            None
        } else {
            Some(encrypt_secret(secret).map_err(ApiError::internal)?)
        };
        resources::set_secret(&state.store, &id, encrypted.as_ref()).await?;
    }
    if let Some(enabled) = body.enabled {
        resources::set_enabled(&state.store, &id, enabled).await?;
    }
    if let Some(activation) = body.activation.as_deref() {
        resources::set_activation(&state.store, &id, activation)
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    if let Some(scope) = resources::resolve_scope_input(
        &existing.kind,
        body.scope.as_deref(),
        body.library.as_deref(),
    )
    .map_err(|e| ApiError::BadRequest(e.to_string()))?
    {
        resources::set_scope(&state.store, &id, &scope)
            .await
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "resource.update",
            target_type: &existing.kind,
            target_id: &id,
            before_json: Some(&existing.payload_json),
            after_json: Some(&payload_json),
        },
    )
    .await?;

    let updated = load(&state, &id).await?;
    Ok(Json(view(&updated)))
}

pub async fn delete_resource(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let existing = load(&state, &id).await?;
    auth.require(perms_for(&existing.kind).2)?;

    resources::delete(&state.store, &id).await?;

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "resource.delete",
            target_type: &existing.kind,
            target_id: &id,
            before_json: Some(&existing.payload_json),
            after_json: None,
        },
    )
    .await?;

    Ok(Json(json!({ "ok": true })))
}

pub async fn get_grants(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let resource = load(&state, &id).await?;
    auth.require(perms_for(&resource.kind).0)?;

    let list = grants::grants(&state.store, &id).await?;
    let items: Vec<Value> = list
        .iter()
        .map(|p| match p {
            Principal::All => json!({ "type": "all", "id": "" }),
            Principal::Role(role_id) => json!({ "type": "role", "id": role_id }),
            Principal::User(user_id) => json!({ "type": "user", "id": user_id }),
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct GrantItem {
    #[serde(rename = "type")]
    pub principal_type: String,
    #[serde(default)]
    pub id: String,
}

#[derive(Debug, Deserialize)]
pub struct GrantsBody {
    #[serde(default)]
    pub items: Vec<GrantItem>,
}

pub async fn replace_grants(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
    Json(body): Json<GrantsBody>,
) -> ApiResult<Json<Value>> {
    let resource = load(&state, &id).await?;
    auth.require(perms_for(&resource.kind).1)?;

    let mut principals = Vec::with_capacity(body.items.len());
    for item in &body.items {
        principals.push(
            Principal::parse(&item.principal_type, &item.id)
                .map_err(|e| ApiError::BadRequest(e.to_string()))?,
        );
    }

    grants::replace_grants(&state.store, &id, &principals)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "resource.grants",
            target_type: &resource.kind,
            target_id: &id,
            before_json: None,
            after_json: Some(&serde_json::to_string(&body.items).unwrap_or_default()),
        },
    )
    .await?;

    Ok(Json(json!({ "ok": true })))
}

/// 测试连接：拿 baseUrl + key 探一次 `{baseUrl}/models`。
///
/// 只回答「能不能连、看到几个模型」，不落库、不写密钥。
/// 失败也走 200 + `ok:false`，让前端把原因显示在表单里，而不是弹一个 500。
#[derive(Debug, Deserialize)]
pub struct TestProviderBody {
    #[serde(rename = "baseUrl", alias = "base_url")]
    pub base_url: String,
    #[serde(default, rename = "apiKey", alias = "api_key")]
    pub api_key: String,
}

pub async fn test_provider(
    Json(body): Json<TestProviderBody>,
) -> ApiResult<Json<Value>> {
    let raw = body.base_url.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(raw)
        .map_err(|_| ApiError::BadRequest("baseUrl 不是合法 URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::BadRequest("baseUrl 只支持 http/https".into()));
    }
    // 云元数据地址是 SSRF 的经典跳板，管理端不该被当成跳板用。
    if parsed.host_str() == Some("169.254.169.254") {
        return Err(ApiError::BadRequest("不允许探测云元数据地址".into()));
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(ApiError::internal)?;
    let mut req = client.get(format!("{raw}/models"));
    if !body.api_key.trim().is_empty() {
        req = req.bearer_auth(body.api_key.trim());
    }

    let out = match req.send().await {
        Ok(resp) => {
            let status = resp.status();
            if !status.is_success() {
                json!({"ok": false, "message": format!("服务商返回 HTTP {status}")})
            } else {
                let text = resp.text().await.unwrap_or_default();
                // 顺手把模型清单带回去：新建服务商时直接勾选要启用的模型，
                // 省掉「先建服务商、再逐个手敲模型 slug」这一步。
                let models: Vec<String> = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| {
                        v.get("data").and_then(|d| d.as_array()).map(|arr| {
                            arr.iter()
                                .filter_map(|m| m.get("id").and_then(|i| i.as_str()))
                                .map(|s| s.to_string())
                                .collect::<Vec<_>>()
                        })
                    })
                    .unwrap_or_default();
                json!({"ok": true, "modelCount": models.len(), "models": models})
            }
        }
        Err(err) => {
            let msg = if err.is_timeout() {
                "连接超时（8 秒）".to_string()
            } else if err.is_connect() {
                "连不上：域名解析失败或网络不通".to_string()
            } else {
                format!("连接失败：{err}")
            };
            json!({"ok": false, "message": msg})
        }
    };
    Ok(Json(out))
}

/// 查看明文密钥：单独一个权限（`provider:reveal`），并且每次都进审计。
pub async fn reveal_secret(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {

    let resource = load(&state, &id).await?;
    let Some(encrypted) = resources::secret(&state.store, &id).await? else {
        return Err(ApiError::NotFound("该资源没有配置密钥".to_string()));
    };
    let plain = decrypt_secret(&encrypted).map_err(ApiError::internal)?;

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "resource.reveal",
            target_type: &resource.kind,
            target_id: &id,
            before_json: None,
            after_json: None,
        },
    )
    .await?;

    Ok(Json(json!({ "secret": plain })))
}

// ---- 技能包版本 ----

fn version_view(v: &crate::versions::SkillVersion) -> Value {
    json!({
        "id": v.id,
        "version": v.version,
        "hash": v.dir_hash,
        "sizeBytes": v.size_bytes,
        "uploadedBy": v.uploaded_by,
        "createdAt": v.created_at,
        "isCurrent": v.is_current,
    })
}

/// 版本类操作按资源类型落到不同权限域（技能 / 插件 / 连接器），并返回资源（审计用真实 kind）。
async fn version_perms(
    state: &Shared,
    auth: &AdminAuth,
    resource_id: &str,
    action: &str,
) -> ApiResult<Resource> {
    let resource = load(state, resource_id).await?;
    let domain = match resource.kind.as_str() {
        resources::KIND_PLUGIN => "plugin",
        resources::KIND_CONNECTOR => "connector",
        _ => "skill",
    };
    auth.require(&format!("{domain}:{action}"))?;
    Ok(resource)
}

pub async fn list_versions(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    version_perms(&state, &auth, &id, "read").await?;
    let items: Vec<Value> = crate::versions::list_versions(&state.store, &id)
        .await?
        .iter()
        .map(version_view)
        .collect();
    Ok(Json(json!({ "items": items, "total": items.len() })))
}

#[derive(Debug, Default, Deserialize)]
pub struct VersionQuery {
    /// 缺省 / 空白时自动取下一个 patch 版本。
    #[serde(default)]
    pub version: String,
}

/// 上传 zip：请求体就是原始字节，版本号走查询串（不传则自动 +1 patch）。
pub async fn upload_version(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path(id): Path<String>,
    Query(query): Query<VersionQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let resource = version_perms(&state, &auth, &id, "write").await?;

    let version = if query.version.trim().is_empty() {
        let existing = crate::versions::list_versions(&state.store, &id).await?;
        let names: Vec<String> = existing.into_iter().map(|v| v.version).collect();
        crate::versions::next_patch_version(&names)
    } else {
        query.version.trim().to_string()
    };

    let version = crate::versions::add_version(
        &state.store,
        &state.config.data_dir,
        &id,
        &version,
        &body,
        Some(&auth.user.id),
    )
    .await
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: &format!("{}.version.upload", resource.kind),
            target_type: &resource.kind,
            target_id: &id,
            before_json: None,
            after_json: Some(&format!(
                r#"{{"version":"{}","hash":"{}","size":{}}}"#,
                version.version, version.dir_hash, version.size_bytes
            )),
        },
    )
    .await?;

    Ok(Json(version_view(&version)))
}

pub async fn publish_version(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path((id, version_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let resource = version_perms(&state, &auth, &id, "publish").await?;

    crate::versions::publish(&state.store, &id, &version_id)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: &format!("{}.version.publish", resource.kind),
            target_type: &resource.kind,
            target_id: &id,
            before_json: None,
            after_json: Some(&format!(r#"{{"versionId":"{version_id}"}}"#)),
        },
    )
    .await?;

    Ok(Json(json!({ "ok": true })))
}

pub async fn delete_version(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Path((_id, version_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let resource = version_perms(&state, &auth, &_id, "write").await?;

    let removed = crate::versions::delete_version(&state.store, &state.config.data_dir, &version_id)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    if !removed {
        return Err(ApiError::NotFound("版本不存在".to_string()));
    }

    audit::record(
        &state.store,
        &state.config.tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: &format!("{}.version.delete", resource.kind),
            target_type: &resource.kind,
            target_id: &version_id,
            before_json: None,
            after_json: None,
        },
    )
    .await?;

    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::mask_secret;

    #[test]
    fn mask_secret_keeps_edges_only() {
        assert_eq!(mask_secret("sk-acceptance-demo"), "sk-••••demo");
        // 短密钥全打码：露头露尾反而更好猜
        // 短密钥也要露出尾部，否则看不出是哪把
        assert_eq!(mask_secret("sk-1234567890"), "••••7890");
        assert_eq!(mask_secret("abcd"), "••••••••");
        assert_eq!(mask_secret("sk-12345678901"), "••••8901");
        // 满 16 位开始露前缀
        assert_eq!(mask_secret("sk-1234567890123"), "sk-••••0123");
        assert_eq!(mask_secret("sk-123456789012345"), "sk-••••2345");
        assert_eq!(mask_secret(""), "••••••••");
    }

    #[test]
    fn mask_secret_never_returns_plaintext() {
        let secret = "sk-live-abcdefghijklmnop";
        let masked = mask_secret(secret);
        assert!(!masked.contains("abcdefghij"));
        assert!(masked.len() < secret.len());
    }

    /// 插件版本审计必须落到 plugin 域，不能沿用 skill 的写死值。
    #[tokio::test]
    async fn plugin_version_audit_uses_real_kind() {
        use super::*;
        use crate::audit;
        use crate::config::AdminConfig;
        use crate::db::AdminStore;
        use crate::resources as res_store;
        use crate::schema::DEFAULT_TENANT;
        use crate::state::AppState;
        use crate::users;
        use crate::versions;
        use axum::extract::{Path, Query, State};
        use axum::Extension;
        use std::collections::HashSet;

        let store = AdminStore::connect_in_memory().await.expect("store");
        let mut config = AdminConfig::default();
        config.data_dir = versions::temp_data_dir("plugin-audit");
        let state = AppState::new(store, config);
        let user = users::create(
            &state.store,
            DEFAULT_TENANT,
            "plugin-admin",
            "插件管理员",
            "pw-123456",
        )
        .await
        .expect("user");
        let resource = res_store::create(
            &state.store,
            DEFAULT_TENANT,
            res_store::KIND_PLUGIN,
            "demo",
            "示例",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("resource");
        let auth = AdminAuth {
            user,
            permissions: ["plugin:write", "plugin:publish"]
                .iter()
                .map(|p| (*p).to_string())
                .collect::<HashSet<_>>(),
            roles: vec![],
            via_token: None,
        };
        let zip = versions::build_zip_with_entries(&[(
            "pointer-plugin.toml",
            "[plugin]\nid = \"com.example.demo\"\nname = \"示例\"\nversion = \"1.0.0\"\n",
        )]);

        let uploaded = upload_version(
            State(state.clone()),
            Extension(auth.clone()),
            Path(resource.id.clone()),
            Query(VersionQuery {
                version: "1.0.0".to_string(),
            }),
            axum::body::Bytes::from(zip),
        )
        .await
        .expect("upload");
        let version_id = uploaded.0["id"].as_str().expect("id").to_string();

        let _ = publish_version(
            State(state.clone()),
            Extension(auth.clone()),
            Path((resource.id.clone(), version_id.clone())),
        )
        .await
        .expect("publish");

        let entries = audit::list(&state.store, DEFAULT_TENANT, 10)
            .await
            .expect("audit");
        assert_eq!(entries[0].action, "plugin.version.publish");
        assert_eq!(entries[0].target_type, "plugin");
        assert_eq!(entries[1].action, "plugin.version.upload");
        assert_eq!(entries[1].target_type, "plugin");

        // 再传一个未发布版本用于删除（当前发布版本不允许删除）。
        let zip2 = versions::build_zip_with_entries(&[(
            "pointer-plugin.toml",
            "[plugin]\nid = \"com.example.demo\"\nname = \"示例\"\nversion = \"1.0.1\"\n",
        )]);
        let uploaded2 = upload_version(
            State(state.clone()),
            Extension(auth.clone()),
            Path(resource.id.clone()),
            Query(VersionQuery {
                version: "1.0.1".to_string(),
            }),
            axum::body::Bytes::from(zip2),
        )
        .await
        .expect("upload 2");
        let version_id2 = uploaded2.0["id"].as_str().expect("id").to_string();

        let _ = delete_version(
            State(state.clone()),
            Extension(auth),
            Path((resource.id.clone(), version_id2)),
        )
        .await
        .expect("delete");
        let entries = audit::list(&state.store, DEFAULT_TENANT, 10)
            .await
            .expect("audit");
        assert_eq!(entries[0].action, "plugin.version.delete");
        assert_eq!(entries[0].target_type, "plugin");
    }

    /// 不传版本号上传：新资源从 1.0.0 起，之后自动 +1 patch。
    #[tokio::test]
    async fn upload_version_without_version_auto_bumps_patch() {
        use super::*;
        use crate::config::AdminConfig;
        use crate::db::AdminStore;
        use crate::resources as res_store;
        use crate::schema::DEFAULT_TENANT;
        use crate::state::AppState;
        use crate::users;
        use crate::versions;
        use axum::extract::{Path, Query, State};
        use axum::Extension;
        use std::collections::HashSet;

        let store = AdminStore::connect_in_memory().await.expect("store");
        let mut config = AdminConfig::default();
        config.data_dir = versions::temp_data_dir("auto-version");
        let state = AppState::new(store, config);
        let user = users::create(
            &state.store,
            DEFAULT_TENANT,
            "skill-admin",
            "技能管理员",
            "pw-123456",
        )
        .await
        .expect("user");
        let resource = res_store::create(
            &state.store,
            DEFAULT_TENANT,
            res_store::KIND_SKILL,
            "travel",
            "差旅",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("resource");
        let auth = AdminAuth {
            user,
            permissions: ["skill:write", "skill:publish"]
                .iter()
                .map(|p| (*p).to_string())
                .collect::<HashSet<_>>(),
            roles: vec![],
            via_token: None,
        };
        let zip = versions::build_test_zip("---\nname: travel\n---\n", &[]);

        let first = upload_version(
            State(state.clone()),
            Extension(auth.clone()),
            Path(resource.id.clone()),
            Query(VersionQuery::default()),
            axum::body::Bytes::from(zip.clone()),
        )
        .await
        .expect("upload auto 1");
        assert_eq!(first.0["version"], "1.0.0");

        let second = upload_version(
            State(state.clone()),
            Extension(auth.clone()),
            Path(resource.id.clone()),
            Query(VersionQuery {
                version: "  ".to_string(),
            }),
            axum::body::Bytes::from(zip.clone()),
        )
        .await
        .expect("upload auto 2");
        assert_eq!(second.0["version"], "1.0.1");

        // 显式重复版本仍拒绝（400）
        let err = upload_version(
            State(state.clone()),
            Extension(auth),
            Path(resource.id.clone()),
            Query(VersionQuery {
                version: "1.0.1".to_string(),
            }),
            axum::body::Bytes::from(zip),
        )
        .await
        .expect_err("重复版本应拒绝");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }

    /// 新建技能不传 library 默认 user；显式 org 仍可用。
    #[tokio::test]
    async fn create_skill_library_defaults_to_user() {
        use super::*;
        use crate::config::AdminConfig;
        use crate::db::AdminStore;
        use crate::schema::DEFAULT_TENANT;
        use crate::state::AppState;
        use crate::users;
        use axum::extract::State;
        use axum::Extension;
        use std::collections::HashSet;

        let store = AdminStore::connect_in_memory().await.expect("store");
        let state = AppState::new(store, AdminConfig::default());
        let user = users::create(
            &state.store,
            DEFAULT_TENANT,
            "skill-library-admin",
            "技能管理员",
            "pw-123456",
        )
        .await
        .expect("user");
        let auth = AdminAuth {
            user,
            permissions: ["skill:write"]
                .iter()
                .map(|p| (*p).to_string())
                .collect::<HashSet<_>>(),
            roles: vec![],
            via_token: None,
        };

        let created = create_resource(
            State(state.clone()),
            Extension(auth.clone()),
            Json(CreateBody {
                kind: "skill".to_string(),
                slug: "default-user".to_string(),
                name: "默认库".to_string(),
                description: String::new(),
                parent_id: None,
                payload: None,
                secret: None,
                enabled: false,
                activation: None,
                scope: None,
                library: None,
            }),
        )
        .await
        .expect("create");
        assert_eq!(created.0["library"], "user");
        assert_eq!(created.0["scope"], "user");

        let explicit_org = create_resource(
            State(state),
            Extension(auth),
            Json(CreateBody {
                kind: "skill".to_string(),
                slug: "explicit-org".to_string(),
                name: "企业库".to_string(),
                description: String::new(),
                parent_id: None,
                payload: None,
                secret: None,
                enabled: false,
                activation: None,
                scope: None,
                library: Some("org".to_string()),
            }),
        )
        .await
        .expect("create org");
        assert_eq!(explicit_org.0["library"], "org");
        assert_eq!(explicit_org.0["scope"], "org");
    }

    /// 连接器走 `scope`：新建默认 org，显式 user 可用；`library` 仍只给技能。
    #[tokio::test]
    async fn connector_scope_via_resource_api() {
        use super::*;
        use crate::config::AdminConfig;
        use crate::db::AdminStore;
        use crate::schema::DEFAULT_TENANT;
        use crate::state::AppState;
        use crate::users;
        use axum::extract::State;
        use axum::Extension;
        use std::collections::HashSet;

        let store = AdminStore::connect_in_memory().await.expect("store");
        let state = AppState::new(store, AdminConfig::default());
        let user = users::create(
            &state.store,
            DEFAULT_TENANT,
            "connector-scope-admin",
            "连接器管理员",
            "pw-123456",
        )
        .await
        .expect("user");
        let auth = AdminAuth {
            user,
            permissions: ["connector:write", "skill:write"]
                .iter()
                .map(|p| (*p).to_string())
                .collect::<HashSet<_>>(),
            roles: vec![],
            via_token: None,
        };

        let body = |slug: &str, scope: Option<&str>, library: Option<&str>| CreateBody {
            kind: "connector".to_string(),
            slug: slug.to_string(),
            name: "飞书".to_string(),
            description: String::new(),
            parent_id: None,
            payload: None,
            secret: None,
            enabled: false,
            activation: None,
            scope: scope.map(str::to_string),
            library: library.map(str::to_string),
        };

        let defaulted = create_resource(
            State(state.clone()),
            Extension(auth.clone()),
            Json(body("feishu-default", None, None)),
        )
        .await
        .expect("create connector");
        assert_eq!(defaulted.0["scope"], "org");
        assert_eq!(defaulted.0["library"], "org");

        let personal = create_resource(
            State(state.clone()),
            Extension(auth.clone()),
            Json(body("feishu-personal", Some("user"), None)),
        )
        .await
        .expect("create personal connector");
        assert_eq!(personal.0["scope"], "user");

        // 连接器不接受 library（技能旧字段）
        let err = create_resource(
            State(state.clone()),
            Extension(auth.clone()),
            Json(body("feishu-legacy", None, Some("user"))),
        )
        .await
        .expect_err("连接器不支持 library");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");

        // 非法值拒绝
        let err = create_resource(
            State(state),
            Extension(auth),
            Json(body("feishu-bad", Some("shared"), None)),
        )
        .await
        .expect_err("非法 scope");
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }
}

