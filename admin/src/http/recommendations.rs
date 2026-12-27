//! 推荐位配置 API：管理端为技能 / 专家各维护一份有序 slug 清单。
//!
//! 载荷字段名与客户端目录对齐：`skills` 对应资源 `skill`，`experts` 对应 `plugin`。

use axum::extract::State;
use axum::Extension;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::{self, AuditInput};
use crate::http::auth::AdminAuth;
use crate::http::error::ApiResult;
use crate::recommendations;
use crate::state::Shared;

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct RecommendationsBody {
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub experts: Vec<String>,
}

fn view(recs: recommendations::Recommendations) -> Value {
    json!({ "skills": recs.skills, "experts": recs.experts })
}

/// `GET /api/admin/recommendations`
pub async fn get_recommendations(
    State(state): State<Shared>,
    Extension(_auth): Extension<AdminAuth>,
) -> ApiResult<Json<Value>> {
    let recs = recommendations::get_all(&state.store, &state.config.tenant_id).await?;
    Ok(Json(view(recs)))
}

/// `PUT /api/admin/recommendations`
pub async fn set_recommendations(
    State(state): State<Shared>,
    Extension(auth): Extension<AdminAuth>,
    Json(body): Json<RecommendationsBody>,
) -> ApiResult<Json<Value>> {
    let tenant_id = &state.config.tenant_id;
    let before = recommendations::get_all(&state.store, tenant_id).await?;
    let after = recommendations::set_all(
        &state.store,
        tenant_id,
        &body.skills,
        &body.experts,
    )
    .await?;

    let before_json = serde_json::to_string(&view(before)).unwrap_or_default();
    let after_json = serde_json::to_string(&view(after.clone())).unwrap_or_default();
    audit::record(
        &state.store,
        tenant_id,
        AuditInput {
            actor_user_id: Some(&auth.user.id),
            actor_name: &auth.user.display_name,
            action: "recommendation.update",
            target_type: "recommendation",
            target_id: "recommendations",
            before_json: Some(&before_json),
            after_json: Some(&after_json),
        },
    )
    .await?;

    Ok(Json(view(after)))
}
