//! OAuth 2.0 授权码 + PKCE、设备授权（连接器），以及 partner 接口。

pub mod authorize;
pub mod clients;
pub mod code;
pub mod device;
pub mod partner;
pub mod token;



use axum::routing::{get, post};
use axum::Router;

use crate::state::Shared;

pub fn router() -> Router<Shared> {
    Router::new()
        .route(
            "/oauth/authorize",
            get(authorize::page).post(authorize::submit),
        )
        // 设备授权（RFC 8628）：连接器发码 / 用户确认 / 轮询换 token。
        .route("/oauth/device", get(device::page))
        .route("/oauth/device/login", post(device::login))
        .route("/oauth/device/decision", post(device::decision))
        .route("/oauth/device/code", post(device::device_code))
        .route("/oauth/device/token", post(device::device_token))
        .route("/auth/oauth/exchange-code", post(token::exchange_code))
        .route("/auth/app/token", post(token::app_token))
        .route("/auth/app/logout", post(token::app_logout))
        .route("/auth/partner/llm-credentials", get(partner::llm_credentials))
        .route("/auth/partner/balance", get(partner::balance))
        .route("/auth/partner/token-usage", post(partner::token_usage))
        .route("/auth/partner/skills", get(partner::skills))
        .route(
            "/auth/partner/skills/:slug/:version/download",
            get(partner::download_skill),
        )
        .route(
            "/auth/partner/skills/:slug/:version/avatar",
            get(partner::skill_avatar),
        )
        .route("/auth/partner/plugins", get(partner::plugins))
        .route(
            "/auth/partner/plugins/:slug/:version/download",
            get(partner::download_plugin),
        )
        .route(
            "/auth/partner/plugins/:slug/:version/avatar",
            get(partner::plugin_avatar),
        )
        .route("/auth/partner/connectors", get(partner::connectors))
        .route(
            "/auth/partner/connectors/:slug/:version/download",
            get(partner::download_connector),
        )
        .route(
            "/auth/partner/connectors/:slug/:version/avatar",
            get(partner::connector_avatar),
        )
        .route("/auth/me", get(partner::me))
}
