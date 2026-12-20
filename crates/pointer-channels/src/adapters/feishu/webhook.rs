use async_trait::async_trait;
use serde_json::Value;

use crate::crypto::{
    constant_time_eq, feishu_decode_event_body, feishu_webhook_signature,
};
use crate::adapters::feishu::parse::parse_feishu_event;
use crate::traits::{
    ChannelWebhookAdapter, WebhookContext, WebhookResponse,
};
use crate::webhook::guards::{is_timestamp_fresh_secs, MAX_TIMESTAMP_SKEW_SECS};

pub struct FeishuWebhook;

#[async_trait]
impl ChannelWebhookAdapter for FeishuWebhook {
    fn channel_id(&self) -> crate::traits::ChannelId {
        "feishu"
    }

    async fn handle_webhook(&self, ctx: WebhookContext<'_>) -> anyhow::Result<WebhookResponse> {
        let raw = std::str::from_utf8(ctx.raw_body).unwrap_or("");
        let encrypt_key = ctx.account.encrypt_key.trim();
        if !encrypt_key.is_empty() {
            let timestamp = header_str(ctx.headers, "x-lark-request-timestamp");
            let nonce = header_str(ctx.headers, "x-lark-request-nonce");
            let signature = header_str(ctx.headers, "x-lark-signature");
            if timestamp.is_empty() || nonce.is_empty() || signature.is_empty() {
                return Ok(json_response(401, r#"{"error":"missing signature headers"}"#));
            }
            if !is_timestamp_fresh_secs(&timestamp, MAX_TIMESTAMP_SKEW_SECS) {
                log::warn!(
                    "feishu webhook stale timestamp account={} timestamp={timestamp}",
                    ctx.account_id
                );
                return Ok(json_response(401, r#"{"error":"stale timestamp"}"#));
            }
            let computed = feishu_webhook_signature(&timestamp, &nonce, encrypt_key, raw);
            if !constant_time_eq(&computed, &signature) {
                log::warn!("feishu webhook invalid signature account={}", ctx.account_id);
                return Ok(text_response(401, "Invalid signature"));
            }
        }

        let payload = match feishu_decode_event_body(raw, encrypt_key) {
            Ok(v) => v,
            Err(e) => {
                log::warn!(
                    "feishu webhook decode failed account={}: {e:#}",
                    ctx.account_id
                );
                return Ok(json_response(400, r#"{"error":"invalid payload"}"#));
            }
        };
        if payload.get("type").and_then(|v| v.as_str()) == Some("url_verification") {
            let challenge = payload
                .get("challenge")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            return Ok(json_response(
                200,
                &format!(r#"{{"challenge":"{challenge}"}}"#),
            ));
        }

        Ok(text_response(200, "ok"))
    }

    fn parse_inbound(
        &self,
        _owner: &crate::config::OwnerId,
        event: &Value,
        account_id: &str,
    ) -> Option<crate::traits::InboundMessage> {
        parse_feishu_event(event, account_id)
    }
}

fn header_str(headers: &axum::http::HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn text_response(status: u16, body: &str) -> WebhookResponse {
    WebhookResponse {
        status,
        content_type: "text/plain; charset=utf-8".into(),
        body: body.as_bytes().to_vec(),
    }
}

fn json_response(status: u16, body: &str) -> WebhookResponse {
    WebhookResponse {
        status,
        content_type: "application/json; charset=utf-8".into(),
        body: body.as_bytes().to_vec(),
    }
}
