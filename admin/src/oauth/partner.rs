//! 面向 server / 客户端的 partner 接口（Bearer access token）。

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::billing;
use crate::credentials;
use crate::db::{now_ts, sha256_hex};
use crate::grants;
use crate::http::error::{ApiError, ApiResult};
use crate::oauth::token::{month_prefix, today_string};
use crate::resources::{self, KIND_CONNECTOR, KIND_PLUGIN, KIND_SKILL};
use crate::sessions;
use crate::state::Shared;
use crate::usage;
use crate::users::{self, User};
use crate::versions;

pub async fn bearer_user(state: &Shared, headers: &HeaderMap) -> ApiResult<User> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ApiError::Unauthorized)?;

    let session = sessions::lookup(&state.store, token)
        .await?
        .ok_or(ApiError::Unauthorized)?;
    if session.kind != sessions::KIND_ACCESS {
        return Err(ApiError::Unauthorized);
    }
    users::get(&state.store, &session.user_id)
        .await?
        .filter(|u| u.is_active())
        .ok_or(ApiError::Unauthorized)
}

async fn quota_json(state: &Shared, user_id: &str) -> ApiResult<Value> {
    let q = usage::quota_state(
        &state.store,
        &state.config.tenant_id,
        user_id,
        &month_prefix(now_ts()),
    )
    .await?;
    Ok(json!({
        "limit": q.limit,
        "used": q.used,
        "exceeded": q.exceeded(),
        "over_action": q.over_action,
    }))
}

pub async fn llm_credentials(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = bearer_user(&state, &headers).await?;
    let creds =
        credentials::build_for_user(&state.store, &state.config.tenant_id, &user.id).await?;
    // 客户端 `PartnerLlmCredentialResponse` 要求 `ok` 字段；它是「成功即 true」的信封，
    // 不带这个字段客户端会直接解码失败（missing field `ok`），目录永远刷不到。
    let mut body = serde_json::to_value(&creds).map_err(ApiError::internal)?;
    if let Some(obj) = body.as_object_mut() {
        obj.insert("ok".to_string(), Value::Bool(true));
    }
    Ok(Json(body))
}

/// 当前用户的目录哈希，与 `/auth/partner/llm-credentials` 下发的 `modelCatalogHash`
/// 同源（同一个 `build_for_user` 计算），客户端据此判断「平台目录变了、要重拉凭证」。
///
/// 取不到时返回 `None`：余额 / 用量响应照常返回，不能因为算哈希失败把余额闸门
/// 或计费上报打挂（旧客户端也容忍缺这个字段）。
async fn catalog_hash_for(state: &Shared, user_id: &str) -> Option<String> {
    match credentials::build_for_user(&state.store, &state.config.tenant_id, user_id).await {
        Ok(creds) => creds.model_catalog_hash,
        Err(err) => {
            log::warn!("partner: model catalog hash unavailable user={user_id}: {err:#}");
            None
        }
    }
}

pub async fn balance(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = bearer_user(&state, &headers).await?;
    let balance = billing::ensure_wallet(&state.store, &state.config.tenant_id, &user.id).await?;
    // 金额额度与 token 配额是两条独立闸门：任意一条判定超限都要拦。
    let q = usage::quota_state(
        &state.store,
        &state.config.tenant_id,
        &user.id,
        &month_prefix(now_ts()),
    )
    .await?;
    let mut body = json!({
        "balance_yuan": billing::yuan_string(balance),
        "token_quota_exhausted": balance <= 0 || q.blocks(),
    });
    if let Some(hash) = catalog_hash_for(&state, &user.id).await {
        body["model_catalog_hash"] = json!(hash);
    }
    Ok(Json(body))
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct UsageReport {
    /// 客户端上报的字段叫 `model_name`；旧的 `model` 也接受，两者都缺才留空。
    #[serde(default, alias = "model_name")]
    pub model: String,
    #[serde(default, alias = "promptTokens")]
    pub prompt_tokens: i64,
    #[serde(default, alias = "completionTokens")]
    pub completion_tokens: i64,
    /// 思考 token（已含在 completion 里，单独存一份用于分析）。
    #[serde(default, alias = "thinkingTokens")]
    pub thinking_tokens: i64,
    /// 上下文缓存命中（已含在 prompt 里）。
    #[serde(default, alias = "cachedTokens")]
    pub cached_tokens: i64,
    /// 客户端自报的总 token；缺省时用 prompt + completion。
    #[serde(default, alias = "totalTokens")]
    pub total_tokens: Option<i64>,
    #[serde(default)]
    pub day: Option<String>,
    /// 客户端为「同一条上报」生成的稳定 id（本地表主键，重试时不变）。
    /// 拿它当扣费幂等键：响应丢失后的重发不会扣两次钱。
    #[serde(default, alias = "requestId")]
    pub request_id: Option<String>,
    /// 客户端 metadata 里的来源：`platform` = 平台代理模型，`user` = 用户自己的 provider。
    /// 自定义模型平台没有费率，服务端只记用量、不扣费。
    #[serde(default)]
    pub source: Option<String>,
}

impl UsageReport {
    /// 计费口径对齐官网：按总 token 算，不区分输入输出。
    fn billable_total(&self) -> i64 {
        self.total_tokens
            .filter(|t| *t > 0)
            .unwrap_or_else(|| self.prompt_tokens.max(0) + self.completion_tokens.max(0))
    }
}


/// 上报体上限：客户端快照 256KB 封顶，留足余量。
const MAX_USAGE_BODY: usize = 4 * 1024 * 1024;

/// 读用量上报：JSON 和 multipart 都收。
///
/// 客户端是照官网接口写的，**永远先发 multipart**（`metadata` + 可选
/// `history_archive`）。控制面原来只挂 JSON handler，于是每次上报都先吃一个
/// 415、再退回 JSON——白跑一趟，归档也永远收不到。
async fn parse_usage_request(
    request: axum::extract::Request,
) -> Result<(UsageReport, Option<Vec<u8>>), ApiError> {
    let is_multipart = request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("multipart/form-data"))
        .unwrap_or(false);

    if !is_multipart {
        let bytes = axum::body::to_bytes(request.into_body(), MAX_USAGE_BODY)
            .await
            .map_err(|e| ApiError::BadRequest(format!("读取上报内容失败：{e}")))?;
        let report = serde_json::from_slice(&bytes)
            .map_err(|e| ApiError::BadRequest(format!("用量上报格式不对：{e}")))?;
        return Ok((report, None));
    }

    use axum::extract::FromRequest;
    let mut multipart = axum::extract::Multipart::from_request(request, &())
        .await
        .map_err(|e| ApiError::BadRequest(format!("multipart 解析失败：{e}")))?;
    let mut report: Option<UsageReport> = None;
    let mut archive: Option<Vec<u8>> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::BadRequest(format!("multipart 读取失败：{e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        match name.as_str() {
            "metadata" => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| ApiError::BadRequest(format!("metadata 读取失败：{e}")))?;
                report = Some(
                    serde_json::from_str(&text)
                        .map_err(|e| ApiError::BadRequest(format!("metadata 格式不对：{e}")))?,
                );
            }
            "history_archive" => {
                archive = Some(
                    field
                        .bytes()
                        .await
                        .map_err(|e| ApiError::BadRequest(format!("归档读取失败：{e}")))?
                        .to_vec(),
                );
            }
            _ => {
                let _ = field.bytes().await;
            }
        }
    }
    let report = report.ok_or_else(|| ApiError::BadRequest("multipart 里缺少 metadata".into()))?;
    Ok((report, archive))
}

/// 「记量不计费」的上报响应：自定义 key、模型未配费率都走这里。
///
/// 客户端只看 `billed` 与 `token_quota_exhausted`（决定是否进重试队列、是否提示额度），
/// `balance_yuan` 缺了也能容忍，这里仍然给全。
async fn unbilled_usage_response(
    state: &Shared,
    user_id: &str,
    reason: &str,
    warning: Option<String>,
) -> ApiResult<Value> {
    let balance = billing::ensure_wallet(&state.store, &state.config.tenant_id, user_id).await?;
    let q = usage::quota_state(
        &state.store,
        &state.config.tenant_id,
        user_id,
        &month_prefix(now_ts()),
    )
    .await?;
    let mut out = json!({
        "id": user_id,
        "received": true,
        "billed": false,
        "reason": reason,
        "balance_yuan": billing::yuan_string(balance),
        "token_quota_exhausted": balance <= 0 || q.blocks(),
    });
    if let Some(hash) = catalog_hash_for(state, user_id).await {
        out["model_catalog_hash"] = json!(hash);
    }
    if let Some(warning) = warning {
        out["warning"] = json!(warning);
    }
    Ok(out)
}

