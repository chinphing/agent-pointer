use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use std::sync::Arc;

use crate::gateway::ChannelGateway;
use crate::traits::{WebhookContext, WebhookResponse};
use crate::webhook::guards::WebhookGuards;

pub struct WebhookState {
    pub gateway: Arc<ChannelGateway>,
    pub guards: WebhookGuards,
}

#[derive(serde::Deserialize, Default)]
pub struct WebhookQuery {
    #[serde(default)]
    pub msg_signature: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub echostr: String,
}

pub async fn handle_channel_webhook(
    State(state): State<Arc<WebhookState>>,
    Path((channel, token)): Path<(String, String)>,
    Query(query): Query<WebhookQuery>,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let rate_key = format!("{channel}:{token}");
    if !state.guards.check_rate(&rate_key) {
        log::warn!(
            "webhook rate limited channel={channel} token={}",
            mask_token(&token)
        );
        return (StatusCode::TOO_MANY_REQUESTS, "rate limited").into_response();
    }
    if !WebhookGuards::check_body_size(body.len()) {
        log::warn!(
            "webhook body too large channel={channel} token={}",
            mask_token(&token)
        );
        return (StatusCode::PAYLOAD_TOO_LARGE, "body too large").into_response();
    }

    let Some((owner, account_id, account)) = state.gateway.resolve_webhook_token(&channel, &token)
    else {
        log::warn!(
            "webhook unknown token channel={channel} token={}",
            mask_token(&token)
        );
        return (StatusCode::NOT_FOUND, "unknown webhook").into_response();
    };
    if !account.enabled {
        return (StatusCode::SERVICE_UNAVAILABLE, "account disabled").into_response();
    }

    let plugin = match state.gateway.registry().get(&channel) {
        Some(p) => p,
        None => return (StatusCode::NOT_FOUND, "unknown channel").into_response(),
    };

    let query_str = build_query_string(&query);
    let ctx = WebhookContext {
        channel: plugin.channel_id(),
        account_id: &account_id,
        account: &account,
        headers: &headers,
        raw_body: &body,
        method: method.as_str(),
        query: &query_str,
    };

    let response = match plugin.webhook.handle_webhook(ctx).await {
        Ok(resp) => resp,
        Err(e) => {
            log::error!(
                "webhook handler error channel={channel} owner={} account={account_id}: {e:#}",
                owner.as_str()
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "handler error").into_response();
        }
    };

    if response.status >= 400 {
        log::warn!(
            "webhook rejected channel={channel} token={} owner={} account={account_id} status={}",
            mask_token(&token),
            owner.as_str(),
            response.status
        );
        return into_axum(response);
    }

    // Only process inbound after platform verification succeeded. Replayed
    // signed requests are acknowledged but never dispatched twice.
    let replay = webhook_replay_key(&channel, &token, &query, &headers, method.as_str());
    if !replay.is_empty() && !state.guards.check_replay(&replay) {
        log::warn!(
            "webhook replay dropped channel={channel} token={} owner={} account={account_id}",
            mask_token(&token),
            owner.as_str()
        );
        return into_axum(response);
    }

    let inbound = crate::webhook::payload::parse_inbound_payload(
        &owner,
        &channel,
        &body,
        &account_id,
        &account,
        &plugin,
    );

    if let Some(msg) = inbound {
        let gateway = state.gateway.clone();
        tokio::spawn(async move {
            if let Err(e) = gateway.process_inbound(&owner, msg).await {
                log::error!("channel process_inbound failed: {e:#}");
            }
        });
    }

    into_axum(response)
}

fn into_axum(resp: WebhookResponse) -> axum::response::Response {
    let mut builder = axum::response::Response::builder().status(resp.status);
    if !resp.content_type.is_empty() {
        builder = builder.header(axum::http::header::CONTENT_TYPE, resp.content_type);
    }
    builder
        .body(axum::body::Body::from(resp.body))
        .unwrap()
        .into_response()
}

pub fn webhook_replay_key(
    channel: &str,
    token: &str,
    query: &WebhookQuery,
    headers: &HeaderMap,
    method: &str,
) -> String {
    if !method.eq_ignore_ascii_case("POST") {
        return String::new();
    }
    let nonce = if !query.nonce.is_empty() {
        query.nonce.clone()
    } else {
        header_str(headers, "x-lark-request-nonce")
    };
    let timestamp = if !query.timestamp.is_empty() {
        query.timestamp.clone()
    } else {
        header_str(headers, "x-lark-request-timestamp")
    };
    let signature = if !query.msg_signature.is_empty() {
        query.msg_signature.clone()
    } else {
        let lark = header_str(headers, "x-lark-signature");
        if !lark.is_empty() {
            lark
        } else {
            header_str(headers, "sign")
        }
    };
    if nonce.is_empty() && signature.is_empty() {
        return String::new();
    }
    format!("{channel}:{token}:{nonce}:{timestamp}:{signature}")
}

fn header_str(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn mask_token(token: &str) -> String {
    if token.len() <= 6 {
        "***".to_string()
    } else {
        format!("{}…", &token[..6])
    }
}

fn build_query_string(q: &WebhookQuery) -> String {
    let mut parts = Vec::new();
    if !q.msg_signature.is_empty() {
        parts.push(format!("msg_signature={}", q.msg_signature));
    }
    if !q.timestamp.is_empty() {
        parts.push(format!("timestamp={}", q.timestamp));
    }
    if !q.nonce.is_empty() {
        parts.push(format!("nonce={}", q.nonce));
    }
    if !q.echostr.is_empty() {
        parts.push(format!("echostr={}", q.echostr));
    }
    parts.join("&")
}
