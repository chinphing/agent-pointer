use async_trait::async_trait;
use serde_json::Value;

use crate::crypto::{constant_time_eq, dingtalk_callback_signature};
use crate::traits::{ChannelWebhookAdapter, WebhookContext, WebhookResponse};
use crate::webhook::guards::is_timestamp_fresh_millis;

const DINGTALK_TIMESTAMP_SKEW_MS: i64 = 3_600_000;

pub struct DingTalkWebhook;

#[async_trait]
impl ChannelWebhookAdapter for DingTalkWebhook {
    fn channel_id(&self) -> crate::traits::ChannelId {
        "dingtalk"
    }

    async fn handle_webhook(&self, ctx: WebhookContext<'_>) -> anyhow::Result<WebhookResponse> {
        let timestamp = header_str(ctx.headers, "timestamp");
        let sign = header_str(ctx.headers, "sign");
        let secret = if !ctx.account.client_secret.trim().is_empty() {
            ctx.account.client_secret.trim()
        } else {
            ctx.account.app_secret.trim()
        };
        if secret.is_empty()
            || timestamp.is_empty()
            || sign.is_empty()
            || !is_timestamp_fresh_millis(&timestamp, DINGTALK_TIMESTAMP_SKEW_MS)
        {
            log::warn!(
                "dingtalk webhook rejected missing/invalid signature headers account={}",
                ctx.account_id
            );
            return Ok(json_response(401, r#"{"errcode":401,"errmsg":"invalid signature"}"#));
        }
        let expected = dingtalk_callback_signature(&timestamp, secret);
        if !constant_time_eq(&expected, &sign) {
            log::warn!("dingtalk webhook invalid signature account={}", ctx.account_id);
            return Ok(json_response(401, r#"{"errcode":401,"errmsg":"invalid signature"}"#));
        }
        Ok(WebhookResponse {
            status: 200,
            content_type: "application/json".into(),
            body: br#"{"errcode":0,"errmsg":"ok"}"#.to_vec(),
        })
    }

    fn parse_inbound(
        &self,
        _owner: &crate::config::OwnerId,
        event: &Value,
        account_id: &str,
    ) -> Option<crate::traits::InboundMessage> {
        super::parse::parse_inbound(event, account_id)
    }
}

fn header_str(headers: &axum::http::HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn json_response(status: u16, body: &str) -> WebhookResponse {
    WebhookResponse {
        status,
        content_type: "application/json".into(),
        body: body.as_bytes().to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    fn account() -> crate::config::ChannelAccountConfig {
        let mut account = crate::config::ChannelAccountConfig::default();
        account.client_secret = "secret".into();
        account
    }

    #[tokio::test]
    async fn dingtalk_callback_verifies_signature() {
        let account = account();
        let ts = chrono::Utc::now().timestamp_millis().to_string();
        let sign = dingtalk_callback_signature(&ts, "secret");
        let mut headers = HeaderMap::new();
        headers.insert("timestamp", HeaderValue::from_str(&ts).unwrap());
        headers.insert("sign", HeaderValue::from_str(&sign).unwrap());
        let ctx = WebhookContext {
            channel: "dingtalk",
            account_id: "default",
            account: &account,
            headers: &headers,
            raw_body: b"{}",
            method: "POST",
            query: "",
        };
        let resp = DingTalkWebhook.handle_webhook(ctx).await.unwrap();
        assert_eq!(resp.status, 200);
    }

    #[tokio::test]
    async fn dingtalk_callback_rejects_bad_signature_and_stale_timestamp() {
        let account = account();
        let ts = chrono::Utc::now().timestamp_millis().to_string();
        let mut headers = HeaderMap::new();
        headers.insert("timestamp", HeaderValue::from_str(&ts).unwrap());
        headers.insert("sign", HeaderValue::from_static("bad-sign"));
        let ctx = WebhookContext {
            channel: "dingtalk",
            account_id: "default",
            account: &account,
            headers: &headers,
            raw_body: b"{}",
            method: "POST",
            query: "",
        };
        assert_eq!(DingTalkWebhook.handle_webhook(ctx).await.unwrap().status, 401);

        let stale = (chrono::Utc::now().timestamp_millis() - DINGTALK_TIMESTAMP_SKEW_MS - 5)
            .to_string();
        let stale_sign = dingtalk_callback_signature(&stale, "secret");
        let mut stale_headers = HeaderMap::new();
        stale_headers.insert("timestamp", HeaderValue::from_str(&stale).unwrap());
        stale_headers.insert("sign", HeaderValue::from_str(&stale_sign).unwrap());
        let stale_ctx = WebhookContext {
            channel: "dingtalk",
            account_id: "default",
            account: &account,
            headers: &stale_headers,
            raw_body: b"{}",
            method: "POST",
            query: "",
        };
        assert_eq!(
            DingTalkWebhook.handle_webhook(stale_ctx).await.unwrap().status,
            401
        );
    }
}