pub async fn token_usage(
    State(state): State<Shared>,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> ApiResult<Json<Value>> {
    let (body, archive) = parse_usage_request(request).await?;
    let user = bearer_user(&state, &headers).await?;

    // 归档先落盘：即使后面计费失败（比如没配单价），对话内容也已经存下来了。
    if let Some(bytes) = archive.as_deref() {
        let meta = crate::conversations::ReportMeta {
            request_id: body.request_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            conversation_id: None,
            agent_instance_id: None,
            agent_role_id: None,
            model: body.model.trim(),
        };
        if let Err(e) = crate::conversations::record(
            &state.store,
            &state.config,
            &state.config.tenant_id,
            &user.id,
            &meta,
            bytes,
        )
        .await
        {
            // 存快照失败不能影响计费，记日志继续。
            log::warn!("会话快照保存失败 user={}: {e}", user.id);
        }
    }
    let day = body
        .day
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| today_string(now_ts()));

    let request_id = body
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // 所有上报走同一条路：先入账，再记用量。
    //
    // 用户自带 key（`source = "user"`）和模型漏配费率以前是提前 return 的，
    // 绕过了 `wallet_ledger`，也就没有幂等键——客户端重发同一条上报时，
    // 用量会被记两次。现在两者都按 0 元写一条 charge 流水，
    // 重放由唯一索引 `uq_wallet_ledger_external` 挡住。
    let is_user_source = body.source.as_deref().map(str::trim) == Some("user");

    let charged = billing::charge_with_ref(
        &state.store,
        &state.config.tenant_id,
        &user.id,
        body.model.trim(),
        billing::UsageTokens {
            total: body.billable_total(),
            prompt: body.prompt_tokens,
            completion: body.completion_tokens,
        },
        request_id,
        if is_user_source {
            // 用户自己的 key：平台不扣钱，连费率都不用看。
            billing::ChargePolicy::Free
        } else {
            // 漏配费率是管理端的问题，不是客户端上报有问题：记量不计费。
            billing::ChargePolicy::AllowUnpriced
        },
    )
    .await
    .map_err(ApiError::internal)?;

    // 重复上报不再重复记用量，否则重试会把 token 数刷成两倍。
    if !charged.duplicated {
        usage::record(
            &state.store,
            &state.config.tenant_id,
            &user.id,
            body.model.trim(),
            &day,
            body.prompt_tokens,
            body.completion_tokens,
            body.thinking_tokens,
            body.cached_tokens,
        )
        .await?;
    }

    if charged.unpriced && !charged.duplicated {
        // 以前回 400 会让客户端把它当可重试失败，每轮首帧都重发一次。
        log::warn!(
            "用量上报未计费（模型未配费率） user={} model={}",
            user.id,
            body.model.trim()
        );
    }

    // 这一次上报没有扣钱（重放 / 自带 key / 漏配费率）：回 200 并点明原因，
    // 客户端据此出队，不再重试。
    if charged.duplicated || is_user_source || charged.unpriced {
        let reason = if charged.duplicated {
            "duplicated"
        } else if is_user_source {
            "self_provided_key"
        } else {
            "model_price_missing"
        };
        // `warning` 只解释「这一次为什么没计费」：重放的原因已经是 duplicated 了。
        let warning = if charged.unpriced && !charged.duplicated {
            Some(billing::model_price_missing_message(body.model.trim()))
        } else {
            None
        };
        return Ok(Json(
            unbilled_usage_response(&state, &user.id, reason, warning).await?,
        ));
    }

    let balance = charged.balance;

    let q = usage::quota_state(
        &state.store,
        &state.config.tenant_id,
        &user.id,
        &month_prefix(now_ts()),
    )
    .await?;

    let mut body = json!({
        "id": user.id,
        "received": true,
        "balance_yuan": billing::yuan_string(balance),
        "token_quota_exhausted": balance <= 0 || q.blocks(),
    });
    if let Some(hash) = catalog_hash_for(&state, &user.id).await {
        body["model_catalog_hash"] = json!(hash);
    }
    Ok(Json(body))
}

/// `GET /auth/me`：给客户端展示「我是谁、还剩多少额度」。
pub async fn me(State(state): State<Shared>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let user = bearer_user(&state, &headers).await?;
    let quota = quota_json(&state, &user.id).await?;
    // 客户端 `PlatformMe` 把 `nickname` 当必填键解析，缺了整条响应会失败、
    // 余额条就退回「--」。所以这里必须给全 balance_yuan + nickname。
    let balance = billing::ensure_wallet(&state.store, &state.config.tenant_id, &user.id).await?;
    let nickname = user.display_name.clone();
    Ok(Json(json!({
        "id": user.id,
        "username": user.username,
        "displayName": user.display_name,
        "nickname": nickname,
        "quota": quota,
        "balance_yuan": billing::yuan_string(balance),
        "token_quota_exhausted": balance <= 0,
    })))
}

// ---- 技能下发 ----

/// 技能、插件与连接器共用一套下发逻辑，只是资源类型与 URL 段不同。
fn package_path(kind: &str) -> &'static str {
    if kind == KIND_PLUGIN {
        "plugins"
    } else if kind == KIND_CONNECTOR {
        "connectors"
    } else {
        "skills"
    }
}

