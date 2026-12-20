use async_trait::async_trait;
use serde_json::Value;

use super::cdn_upload::{file_item_json, image_item_json, upload_weixin_media, video_item_json};
use super::context_token::{send_message_items_resilient, send_text_resilient};
use super::ilink_client::{ILinkClient, WeixinCredentials};
use crate::credentials::load_encrypted_json;
use crate::traits::{ChannelOutboundAdapter, OutboundContext, OutboundMedia};

#[derive(Default)]
pub struct WeixinOutbound;

fn load_client(
    owner: &crate::config::OwnerId,
    account_id: &str,
) -> anyhow::Result<ILinkClient> {
    let creds: WeixinCredentials = load_encrypted_json(owner, "weixin", account_id)?
        .ok_or_else(|| anyhow::anyhow!("weixin credentials missing"))?;
    Ok(ILinkClient::new(owner.clone(), account_id.to_string(), creds))
}

fn reply_context_token(ctx: &OutboundContext) -> Option<&str> {
    ctx.reply_context
        .as_ref()
        .and_then(|r| r.context_token.as_deref())
        .filter(|s| !s.trim().is_empty())
}

#[async_trait]
impl ChannelOutboundAdapter for WeixinOutbound {
    fn channel_id(&self) -> crate::traits::ChannelId {
        "weixin"
    }

    async fn send_text(&self, ctx: OutboundContext, text: &str) -> anyhow::Result<()> {
        let client = load_client(&ctx.owner, &ctx.account_id)?;
        send_text_resilient(
            &client,
            &ctx.owner,
            &ctx.account_id,
            &ctx.recipient_id,
            text,
            reply_context_token(&ctx),
        )
        .await
    }

    async fn send_media(
        &self,
        ctx: OutboundContext,
        caption: Option<&str>,
        media: OutboundMedia,
    ) -> anyhow::Result<()> {
        let client = load_client(&ctx.owner, &ctx.account_id)?;
        let context_token = reply_context_token(&ctx).ok_or_else(|| {
            anyhow::anyhow!(
                "weixin send media requires context_token (send a user message first to refresh session)"
            )
        })?;

        let uploaded = upload_weixin_media(
            &client,
            &ctx.recipient_id,
            &media.file_name,
            &media.mime_type,
            &media.bytes,
        )
        .await?;

        let mut items: Vec<Value> = Vec::new();
        if let Some(text) = caption.filter(|s| !s.trim().is_empty()) {
            items.push(serde_json::json!({
                "type": 1,
                "text_item": { "text": text }
            }));
        }
        if media.is_image() {
            items.push(image_item_json(&uploaded));
        } else if media.is_video() {
            items.push(video_item_json(&uploaded, &media.file_name));
        } else {
            items.push(file_item_json(&uploaded, &media.file_name));
        }

        // iLink expects one item per sendmessage (matches OpenClaw / reference clients).
        for item in &items {
            let mut batch = [item.clone()];
            send_message_items_resilient(
                &client,
                &ctx.owner,
                &ctx.account_id,
                &ctx.recipient_id,
                &mut batch,
                Some(context_token),
            )
            .await?;
        }
        log::info!(
            "weixin outbound media account={} file={}",
            ctx.account_id,
            media.file_name
        );
        Ok(())
    }
}