async fn list_packages(
    state: &Shared,
    user: &User,
    kind: &str,
) -> ApiResult<Value> {
    let visible: std::collections::HashSet<String> =
        grants::visible_resource_ids(&state.store, &state.config.tenant_id, &user.id)
            .await?
            .into_iter()
            .collect();

    let segment = package_path(kind);
    let mut items: Vec<Value> = Vec::new();
    for resource in resources::list(&state.store, &state.config.tenant_id, Some(kind)).await? {
        if !resource.enabled || !visible.contains(&resource.id) {
            continue;
        }
        let Some(current) = resource.current_version_id.as_deref() else {
            continue;
        };
        let Some(version) = versions::get_version(&state.store, current).await? else {
            continue;
        };
        // payload 里的字符串字段（插件 id、简介等），空串一律当没有。
        let payload = serde_json::from_str::<Value>(&resource.payload_json).ok();
        let payload_str = |key: &str| -> Option<String> {
            payload.as_ref().and_then(|v| {
                v.get(key)
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        };
        // 插件必须带 plugin_id：客户端要按它建目录、核对包内 id。
        let plugin_id = if kind == KIND_PLUGIN {
            payload_str("pluginId").or_else(|| payload_str("plugin_id"))
        } else {
            None
        };
        // 简介：正常来自 `resources.description` 列（管理台填写）；老数据可能塞在
        // payload 里，所以两处都认。都没有就给空串——客户端有 serde(default)。
        // 注意：不进 catalogHash 的 keys，否则所有客户端会误判「目录变了」。
        let description = payload_str("description")
            .or_else(|| {
                let from_column = resource.description.trim();
                (!from_column.is_empty()).then(|| from_column.to_string())
            })
            .unwrap_or_default();
        let mut item = json!({
            "slug": resource.slug,
            "name": resource.name,
            "description": description,
            "pluginId": plugin_id,
            "activation": resource.activation,
            // 通用 scope：技能与连接器按 org/user 落桶；插件忽略（空串）。
            "scope": if kind == KIND_SKILL || kind == KIND_CONNECTOR {
                resource.scope.clone()
            } else {
                String::new()
            },
            // Skills only; plugins/connectors ignore. Older rows may still carry `org`.
            "library": if kind == KIND_SKILL {
                resource.scope.clone()
            } else {
                String::new()
            },
            "version": version.version,
            "hash": version.dir_hash,
            "sizeBytes": version.size_bytes,
            "url": format!(
                "/auth/partner/{}/{}/{}/download",
                segment, resource.slug, version.version
            ),
        });
        // 技能分类：资源 payload 的 `categories`（数组或字符串）或 `category`（字符串），
        // 去空去重后下发；值保持原文，规范化交给客户端。
        // 与 description 同理，不进 catalogHash。
        if kind == KIND_SKILL {
            item["categories"] = json!(payload_categories(payload.as_ref()));
        }
        // 资源头像（技能 / 插件 / 连接器同一套）：只有独立头像文件已落盘时才下发
        // （客户端拿到才发头像请求）。与 description 同理，不进 catalogHash，
        // 避免补头像导致客户端误判目录变化。
        if versions::has_avatar(&state.config.data_dir, &resource.id, &version.version) {
            item["avatarUrl"] = json!(format!(
                "/auth/partner/{}/{}/{}/avatar",
                segment, resource.slug, version.version
            ));
        }
        // 插件详情预览：发布/上传时已从包内 manifest 与 SKILL.md 解析并落盘。
        // 目录直接下发后，客户端打开未下载专家详情无需再下载整包。
        // 与 description 同理，不进 catalogHash（老版本没有 preview 也能正常解析）。
        if kind == KIND_PLUGIN {
            match versions::read_preview(&state.config.data_dir, &resource.id, &version.version) {
                Ok(Some(preview)) => {
                    item["preview"] = serde_json::to_value(&preview).map_err(ApiError::internal)?;
                }
                Ok(None) => {}
                Err(err) => {
                    log::warn!(
                        "读取插件详情预览失败（{}/{}）：{err:#}",
                        resource.slug,
                        version.version
                    );
                }
            }
        }
        items.push(item);
    }
    items.sort_by(|a, b| a["slug"].as_str().cmp(&b["slug"].as_str()));

    // 目录哈希：客户端据此判断「要不要重新同步」，算法固定且顺序无关。
    let mut keys: Vec<String> = items
        .iter()
        .map(|item| {
            format!(
                "{}@{}#{}:{}",
                item["slug"].as_str().unwrap_or_default(),
                item["version"].as_str().unwrap_or_default(),
                item["hash"].as_str().unwrap_or_default(),
                item["scope"].as_str().unwrap_or_default()
            )
        })
        .collect();
    keys.sort();
    let catalog_hash = sha256_hex(keys.join("\n").as_bytes())[..16].to_string();

    // 推荐位：管理端按 kind 配置的有序 slug 清单，过滤到当前可见且启用的资源
    // （`items` 已按 enabled + 可见授权筛过）。不进 catalogHash：推荐变化不应触发
    // 客户端重新同步包。
    let recommended: Vec<String> = if kind == KIND_SKILL || kind == KIND_PLUGIN {
        let configured =
            crate::recommendations::get(&state.store, &state.config.tenant_id, kind).await?;
        let available: std::collections::HashSet<&str> = items
            .iter()
            .filter_map(|item| item["slug"].as_str())
            .collect();
        configured
            .into_iter()
            .filter(|slug| available.contains(slug.as_str()))
            .collect()
    } else {
        Vec::new()
    };

    let mut body = json!({ segment: items, "catalogHash": catalog_hash });
    if kind == KIND_SKILL || kind == KIND_PLUGIN {
        body["recommended"] = json!(recommended);
    }
    Ok(body)
}

/// 技能分类：payload 的 `categories`（数组或字符串）与 `category`（字符串）合并，
/// 去空、去重（保序）。值保持原文（如 `工具>信息查询`），规范化交给前端。
fn payload_categories(payload: Option<&Value>) -> Vec<String> {
    let Some(payload) = payload else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        let text = raw.trim();
        if !text.is_empty() && !out.iter().any(|existing| existing == text) {
            out.push(text.to_string());
        }
    };
    if let Some(value) = payload.get("categories") {
        match value {
            // 字符串既可能是单个分类，也可能是老数据里的 JSON 数组字符串。
            Value::String(s) => match serde_json::from_str::<Value>(s) {
                Ok(Value::Array(items)) => {
                    for item in &items {
                        if let Some(text) = item.as_str() {
                            push(text);
                        }
                    }
                }
                _ => push(s),
            },
            Value::Array(items) => {
                for item in items {
                    if let Some(text) = item.as_str() {
                        push(text);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(Value::String(s)) = payload.get("category") {
        push(s);
    }
    out
}

async fn download_package(
    state: &Shared,
    user: &User,
    kind: &str,
    slug: &str,
    version: &str,
) -> ApiResult<Response> {
    let resource = resources::find_by_slug(&state.store, &state.config.tenant_id, kind, slug)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("资源不存在：{slug}")))?;

    if !resource.enabled || !grants::can_see(&state.store, &resource.id, &user.id).await? {
        return Err(ApiError::NotFound(format!("资源不存在：{slug}")));
    }

    let version = versions::find_version(&state.store, &resource.id, version)
        .await?
        .ok_or_else(|| ApiError::NotFound("版本不存在".to_string()))?;

    let bytes = versions::read_blob(&state.config.data_dir, &version.id, &state.store)
        .await
        .map_err(ApiError::internal)?;

    let filename = format!("{}-{}.zip", resource.slug, version.version);
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
        ],
        bytes,
    )
        .into_response())
}

/// `GET /auth/partner/skills`
pub async fn skills(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = bearer_user(&state, &headers).await?;
    Ok(Json(list_packages(&state, &user, KIND_SKILL).await?))
}

/// `GET /auth/partner/plugins`
pub async fn plugins(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = bearer_user(&state, &headers).await?;
    Ok(Json(list_packages(&state, &user, KIND_PLUGIN).await?))
}

/// `GET /auth/partner/skills/:slug/:version/download`
pub async fn download_skill(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((slug, version)): Path<(String, String)>,
) -> ApiResult<Response> {
    let user = bearer_user(&state, &headers).await?;
    download_package(&state, &user, KIND_SKILL, &slug, &version).await
}

/// `GET /auth/partner/plugins/:slug/:version/download`
pub async fn download_plugin(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((slug, version)): Path<(String, String)>,
) -> ApiResult<Response> {
    let user = bearer_user(&state, &headers).await?;
    download_package(&state, &user, KIND_PLUGIN, &slug, &version).await
}

/// `GET /auth/partner/connectors`
pub async fn connectors(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let user = bearer_user(&state, &headers).await?;
    Ok(Json(list_packages(&state, &user, KIND_CONNECTOR).await?))
}

/// `GET /auth/partner/connectors/:slug/:version/download`
pub async fn download_connector(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((slug, version)): Path<(String, String)>,
) -> ApiResult<Response> {
    let user = bearer_user(&state, &headers).await?;
    download_package(&state, &user, KIND_CONNECTOR, &slug, &version).await
}

/// 技能 / 插件 / 连接器共用的头像读取实现。
///
/// 只读独立头像文件（绝不解压 zip）；鉴权与可见性复用下载接口的口径，
/// 任何一步不满足都返回 404，不暴露资源是否存在。
async fn package_avatar(
    state: &Shared,
    headers: &HeaderMap,
    kind: &str,
    slug: &str,
    version: &str,
) -> ApiResult<Response> {
    let user = bearer_user(state, headers).await?;
    let resource = resources::find_by_slug(&state.store, &state.config.tenant_id, kind, slug)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("资源不存在：{slug}")))?;
    if !resource.enabled || !grants::can_see(&state.store, &resource.id, &user.id).await? {
        return Err(ApiError::NotFound(format!("资源不存在：{slug}")));
    }
    let version = versions::find_version(&state.store, &resource.id, version)
        .await?
        .ok_or_else(|| ApiError::NotFound("版本不存在".to_string()))?;
    let Some((bytes, mime)) =
        versions::read_avatar(&state.config.data_dir, &resource.id, &version.version)
            .map_err(ApiError::internal)?
    else {
        return Err(ApiError::NotFound("头像不存在".to_string()));
    };

    let etag = format!("\"{}\"", sha256_hex(&bytes));
    // 头像接口走用户 Bearer 鉴权且按 grants 可见性控制，不能被共享缓存当成 public。
    let cache_control = "private, max-age=31536000, immutable";
    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim() == etag || v.trim() == "*")
        .unwrap_or(false);
    if not_modified {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, cache_control.to_string()),
            ],
        )
            .into_response());
    }
    Ok((
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::CACHE_CONTROL, cache_control.to_string()),
            (header::ETAG, etag),
        ],
        bytes,
    )
        .into_response())
}

/// `GET /auth/partner/skills/:slug/:version/avatar`
pub async fn skill_avatar(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((slug, version)): Path<(String, String)>,
) -> ApiResult<Response> {
    package_avatar(&state, &headers, KIND_SKILL, &slug, &version).await
}

/// `GET /auth/partner/plugins/:slug/:version/avatar`
pub async fn plugin_avatar(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((slug, version)): Path<(String, String)>,
) -> ApiResult<Response> {
    package_avatar(&state, &headers, KIND_PLUGIN, &slug, &version).await
}

/// `GET /auth/partner/connectors/:slug/:version/avatar`
pub async fn connector_avatar(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((slug, version)): Path<(String, String)>,
) -> ApiResult<Response> {
    package_avatar(&state, &headers, KIND_CONNECTOR, &slug, &version).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AdminConfig;
    use crate::db::AdminStore;
    use crate::schema::DEFAULT_TENANT;
    use axum::http::HeaderValue;

    async fn state_with_user() -> (Shared, String) {
        state_with_user_in(std::path::PathBuf::from("admin/data")).await
    }

    /// 某个用户的扣费流水（金额 + 幂等键），按写入顺序。
    ///
    /// 0 元的上报也会留一条：`amount_micro = 0`，但幂等键在里面。
    async fn charge_rows(state: &Shared, user_id: &str) -> Vec<(i64, Option<String>)> {
        use sqlx::Row as _;
        let rows = state
            .store
            .fetch_all(&format!(
                "SELECT amount_micro, external_ref FROM wallet_ledger
                  WHERE user_id = '{user_id}' AND kind = '{}'
                  ORDER BY created_at, id",
                crate::billing::KIND_CHARGE
            ))
            .await
            .expect("ledger");
        rows.into_iter()
            .map(|row| {
                (
                    row.try_get(0).expect("amount"),
                    row.try_get::<Option<String>, _>(1).expect("ref"),
                )
            })
            .collect()
    }

    async fn state_with_user_in(data_dir: std::path::PathBuf) -> (Shared, String) {
        let store = AdminStore::connect_in_memory().await.expect("store");
        let uid = users::create(&store, DEFAULT_TENANT, "bob", "鲍勃", "pw-123456")
            .await
            .expect("user")
            .id;
        let shared = crate::state::AppState::new(
            store,
            AdminConfig {
                data_dir,
                ..Default::default()
            },
        );
        (shared, uid)
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).expect("header"),
        );
        headers
    }

    #[tokio::test]
    async fn missing_or_bad_token_is_unauthorized() {
        let (state, _uid) = state_with_user().await;
        assert!(matches!(
            bearer_user(&state, &HeaderMap::new()).await.unwrap_err(),
            ApiError::Unauthorized
        ));
        assert!(matches!(
            bearer_user(&state, &bearer("nope")).await.unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    #[tokio::test]
    async fn refresh_token_cannot_be_used_as_access_token() {
        let (state, uid) = state_with_user().await;
        let refresh = sessions::create(&state.store, &uid, sessions::KIND_REFRESH, 3600)
            .await
            .expect("refresh");
        assert!(matches!(
            bearer_user(&state, &bearer(&refresh)).await.unwrap_err(),
            ApiError::Unauthorized
        ));
    }

    #[tokio::test]
    async fn access_token_resolves_user() {
        let (state, uid) = state_with_user().await;
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let user = bearer_user(&state, &bearer(&access)).await.expect("user");
        assert_eq!(user.id, uid);
    }

    /// 客户端 `PartnerLlmCredentialResponse` 必须能解出来：`ok` 缺失会直接解码失败。
    #[tokio::test]
    async fn llm_credentials_response_has_ok_flag() {
        let (state, uid) = state_with_user().await;
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let body = llm_credentials(State(state.clone()), bearer(&access))
            .await
            .expect("credentials");
        assert_eq!(body.0["ok"], true, "客户端要求 ok 字段");
        // 目录字段还在，没有被信封吞掉
        assert!(
            body.0.get("modelCatalog").is_some(),
            "modelCatalog 字段应保留"
        );
    }

    /// 余额 / 用量上报响应都要带 `model_catalog_hash`（与 llm-credentials 的
    /// `modelCatalogHash` 同一个值）：客户端每轮靠它判断平台目录有没有变。
    ///
    /// 全局环境锁故意持有到用例结束（跨 await）：解密依赖进程级环境变量，
    /// 不这么做会和 crypto 用例互相污染；测试跑在 current_thread 上，clippy 这条是误报。
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn balance_and_usage_responses_carry_model_catalog_hash() {
        use crate::grants::{self, Principal};
        use crate::resources;

        let _env = crate::test_support::env_lock();
        let (state, uid) = state_with_user().await;
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");

        let enc = crate::crypto::encrypt_secret("sk-test").expect("encrypt");
        let provider = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_PROVIDER,
            "qwen",
            "通义",
            "",
            None,
            r#"{"baseUrl":"https://example.invalid/v1"}"#,
            Some(&enc),
        )
        .await
        .expect("provider");
        resources::set_enabled(&state.store, &provider.id, true)
            .await
            .expect("enable provider");
        let model = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_MODEL,
            "m1",
            "m1",
            "",
            Some(&provider.id),
            "{}",
            None,
        )
        .await
        .expect("model");
        resources::set_enabled(&state.store, &model.id, true)
            .await
            .expect("enable model");
        crate::billing::set_price(
            &state.store,
            DEFAULT_TENANT,
            "m1",
            crate::billing::Ratio::from_ratio(1.0),
        )
        .await
        .expect("price");
        grants::replace_grants(
            &state.store,
            &provider.id,
            &[Principal::User(uid.clone())],
        )
        .await
        .expect("grant");

        let creds = llm_credentials(State(state.clone()), bearer(&access))
            .await
            .expect("credentials");
        let hash = creds.0["modelCatalogHash"]
            .as_str()
            .expect("llm-credentials 必须带 modelCatalogHash")
            .to_string();
        assert_eq!(hash.len(), 16);

        let bal = balance(State(state.clone()), bearer(&access))
            .await
            .expect("balance");
        assert_eq!(
            bal.0["model_catalog_hash"].as_str(),
            Some(hash.as_str()),
            "balance 响应必须带目录哈希"
        );

        // 未计费路径（自带 key）：走 unbilled_usage_response
        let unbilled = token_usage(
            State(state.clone()),
            bearer(&access),
            json_report_request(&UsageReport {
                model: "m1".into(),
                prompt_tokens: 10,
                completion_tokens: 5,
                thinking_tokens: 0,
                cached_tokens: 0,
                total_tokens: None,
                day: Some("2026-11-07".into()),
                request_id: Some("req-hash-unbilled".into()),
                source: Some("user".into()),
            }),
        )
        .await
        .expect("unbilled report");
        assert_eq!(unbilled.0["billed"], false);
        assert_eq!(
            unbilled.0["model_catalog_hash"].as_str(),
            Some(hash.as_str()),
            "未计费的用量上报响应也必须带目录哈希"
        );

        // 正常计费路径
        let paid = token_usage(
            State(state.clone()),
            bearer(&access),
            json_report_request(&UsageReport {
                model: "m1".into(),
                prompt_tokens: 10,
                completion_tokens: 5,
                thinking_tokens: 0,
                cached_tokens: 0,
                total_tokens: None,
                day: Some("2026-11-07".into()),
                request_id: Some("req-hash-paid".into()),
                source: Some("platform".into()),
            }),
        )
        .await
        .expect("paid report");
        assert_eq!(
            paid.0["model_catalog_hash"].as_str(),
            Some(hash.as_str()),
            "计费成功的用量上报响应也必须带目录哈希"
        );
    }

    #[tokio::test]
    async fn skills_listing_requires_publish_and_visibility() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let skill = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_SKILL,
            "travel",
            "差旅报销",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("skill");

        let zip = versions::build_test_zip("# travel", &[]);
        let version = versions::add_version(
            &state.store,
            &data_dir,
            &skill.id,
            "1.0.0",
            &zip,
            Some(&uid),
        )
        .await
        .expect("version");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        // 未授权：看不到
        let list = skills(State(state.clone()), headers.clone()).await.expect("list");
        assert!(list.0["skills"].as_array().expect("arr").is_empty());

        // 授权了但没发布（enabled 仍为 0）：还是看不到
        grants::replace_grants(&state.store, &skill.id, &[Principal::All])
            .await
            .expect("grant");
        let list = skills(State(state.clone()), headers.clone()).await.expect("list");
        assert!(list.0["skills"].as_array().expect("arr").is_empty());

        // 发布后可见
        versions::publish(&state.store, &skill.id, &version.id)
            .await
            .expect("publish");
        let list = skills(State(state.clone()), headers.clone()).await.expect("list");
        let arr = list.0["skills"].as_array().expect("arr");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["version"], "1.0.0");
        assert_eq!(arr[0]["slug"], "travel");
        assert!(list.0["catalogHash"].as_str().is_some());

        // 下载拿到原始字节
        let response = download_skill(
            State(state.clone()),
            headers,
            Path(("travel".to_string(), "1.0.0".to_string())),
        )
        .await
        .expect("download");
        assert_eq!(response.status(), 200);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn plugins_listing_ships_preview_without_touching_catalog_hash() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-plugin-preview");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let plugin = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_PLUGIN,
            "demo-expert",
            "示例专家",
            "目录简介",
            None,
            r#"{"pluginId":"com.example.expert"}"#,
            None,
        )
        .await
        .expect("plugin");
        let manifest = r#"[plugin]
id = "com.example.expert"
name = "示例专家"
version = "1.0.0"
description = "包内简介"

[skills]
path = "skills/"

[metadata]
source = "workbuddy-expert"
tags = "[{\"zh\":\"标签\",\"en\":\"Tag\"}]"
quickPrompts = "[{\"zh\":\"示例问题\",\"en\":\"Example\"}]"
"#;
        let zip = versions::build_zip_with_entries(&[
            ("pointer-plugin.toml", manifest),
            (
                "skills/mvp/SKILL.md",
                "---\nname: mvp\ndescription: 最小可行产品\n---\n",
            ),
        ]);
        let version = versions::add_version(
            &state.store,
            &data_dir,
            &plugin.id,
            "1.0.0",
            &zip,
            Some(&uid),
        )
        .await
        .expect("version");
        grants::replace_grants(&state.store, &plugin.id, &[Principal::All])
            .await
            .expect("grant");
        versions::publish(&state.store, &plugin.id, &version.id)
            .await
            .expect("publish");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);
        let list = plugins(State(state.clone()), headers.clone())
            .await
            .expect("list");
        let arr = list.0["plugins"].as_array().expect("arr");
        assert_eq!(arr.len(), 1);
        let preview = &arr[0]["preview"];
        assert_eq!(preview["description"], "包内简介");
        assert_eq!(preview["tags"][0]["zh"], "标签");
        assert_eq!(preview["quickPrompts"][0]["zh"], "示例问题");
        assert_eq!(preview["isExpert"], true);
        assert_eq!(preview["skills"][0]["id"], "mvp");
        let hash_with_preview = list.0["catalogHash"].as_str().expect("hash").to_string();

        // 去掉预览文件：目录仍能列出，但不再带 preview；catalogHash 不变。
        std::fs::remove_file(versions::preview_path(&data_dir, &plugin.id, "1.0.0"))
            .expect("remove preview");
        let without = plugins(State(state.clone()), headers)
            .await
            .expect("list without preview");
        assert_eq!(
            without.0["catalogHash"].as_str(),
            Some(hash_with_preview.as_str()),
            "预览字段不能计入 catalogHash"
        );
        assert!(without.0["plugins"][0]["preview"].is_null());

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn connectors_listing_and_download_use_connector_kind() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-connector");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let connector = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_CONNECTOR,
            "feishu",
            "飞书",
            "企业飞书连接器",
            None,
            "{}",
            None,
        )
        .await
        .expect("connector");

        let zip = versions::build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        let version = versions::add_version(
            &state.store,
            &data_dir,
            &connector.id,
            "1.0.0",
            &zip,
            Some(&uid),
        )
        .await
        .expect("version");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        // 未授权：看不到
        let list = connectors(State(state.clone()), headers.clone())
            .await
            .expect("list");
        assert!(list.0["connectors"].as_array().expect("arr").is_empty());

        // 授权 + 发布后可见
        grants::replace_grants(&state.store, &connector.id, &[Principal::All])
            .await
            .expect("grant");
        versions::publish(&state.store, &connector.id, &version.id)
            .await
            .expect("publish");
        let list = connectors(State(state.clone()), headers.clone())
            .await
            .expect("list");
        let arr = list.0["connectors"].as_array().expect("arr");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["slug"], "feishu");
        assert_eq!(arr[0]["name"], "飞书");
        assert_eq!(arr[0]["description"], "企业飞书连接器");
        assert_eq!(arr[0]["activation"], "optional");
        assert_eq!(arr[0]["library"], "", "连接器不下发 library");
        assert_eq!(arr[0]["scope"], "org", "连接器缺省 scope 按 org 下发");
        assert_eq!(arr[0]["version"], "1.0.0");
        assert_eq!(arr[0]["sizeBytes"], zip.len() as i64);
        assert!(arr[0]["hash"].as_str().is_some());
        assert!(arr[0]["pluginId"].is_null());
        assert_eq!(
            arr[0]["url"],
            "/auth/partner/connectors/feishu/1.0.0/download"
        );
        assert!(list.0["catalogHash"].as_str().is_some());

        // 下载拿到原始字节
        let response = download_connector(
            State(state.clone()),
            headers,
            Path(("feishu".to_string(), "1.0.0".to_string())),
        )
        .await
        .expect("download");
        assert_eq!(response.status(), 200);

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// 连接器 scope 要下发给客户端并计入 `catalogHash`：scope 一变，
    /// 客户端必须判成「目录变了」，把包重新装到正确的桶。
    #[tokio::test]
    async fn connector_scope_is_shipped_and_hashed() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-connector-scope");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let connector = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_CONNECTOR,
            "feishu",
            "飞书",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("connector");
        let zip = versions::build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        let version = versions::add_version(
            &state.store,
            &data_dir,
            &connector.id,
            "1.0.0",
            &zip,
            Some(&uid),
        )
        .await
        .expect("version");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);
        grants::replace_grants(&state.store, &connector.id, &[Principal::All])
            .await
            .expect("grant");
        versions::publish(&state.store, &connector.id, &version.id)
            .await
            .expect("publish");

        let org_list = connectors(State(state.clone()), headers.clone())
            .await
            .expect("list org");
        assert_eq!(org_list.0["connectors"][0]["scope"], "org");
        let org_hash = org_list.0["catalogHash"]
            .as_str()
            .expect("hash")
            .to_string();

        resources::set_scope(&state.store, &connector.id, resources::SCOPE_USER)
            .await
            .expect("set user");
        let user_list = connectors(State(state.clone()), headers)
            .await
            .expect("list user");
        assert_eq!(user_list.0["connectors"][0]["scope"], "user");
        assert_ne!(
            user_list.0["catalogHash"].as_str().expect("hash"),
            org_hash,
            "连接器 scope 必须计入 catalogHash"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// 目录要下发技能分类（payload 的 `categories` / `category`），且它不得影响
    /// `catalogHash`：同一版本只补分类时，客户端不能被判成「目录变了」。
    #[tokio::test]
    async fn skills_listing_ships_categories_without_touching_catalog_hash() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-categories");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let skill = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_SKILL,
            "travel",
            "差旅报销",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("skill");

        let zip = versions::build_test_zip("# travel", &[]);
        let version = versions::add_version(
            &state.store,
            &data_dir,
            &skill.id,
            "1.0.0",
            &zip,
            Some(&uid),
        )
        .await
        .expect("version");
        grants::replace_grants(&state.store, &skill.id, &[Principal::All])
            .await
            .expect("grant");
        versions::publish(&state.store, &skill.id, &version.id)
            .await
            .expect("publish");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        // 没填分类：字段必须在，值为空数组（客户端 serde(default) 兜底）。
        let list = skills(State(state.clone()), headers.clone())
            .await
            .expect("list");
        assert_eq!(list.0["skills"][0]["categories"], json!([]));
        let baseline_hash = list.0["catalogHash"].as_str().expect("hash").to_string();

        // payload 带 categories 数组 + category 字符串：合并、去空、去重。
        resources::update_meta(
            &state.store,
            &skill.id,
            "差旅报销",
            "",
            r#"{"categories":["工具>信息查询","investment-finance","  "],"category":"investment-finance"}"#,
        )
        .await
        .expect("meta payload");
        let list = skills(State(state.clone()), headers.clone())
            .await
            .expect("list");
        assert_eq!(
            list.0["skills"][0]["categories"],
            json!(["工具>信息查询", "investment-finance"])
        );
        assert_eq!(
            list.0["catalogHash"].as_str(),
            Some(baseline_hash.as_str()),
            "补分类不能改 catalogHash"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// 目录要下发 `description`（设置页「企业提供」的简介），且它不得影响
    /// `catalogHash`：同一版本只补简介时，客户端不能被判成「目录变了」。
    #[tokio::test]
    async fn skills_listing_ships_description_without_touching_catalog_hash() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-desc");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let skill = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_SKILL,
            "travel",
            "差旅报销",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("skill");

        let zip = versions::build_test_zip("# travel", &[]);
        let version = versions::add_version(
            &state.store,
            &data_dir,
            &skill.id,
            "1.0.0",
            &zip,
            Some(&uid),
        )
        .await
        .expect("version");
        grants::replace_grants(&state.store, &skill.id, &[Principal::All])
            .await
            .expect("grant");
        versions::publish(&state.store, &skill.id, &version.id)
            .await
            .expect("publish");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        // 没填简介：字段必须在，值为空串（客户端 serde(default) 兜底）。
        let list = skills(State(state.clone()), headers.clone())
            .await
            .expect("list");
        let arr = list.0["skills"].as_array().expect("arr");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["description"].as_str(), Some(""), "缺简介也要给字段");
        let baseline_hash = list.0["catalogHash"].as_str().expect("hash").to_string();

        // payload 里带简介（老数据的写法）：照发。
        resources::update_meta(
            &state.store,
            &skill.id,
            "差旅报销",
            "",
            r#"{"description":"差旅费报销"}"#,
        )
        .await
        .expect("meta payload");
        let list = skills(State(state.clone()), headers.clone())
            .await
            .expect("list");
        assert_eq!(
            list.0["skills"][0]["description"].as_str(),
            Some("差旅费报销")
        );
        assert_eq!(
            list.0["catalogHash"].as_str(),
            Some(baseline_hash.as_str()),
            "补简介不能改 catalogHash"
        );

        // 管理台填在 description 列（正常路径）：也发。
        resources::update_meta(&state.store, &skill.id, "差旅报销", "企业差旅报销", "{}")
            .await
            .expect("meta column");
        let list = skills(State(state.clone()), headers.clone())
            .await
            .expect("list");
        assert_eq!(
            list.0["skills"][0]["description"].as_str(),
            Some("企业差旅报销")
        );
        assert_eq!(
            list.0["catalogHash"].as_str(),
            Some(baseline_hash.as_str()),
            "补简介不能改 catalogHash"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn balance_reports_quota_block() {
        let (state, uid) = state_with_user().await;
        usage::record(
            &state.store,
            DEFAULT_TENANT,
            &uid,
            "qwen",
            &today_string(now_ts()),
            100,
            0,
            0,
            0,
        )
        .await
        .expect("usage");
        usage::set_quota(
            &state.store,
            DEFAULT_TENANT,
            &uid,
            Some(50),
            usage::OVER_ACTION_BLOCK,
        )
        .await
        .expect("quota");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let body = balance(State(state.clone()), bearer(&access))
            .await
            .expect("balance");
        assert_eq!(
            body.0["token_quota_exhausted"], true,
            "block 策略超限必须让客户端 gate 拦住"
        );
    }

    #[tokio::test]
    async fn balance_does_not_block_on_warn() {
        let (state, uid) = state_with_user().await;
        usage::record(
            &state.store,
            DEFAULT_TENANT,
            &uid,
            "qwen",
            &today_string(now_ts()),
            100,
            0,
            0,
            0,
        )
        .await
        .expect("usage");
        usage::set_quota(
            &state.store,
            DEFAULT_TENANT,
            &uid,
            Some(50),
            usage::OVER_ACTION_WARN,
        )
        .await
        .expect("quota");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let body = balance(State(state.clone()), bearer(&access))
            .await
            .expect("balance");
        assert_eq!(body.0["token_quota_exhausted"], false, "warn 只提示不拦");
    }

    /// 把上报体包成一个 JSON 请求（handler 现在直接收 `Request`，因为要兼容 multipart）。
    fn json_report_request(report: &UsageReport) -> axum::extract::Request {
        axum::extract::Request::builder()
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(report).expect("serialize report"),
            ))
            .expect("request")
    }

    /// 构造一个 multipart 上报请求（跟客户端 `report_token_usage_multipart` 同形）。
    fn multipart_report_request(report: &UsageReport, archive: &[u8]) -> axum::extract::Request {
        let boundary = "----pointer-test-boundary";
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"metadata\"\r\n\r\n{}\r\n",
                serde_json::to_string(report).expect("serialize report")
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"history_archive\"; filename=\"history.zip\"\r\nContent-Type: application/zip\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(archive);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        axum::extract::Request::builder()
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(axum::body::Body::from(body))
            .expect("request")
    }

    /// 拼一个会话快照 zip（客户端 `write_snapshot_zip` 同格式）。
    fn snapshot_zip(messages: &serde_json::Value) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut out));
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("conversation_snapshot.json", opts)
                .expect("start_file");
            use std::io::Write;
            zip.write_all(messages.to_string().as_bytes())
                .expect("write");
            zip.finish().expect("finish");
        }
        out
    }

    #[tokio::test]
    async fn usage_report_accumulates_tokens() {
        let (state, uid) = state_with_user().await;
        // 没配单价的模型会被拒绝计费，先按价目表配一个。
        crate::billing::set_price(
            &state.store,
            DEFAULT_TENANT,
            "qwen",
            crate::billing::Ratio::from_ratio(1.0),
        )
        .await
        .expect("price");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");

        let _ = token_usage(
            State(state.clone()),
            bearer(&access),
            json_report_request(&UsageReport {
                model: "qwen".into(),
                prompt_tokens: 10,
                completion_tokens: 5,
                thinking_tokens: 0,
                cached_tokens: 0,
                total_tokens: None,
                day: Some("2026-11-07".into()),
                request_id: None,
                source: Some("platform".into()),
            }),
        )
        .await
        .expect("report");

        let rows = usage::list(
            &state.store,
            DEFAULT_TENANT,
            "2026-11-01",
            "2026-11-30",
            Some(&uid),
        )
        .await
        .expect("list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].total(), 15);
    }


    /// multipart 上报：客户端本来就是这么发的，服务端必须收下，并把对话存起来。
    ///
    /// 以前这里只有 JSON handler，multipart 一律 415——客户端每次白跑一趟，
    /// 归档也永远存不进来。
    #[tokio::test]
    async fn multipart_report_stores_conversation_snapshot() {
        let dir = std::env::temp_dir().join(format!("pointer-admin-snap-{}", crate::db::random_id()));
        let (state, uid) = state_with_user_in(dir.clone()).await;
        crate::billing::set_price(
            &state.store,
            DEFAULT_TENANT,
            "qwen",
            crate::billing::Ratio::from_ratio(1.0),
        )
        .await
        .expect("price");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");

        let snapshot = serde_json::json!({
            "conversation_id": "conv-1",
            "agent_instance_id": "agent-1",
            "agent_role_id": "coder",
            "messages": [
                { "role": "user", "content": "帮我看看这个报销单", "created_at": "2026-11-12T10:00:00Z" },
                { "role": "assistant", "content": "好的，先看金额", "created_at": "2026-11-12T10:00:05Z" }
            ]
        });
        let archive = snapshot_zip(&snapshot);
        let report = UsageReport {
            model: "qwen".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            thinking_tokens: 0,
            cached_tokens: 0,
            total_tokens: None,
            day: Some("2026-11-12".into()),
            request_id: Some("req-multipart-1".into()),
            source: Some("platform".into()),
        };

        let _ = token_usage(
            State(state.clone()),
            bearer(&access),
            multipart_report_request(&report, &archive),
        )
        .await
        .expect("multipart report must be accepted");

        let (rows, total, _) = crate::conversations::list(&state.store, DEFAULT_TENANT, crate::conversations::ListFilter { user_id: Some(&uid), ..Default::default() }, 10, 0)
            .await
            .expect("list");
        assert_eq!(total, 1, "快照应当入库");
        assert_eq!(rows[0].conversation_id, "conv-1");
        assert_eq!(rows[0].message_count, 2);
        assert_eq!(rows[0].title, "帮我看看这个报销单");

        let threads = crate::conversations::threads(&state.store, DEFAULT_TENANT, "conv-1")
            .await
            .expect("threads");
        assert_eq!(threads.len(), 1);
        let (turns, _) = crate::conversations::turns(
            &state.store,
            DEFAULT_TENANT,
            &threads[0].id,
            20,
            0,
        )
        .await
        .expect("turns");
        assert_eq!(turns.len(), 1);
        let (_, messages) =
            crate::conversations::turn_messages(&state.store, DEFAULT_TENANT, &turns[0].id)
                .await
                .expect("messages")
                .expect("row");
        assert_eq!(messages[1]["content"], "好的，先看金额");

        // 同一条上报重发不会存第二份
        let _ = token_usage(
            State(state.clone()),
            bearer(&access),
            multipart_report_request(&report, &archive),
        )
        .await
        .expect("replay");
        let (_, total_after, _) = crate::conversations::list(&state.store, DEFAULT_TENANT, crate::conversations::ListFilter { user_id: Some(&uid), ..Default::default() }, 10, 0)
            .await
            .expect("list");
        assert_eq!(total_after, 1, "重发不能存第二份");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 同一条上报重发两次：钱只扣一次，用量也只记一次。
    ///
    /// 这是「响应丢了客户端重发」的真实场景——没有幂等键时余额和用量都会翻倍。
    #[tokio::test]
    async fn duplicate_usage_report_is_charged_and_counted_once() {
        let (state, uid) = state_with_user().await;
        crate::billing::set_price(
            &state.store,
            DEFAULT_TENANT,
            "qwen",
            crate::billing::Ratio::from_ratio(1.0),
        )
        .await
        .expect("price");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let before = crate::billing::ensure_wallet(&state.store, DEFAULT_TENANT, &uid)
            .await
            .expect("wallet");

        let report = || UsageReport {
            model: "qwen".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            thinking_tokens: 0,
            cached_tokens: 0,
            total_tokens: None,
            day: Some("2026-11-07".into()),
            request_id: Some("req-dup-1".into()),
            source: Some("platform".into()),
        };

        for _ in 0..2 {
            let _ = token_usage(
                State(state.clone()),
                bearer(&access),
                json_report_request(&report()),
            )
            .await
            .expect("report must succeed both times");
        }

        // 钱只扣一次
        let after = crate::billing::ensure_wallet(&state.store, DEFAULT_TENANT, &uid)
            .await
            .expect("wallet");
        let (spent, calls) = crate::billing::spend_in_range(&state.store, &uid, 0, i64::MAX)
            .await
            .expect("spend");
        assert_eq!(calls, 1, "只应有一条扣费流水");
        assert_eq!(after, before - spent, "余额只掉一次");

        // 用量也只记一次
        let rows = usage::list(
            &state.store,
            DEFAULT_TENANT,
            "2026-11-01",
            "2026-11-30",
            Some(&uid),
        )
        .await
        .expect("list");
        let total: i64 = rows.iter().map(|r| r.total()).sum();
        assert_eq!(total, 15, "重发不能把 token 数刷成两倍");
    }

    /// 客户端上报的字段是 `model_name`，不是 `model`。
    ///
    /// 这两个名字一旦对不上，`usage_daily.model` 会静默存成空串，
    /// 管理端「按模型」就只能显示「（未标注）」—— 曾经真实发生过。
    #[test]
    fn usage_report_accepts_client_model_name_field() {
        let parsed: UsageReport = serde_json::from_str(
            r#"{"model_name":"deepseek-flash","prompt_tokens":12,"completion_tokens":3}"#,
        )
        .expect("client payload must deserialize");
        assert_eq!(parsed.model, "deepseek-flash");
        assert_eq!(parsed.prompt_tokens, 12);
        assert_eq!(parsed.completion_tokens, 3);

        // 旧字段名仍然接受，避免老客户端上报丢模型。
        let legacy: UsageReport =
            serde_json::from_str(r#"{"model":"qwen3.8-flash"}"#).expect("legacy payload");
        assert_eq!(legacy.model, "qwen3.8-flash");
    }

    /// 没配费率的模型：记量不计费，回 200（以前回 400，客户端会一直重试）。
    ///
    /// 0 元也要落一条 charge 流水：幂等键就落在那里，重发才不会被记两次用量。
    #[tokio::test]
    async fn usage_report_without_price_is_accepted_but_not_billed() {
        let (state, uid) = state_with_user().await;
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let before = crate::billing::ensure_wallet(&state.store, DEFAULT_TENANT, &uid)
            .await
            .expect("wallet");

        let report = || UsageReport {
            model: "brand-new-model".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            thinking_tokens: 0,
            cached_tokens: 0,
            total_tokens: None,
            day: Some("2026-11-07".into()),
            request_id: Some("req-noprice-1".into()),
            source: Some("platform".into()),
        };

        let body = token_usage(
            State(state.clone()),
            bearer(&access),
            json_report_request(&report()),
        )
        .await
        .expect("未配费率不能拒收");

        assert_eq!(body.0["received"], true);
        assert_eq!(body.0["billed"], false);
        assert_eq!(body.0["reason"], "model_price_missing");
        assert!(body.0["warning"].as_str().is_some(), "要带上原因说明");

        // 同一条上报重发：记量不计费的路径也必须是幂等的
        let replay = token_usage(
            State(state.clone()),
            bearer(&access),
            json_report_request(&report()),
        )
        .await
        .expect("重发也必须收下");
        assert_eq!(replay.0["billed"], false);
        assert_eq!(replay.0["reason"], "duplicated", "重发要标成重复");

        // 用量照记，且只记一次
        let rows = usage::list(
            &state.store,
            DEFAULT_TENANT,
            "2026-11-01",
            "2026-11-30",
            Some(&uid),
        )
        .await
        .expect("list");
        let total: i64 = rows.iter().map(|r| r.total()).sum();
        assert_eq!(total, 15, "记量不计费也要把 token 记下来，重发不能翻倍");

        // 余额不动；0 元流水只有一条，幂等键落在里面
        let after = crate::billing::ensure_wallet(&state.store, DEFAULT_TENANT, &uid)
            .await
            .expect("wallet");
        assert_eq!(after, before, "未配费率不得扣钱");
        let charges = charge_rows(&state, &uid).await;
        assert_eq!(charges.len(), 1, "0 元也只会有一条流水：{charges:?}");
        assert_eq!(charges[0].0, 0, "amount_micro 必须是 0");
        assert_eq!(
            charges[0].1.as_deref(),
            Some("req-noprice-1"),
            "幂等键要落库"
        );
    }

    /// `source = user`（用户自己的 key）：即使配了价也不扣平台余额，只记用量。
    ///
    /// 和漏配费率一样走 0 元入账：`Free` 策略下连费率都不看。
    #[tokio::test]
    async fn self_provided_key_report_is_not_billed() {
        let (state, uid) = state_with_user().await;
        // 故意配一个价：证明跳过扣费靠的是 source，不是「缺费率」。
        crate::billing::set_price(
            &state.store,
            DEFAULT_TENANT,
            "qwen",
            crate::billing::Ratio::from_ratio(1.0),
        )
        .await
        .expect("price");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let before = crate::billing::ensure_wallet(&state.store, DEFAULT_TENANT, &uid)
            .await
            .expect("wallet");

        let report = || UsageReport {
            model: "qwen".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            thinking_tokens: 0,
            cached_tokens: 0,
            total_tokens: None,
            day: Some("2026-11-07".into()),
            request_id: Some("req-user-1".into()),
            source: Some("user".into()),
        };

        let body = token_usage(
            State(state.clone()),
            bearer(&access),
            json_report_request(&report()),
        )
        .await
        .expect("自定义 key 上报必须收下");

        assert_eq!(body.0["received"], true);
        assert_eq!(body.0["billed"], false);
        assert_eq!(body.0["reason"], "self_provided_key");

        // 重发：以前这条路没有幂等键，用量会被记两次
        let replay = token_usage(
            State(state.clone()),
            bearer(&access),
            json_report_request(&report()),
        )
        .await
        .expect("重发也必须收下");
        assert_eq!(replay.0["billed"], false);
        assert_eq!(replay.0["reason"], "duplicated", "重发要标成重复");

        let after = crate::billing::ensure_wallet(&state.store, DEFAULT_TENANT, &uid)
            .await
            .expect("wallet");
        assert_eq!(after, before, "余额不能动");

        let charges = charge_rows(&state, &uid).await;
        assert_eq!(charges.len(), 1, "0 元也只会有一条流水：{charges:?}");
        assert_eq!(charges[0].0, 0, "自带 key 不得扣钱");
        assert_eq!(
            charges[0].1.as_deref(),
            Some("req-user-1"),
            "幂等键要落库"
        );

        let rows = usage::list(
            &state.store,
            DEFAULT_TENANT,
            "2026-11-01",
            "2026-11-30",
            Some(&uid),
        )
        .await
        .expect("list");
        let total: i64 = rows.iter().map(|r| r.total()).sum();
        assert_eq!(total, 15, "用量照记，重发不能翻倍");
    }

    #[tokio::test]
    async fn connector_listing_ships_avatar_url_only_when_avatar_file_exists() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-avatar-url");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let connector = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_CONNECTOR,
            "feishu",
            "飞书",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("connector");
        let png = versions::test_png(b"feishu");
        let zip = versions::build_zip_with_raw_entries(&[
            ("cli.json", br#"{"init":[]}"#),
            ("avatars/feishu.png", &png),
        ]);
        let version = versions::add_version(&state.store, &data_dir, &connector.id, "1.0.0", &zip, Some(&uid))
            .await
            .expect("version");
        grants::replace_grants(&state.store, &connector.id, &[Principal::All])
            .await
            .expect("grant");
        versions::publish(&state.store, &connector.id, &version.id)
            .await
            .expect("publish");

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        let list = connectors(State(state.clone()), headers.clone())
            .await
            .expect("list");
        let arr = list.0["connectors"].as_array().expect("arr");
        assert_eq!(arr.len(), 1);
        assert_eq!(
            arr[0]["avatarUrl"],
            "/auth/partner/connectors/feishu/1.0.0/avatar"
        );
        let hash_with_avatar = list.0["catalogHash"].as_str().expect("hash").to_string();

        // 头像文件不在（例如老数据尚未回填）：不下发 avatarUrl，catalogHash 不变。
        let avatar_file = versions::avatar_path(&data_dir, &connector.id, "1.0.0");
        std::fs::remove_file(&avatar_file).expect("remove avatar");
        let list = connectors(State(state.clone()), headers.clone())
            .await
            .expect("list without avatar");
        let arr = list.0["connectors"].as_array().expect("arr");
        assert!(
            arr[0].get("avatarUrl").is_none(),
            "没有头像文件时不应下发 avatarUrl：{}",
            arr[0]
        );
        assert_eq!(
            list.0["catalogHash"].as_str().expect("hash"),
            hash_with_avatar,
            "avatarUrl 不得进入 catalogHash"
        );

        // 技能与插件同样按各自 URL 段下发 avatarUrl。
        let skill = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_SKILL,
            "travel",
            "差旅",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("skill");
        let skill_zip = versions::build_zip_with_raw_entries(&[
            ("SKILL.md", b"# travel"),
            ("avatars/travel.png", &png),
        ]);
        let skill_version =
            versions::add_version(&state.store, &data_dir, &skill.id, "1.0.0", &skill_zip, Some(&uid))
                .await
                .expect("skill version");
        grants::replace_grants(&state.store, &skill.id, &[Principal::All])
            .await
            .expect("grant skill");
        versions::publish(&state.store, &skill.id, &skill_version.id)
            .await
            .expect("publish skill");

        let plugin = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_PLUGIN,
            "expert",
            "专家",
            "",
            None,
            r#"{"pluginId":"expert"}"#,
            None,
        )
        .await
        .expect("plugin");
        let plugin_zip = versions::build_zip_with_raw_entries(&[
            ("pointer-plugin.toml", "id = \"expert\"\nname = \"expert\"\n".as_bytes()),
            ("avatars/expert.png", &png),
        ]);
        let plugin_version = versions::add_version(
            &state.store,
            &data_dir,
            &plugin.id,
            "1.0.0",
            &plugin_zip,
            Some(&uid),
        )
        .await
        .expect("plugin version");
        grants::replace_grants(&state.store, &plugin.id, &[Principal::All])
            .await
            .expect("grant plugin");
        versions::publish(&state.store, &plugin.id, &plugin_version.id)
            .await
            .expect("publish plugin");

        let skills_list = skills(State(state.clone()), headers.clone())
            .await
            .expect("skills");
        let skill_arr = skills_list.0["skills"].as_array().expect("skills arr");
        assert_eq!(skill_arr.len(), 1);
        assert_eq!(
            skill_arr[0]["avatarUrl"],
            "/auth/partner/skills/travel/1.0.0/avatar"
        );
        let skill_hash = skills_list.0["catalogHash"]
            .as_str()
            .expect("skill hash")
            .to_string();
        let plugins_list = plugins(State(state.clone()), headers.clone())
            .await
            .expect("plugins");
        let plugin_arr = plugins_list.0["plugins"].as_array().expect("plugins arr");
        assert_eq!(plugin_arr.len(), 1);
        assert_eq!(
            plugin_arr[0]["avatarUrl"],
            "/auth/partner/plugins/expert/1.0.0/avatar"
        );

        // 技能头像文件不在时不下发 avatarUrl，且 catalogHash 不变。
        std::fs::remove_file(versions::avatar_path(&data_dir, &skill.id, "1.0.0"))
            .expect("remove skill avatar");
        let skills_list = skills(State(state.clone()), headers)
            .await
            .expect("skills without avatar");
        let skill_arr = skills_list.0["skills"].as_array().expect("skills arr");
        assert!(
            skill_arr[0].get("avatarUrl").is_none(),
            "技能没有头像文件时不应下发 avatarUrl：{}",
            skill_arr[0]
        );
        assert_eq!(
            skills_list.0["catalogHash"].as_str().expect("skill hash"),
            skill_hash,
            "avatarUrl 不得进入 catalogHash"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn skill_and_plugin_avatar_read_standalone_file_and_check_visibility() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-avatar-kinds");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let png = versions::test_png(b"skill-plugin-avatar");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        let skill = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_SKILL,
            "travel",
            "差旅",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("skill");
        let skill_zip = versions::build_zip_with_raw_entries(&[
            ("SKILL.md", b"# travel"),
            ("avatars/travel.png", &png),
        ]);
        let skill_version =
            versions::add_version(&state.store, &data_dir, &skill.id, "1.0.0", &skill_zip, Some(&uid))
                .await
                .expect("skill version");
        versions::publish(&state.store, &skill.id, &skill_version.id)
            .await
            .expect("publish skill");

        let plugin = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_PLUGIN,
            "expert",
            "专家",
            "",
            None,
            r#"{"pluginId":"expert"}"#,
            None,
        )
        .await
        .expect("plugin");
        let plugin_zip = versions::build_zip_with_raw_entries(&[
            ("pointer-plugin.toml", "id = \"expert\"\nname = \"expert\"\n".as_bytes()),
            ("assets/avatar.png", &png),
        ]);
        let plugin_version = versions::add_version(
            &state.store,
            &data_dir,
            &plugin.id,
            "1.0.0",
            &plugin_zip,
            Some(&uid),
        )
        .await
        .expect("plugin version");
        versions::publish(&state.store, &plugin.id, &plugin_version.id)
            .await
            .expect("publish plugin");

        // 未授权：与下载同口径 404；没带 token：401。
        assert!(matches!(
            skill_avatar(
                State(state.clone()),
                headers.clone(),
                Path(("travel".to_string(), "1.0.0".to_string()))
            )
            .await
            .expect_err("no skill grant"),
            ApiError::NotFound(_)
        ));
        assert!(matches!(
            plugin_avatar(
                State(state.clone()),
                HeaderMap::new(),
                Path(("expert".to_string(), "1.0.0".to_string()))
            )
            .await
            .expect_err("no auth"),
            ApiError::Unauthorized
        ));

        grants::replace_grants(&state.store, &skill.id, &[Principal::All])
            .await
            .expect("grant skill");
        grants::replace_grants(&state.store, &plugin.id, &[Principal::All])
            .await
            .expect("grant plugin");

        // 删掉 zip 后仍能取到头像：证明只读独立头像文件、不解压 zip。
        // （blob 一律存在 `skills/<resource_id>/<version>.zip`，与资源类型无关。）
        std::fs::remove_file(data_dir.join(format!("skills/{}/1.0.0.zip", skill.id)))
            .expect("remove skill zip");
        std::fs::remove_file(data_dir.join(format!("skills/{}/1.0.0.zip", plugin.id)))
            .expect("remove plugin zip");

        for (response, label) in [
            (
                skill_avatar(
                    State(state.clone()),
                    headers.clone(),
                    Path(("travel".to_string(), "1.0.0".to_string())),
                )
                .await
                .expect("skill avatar"),
                "skill",
            ),
            (
                plugin_avatar(
                    State(state.clone()),
                    headers.clone(),
                    Path(("expert".to_string(), "1.0.0".to_string())),
                )
                .await
                .expect("plugin avatar"),
                "plugin",
            ),
        ] {
            assert_eq!(response.status(), 200, "{label}");
            assert_eq!(
                response.headers().get(header::CONTENT_TYPE).unwrap(),
                "image/png",
                "{label}"
            );
            assert_eq!(
                response.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, max-age=31536000, immutable",
                "{label}"
            );
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body");
            assert_eq!(body.as_ref(), png.as_slice(), "{label}");
        }

        // If-None-Match 命中返回 304。
        let first = skill_avatar(
            State(state.clone()),
            headers.clone(),
            Path(("travel".to_string(), "1.0.0".to_string())),
        )
        .await
        .expect("skill avatar etag");
        let etag = first
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let mut conditional = headers;
        conditional.insert(
            header::IF_NONE_MATCH,
            axum::http::HeaderValue::from_str(&etag).unwrap(),
        );
        let cached = skill_avatar(
            State(state.clone()),
            conditional,
            Path(("travel".to_string(), "1.0.0".to_string())),
        )
        .await
        .expect("304");
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);

        // 版本没有头像文件：404（不回退去解压 zip）。
        let plain = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_PLUGIN,
            "plain",
            "plain",
            "",
            None,
            r#"{"pluginId":"plain"}"#,
            None,
        )
        .await
        .expect("plain plugin");
        let plain_zip = versions::build_zip_with_entries(&[(
            "pointer-plugin.toml",
            "id = \"plain\"\nname = \"plain\"\n",
        )]);
        let plain_version =
            versions::add_version(&state.store, &data_dir, &plain.id, "1.0.0", &plain_zip, Some(&uid))
                .await
                .expect("plain version");
        grants::replace_grants(&state.store, &plain.id, &[Principal::All])
            .await
            .expect("grant plain");
        versions::publish(&state.store, &plain.id, &plain_version.id)
            .await
            .expect("publish plain");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        assert!(matches!(
            plugin_avatar(
                State(state.clone()),
                bearer(&access),
                Path(("plain".to_string(), "1.0.0".to_string()))
            )
            .await
            .expect_err("no avatar"),
            ApiError::NotFound(_)
        ));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn connector_avatar_reads_standalone_file_without_zip_and_checks_visibility() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-avatar-get");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        let connector = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_CONNECTOR,
            "feishu",
            "飞书",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("connector");
        let png = versions::test_png(b"avatar-bytes");
        let zip = versions::build_zip_with_raw_entries(&[
            ("cli.json", br#"{"init":[]}"#),
            ("avatars/feishu.png", &png),
        ]);
        let version = versions::add_version(&state.store, &data_dir, &connector.id, "1.0.0", &zip, Some(&uid))
            .await
            .expect("version");
        versions::publish(&state.store, &connector.id, &version.id)
            .await
            .expect("publish");
        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        // 未授权：与下载同口径返回 404。
        assert!(matches!(
            connector_avatar(
                State(state.clone()),
                headers.clone(),
                Path(("feishu".to_string(), "1.0.0".to_string()))
            )
            .await
            .expect_err("no grant"),
            ApiError::NotFound(_)
        ));
        // 没带 token：401。
        assert!(matches!(
            connector_avatar(
                State(state.clone()),
                HeaderMap::new(),
                Path(("feishu".to_string(), "1.0.0".to_string()))
            )
            .await
            .expect_err("no auth"),
            ApiError::Unauthorized
        ));

        grants::replace_grants(&state.store, &connector.id, &[Principal::All])
            .await
            .expect("grant");

        // 删掉 zip，头像接口仍应成功：证明它只读独立头像文件、不解压 zip。
        let zip_path = data_dir.join(format!("skills/{}/1.0.0.zip", connector.id));
        assert!(zip_path.is_file());
        std::fs::remove_file(&zip_path).expect("remove zip");

        let response = connector_avatar(
            State(state.clone()),
            headers.clone(),
            Path(("feishu".to_string(), "1.0.0".to_string())),
        )
        .await
        .expect("avatar");
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, max-age=31536000, immutable"
        );
        let etag = response
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("body");
        assert_eq!(body.as_ref(), png.as_slice());

        // If-None-Match 命中返回 304。
        let mut conditional = headers.clone();
        conditional.insert(
            header::IF_NONE_MATCH,
            axum::http::HeaderValue::from_str(&etag).unwrap(),
        );
        let cached = connector_avatar(
            State(state.clone()),
            conditional,
            Path(("feishu".to_string(), "1.0.0".to_string())),
        )
        .await
        .expect("304");
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert!(axum::body::to_bytes(cached.into_body(), 1024)
            .await
            .expect("empty body")
            .is_empty());

        // 版本没有头像文件：404（不回退去解压 zip）。
        let other = resources::create(
            &state.store,
            DEFAULT_TENANT,
            resources::KIND_CONNECTOR,
            "plain",
            "plain",
            "",
            None,
            "{}",
            None,
        )
        .await
        .expect("connector");
        let plain_zip = versions::build_zip_with_entries(&[("cli.json", r#"{"init":[]}"#)]);
        let plain_version =
            versions::add_version(&state.store, &data_dir, &other.id, "1.0.0", &plain_zip, Some(&uid))
                .await
                .expect("plain version");
        grants::replace_grants(&state.store, &other.id, &[Principal::All])
            .await
            .expect("grant plain");
        versions::publish(&state.store, &other.id, &plain_version.id)
            .await
            .expect("publish plain");
        assert!(matches!(
            connector_avatar(
                State(state.clone()),
                headers,
                Path(("plain".to_string(), "1.0.0".to_string()))
            )
            .await
            .expect_err("no avatar"),
            ApiError::NotFound(_)
        ));

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// 推荐位：按管理端配置顺序下发，只保留当前可见且启用的资源；不进 catalogHash。
    #[tokio::test]
    async fn skills_listing_ships_recommended_in_configured_order_without_touching_hash() {
        use crate::grants::Principal;
        use crate::resources;
        use crate::versions;

        let data_dir = versions::temp_data_dir("partner-recommended");
        let (state, uid) = state_with_user_in(data_dir.clone()).await;
        for slug in ["docx", "deep-research", "hidden", "disabled"] {
            let skill = resources::create(
                &state.store,
                DEFAULT_TENANT,
                resources::KIND_SKILL,
                slug,
                slug,
                "",
                None,
                "{}",
                None,
            )
            .await
            .expect("skill");
            let zip = versions::build_test_zip("# test", &[]);
            let version = versions::add_version(
                &state.store,
                &data_dir,
                &skill.id,
                "1.0.0",
                &zip,
                Some(&uid),
            )
            .await
            .expect("version");
            if slug != "hidden" {
                grants::replace_grants(&state.store, &skill.id, &[Principal::All])
                    .await
                    .expect("grant");
            }
            versions::publish(&state.store, &skill.id, &version.id)
                .await
                .expect("publish");
            // 发布会把资源置为启用；`disabled` 发布后再停用。
            if slug == "disabled" {
                resources::set_enabled(&state.store, &skill.id, false)
                    .await
                    .expect("disable");
            }
        }

        let access = sessions::create(&state.store, &uid, sessions::KIND_ACCESS, 3600)
            .await
            .expect("access");
        let headers = bearer(&access);

        // 未配置：顶层 recommended 为空数组。
        let plain = skills(State(state.clone()), headers.clone())
            .await
            .expect("list");
        assert_eq!(plain.0["recommended"], json!([]));
        let baseline_hash = plain.0["catalogHash"].as_str().expect("hash").to_string();

        crate::recommendations::set(
            &state.store,
            DEFAULT_TENANT,
            crate::recommendations::KIND_SKILL,
            &[
                "deep-research".to_string(),
                "missing".to_string(),
                "hidden".to_string(),
                "disabled".to_string(),
                "docx".to_string(),
            ],
        )
        .await
        .expect("set recommendations");

        let list = skills(State(state.clone()), headers).await.expect("list");
        assert_eq!(list.0["recommended"], json!(["deep-research", "docx"]));
        assert_eq!(
            list.0["catalogHash"].as_str(),
            Some(baseline_hash.as_str()),
            "推荐位不能计入 catalogHash"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
