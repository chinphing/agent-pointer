use async_trait::async_trait;
use serde_json::json;

use super::auth::{auth_header, feishu_upload_file_type, tenant_access_token};
use crate::http_client::HttpClient;
use crate::outbound_format::feishu_post_md_content;
use crate::traits::{ChannelOutboundAdapter, OutboundContext, OutboundMedia};

fn check_feishu_response(resp: &serde_json::Value) -> anyhow::Result<()> {
    let code = resp.get("code").and_then(|v| v.as_i64()).unwrap_or(0);
    if code != 0 {
        let msg = resp.get("msg").and_then(|v| v.as_str()).unwrap_or("");
        anyhow::bail!("feishu api error code={code} msg={msg}");
    }
    Ok(())
}

#[derive(Default)]
pub struct FeishuOutbound {
    http: HttpClient,
}

impl FeishuOutbound {
    async fn receive_target(
        &self,
        ctx: &OutboundContext,
    ) -> anyhow::Result<(String, &'static str)> {
        let receive_id = ctx
            .reply_context
            .as_ref()
            .and_then(|r| r.chat_id.clone())
            .or_else(|| ctx.reply_context.as_ref().and_then(|r| r.open_id.clone()))
            .unwrap_or(ctx.recipient_id.clone());
        let receive_id_type = if receive_id.starts_with("oc_") {
            "chat_id"
        } else {
            "open_id"
        };
        Ok((receive_id, receive_id_type))
    }

    async fn upload_image(
        &self,
        token: &str,
        media: &OutboundMedia,
    ) -> anyhow::Result<String> {
        let url = "https://open.feishu.cn/open-apis/im/v1/images";
        let auth = auth_header(token);
        let headers = [("Authorization", auth.as_str())];
        let parts = vec![
            ("image_type", b"message".to_vec(), None),
            (
                "image",
                media.bytes.clone(),
                Some(media.file_name.clone()),
            ),
        ];
        let resp = self.http.post_multipart(url, &headers, parts).await?;
        check_feishu_response(&resp)?;
        let key = resp
            .get("data")
            .and_then(|d| d.get("image_key"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("feishu image upload missing image_key"))?;
        Ok(key.to_string())
    }

    async fn upload_file(
        &self,
        token: &str,
        media: &OutboundMedia,
    ) -> anyhow::Result<String> {
        let url = "https://open.feishu.cn/open-apis/im/v1/files";
        let auth = auth_header(token);
        let headers = [("Authorization", auth.as_str())];
        let file_type = feishu_upload_file_type(&media.mime_type, &media.file_name);
        let parts = vec![
            ("file_type", file_type.as_bytes().to_vec(), None),
            ("file_name", media.file_name.as_bytes().to_vec(), None),
            (
                "file",
                media.bytes.clone(),
                Some(media.file_name.clone()),
            ),
        ];
        let resp = self.http.post_multipart(url, &headers, parts).await?;
        check_feishu_response(&resp)?;
        let key = resp
            .get("data")
            .and_then(|d| d.get("file_key"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("feishu file upload missing file_key"))?;
        Ok(key.to_string())
    }

    async fn send_message(
        &self,
        token: &str,
        receive_id: &str,
        receive_id_type: &str,
        msg_type: &str,
        content: &str,
    ) -> anyhow::Result<()> {
        let url = format!(
            "https://open.feishu.cn/open-apis/im/v1/messages?receive_id_type={receive_id_type}"
        );
        let body = json!({
            "receive_id": receive_id,
            "msg_type": msg_type,
            "content": content,
        });
        let auth = auth_header(token);
        let headers = [("Authorization", auth.as_str())];
        let resp = self.http.post_json(&url, &headers, &body).await?;
        check_feishu_response(&resp)?;
        Ok(())
    }

    async fn send_message_with_token_retry(
        &self,
        app_id: &str,
        app_secret: &str,
        receive_id: &str,
        receive_id_type: &str,
        msg_type: &str,
        content: &str,
    ) -> anyhow::Result<()> {
        let token = tenant_access_token(&self.http, app_id, app_secret).await?;
        match self
            .send_message(&token, receive_id, receive_id_type, msg_type, content)
            .await
        {
            Ok(()) => Ok(()),
            Err(e) if crate::token_cache::is_feishu_invalid_token_error(&e) => {
                log::warn!("feishu token rejected; refreshing and retrying once");
                super::auth::invalidate_tenant_access_token(&self.http, app_id);
                let token = tenant_access_token(&self.http, app_id, app_secret).await?;
                self.send_message(&token, receive_id, receive_id_type, msg_type, content)
                    .await
            }
            Err(e) => Err(e),
        }
    }
}

#[async_trait]
impl ChannelOutboundAdapter for FeishuOutbound {
    fn channel_id(&self) -> crate::traits::ChannelId {
        "feishu"
    }

    async fn send_text(&self, ctx: OutboundContext, text: &str) -> anyhow::Result<()> {
        let cfg = crate::config::load_channels_config(&ctx.owner)?;
        let account = cfg
            .account("feishu", &ctx.account_id)
            .ok_or_else(|| anyhow::anyhow!("feishu account missing"))?;
        let (receive_id, receive_id_type) = self.receive_target(&ctx).await?;
        let content = feishu_post_md_content(text)?;
        self.send_message_with_token_retry(
            &account.app_id,
            &account.app_secret,
            &receive_id,
            receive_id_type,
            "post",
            &content,
        )
        .await?;
        log::info!("feishu outbound post-md account={}", ctx.account_id);
        Ok(())
    }

    async fn send_media(
        &self,
        ctx: OutboundContext,
        caption: Option<&str>,
        media: OutboundMedia,
    ) -> anyhow::Result<()> {
        let cfg = crate::config::load_channels_config(&ctx.owner)?;
        let account = cfg
            .account("feishu", &ctx.account_id)
            .ok_or_else(|| anyhow::anyhow!("feishu account missing"))?;
        let (receive_id, receive_id_type) = self.receive_target(&ctx).await?;
        let app_id = account.app_id.clone();
        let app_secret = account.app_secret.clone();

        if let Some(text) = caption.filter(|s| !s.trim().is_empty()) {
            let content = feishu_post_md_content(text)?;
            self.send_message_with_token_retry(
                &app_id,
                &app_secret,
                &receive_id,
                receive_id_type,
                "post",
                &content,
            )
            .await?;
        }

        if media.is_image() {
            let image_key = {
                let token = tenant_access_token(&self.http, &app_id, &app_secret).await?;
                match self.upload_image(&token, &media).await {
                    Ok(key) => key,
                    Err(e) if crate::token_cache::is_feishu_invalid_token_error(&e) => {
                        log::warn!("feishu token rejected on image upload; refreshing and retrying once");
                        super::auth::invalidate_tenant_access_token(&self.http, &app_id);
                        let token = tenant_access_token(&self.http, &app_id, &app_secret).await?;
                        self.upload_image(&token, &media).await?
                    }
                    Err(e) => return Err(e),
                }
            };
            let content = serde_json::to_string(&json!({ "image_key": image_key }))?;
            self.send_message_with_token_retry(
                &app_id,
                &app_secret,
                &receive_id,
                receive_id_type,
                "image",
                &content,
            )
            .await?;
        } else {
            let file_key = {
                let token = tenant_access_token(&self.http, &app_id, &app_secret).await?;
                match self.upload_file(&token, &media).await {
                    Ok(key) => key,
                    Err(e) if crate::token_cache::is_feishu_invalid_token_error(&e) => {
                        log::warn!("feishu token rejected on file upload; refreshing and retrying once");
                        super::auth::invalidate_tenant_access_token(&self.http, &app_id);
                        let token = tenant_access_token(&self.http, &app_id, &app_secret).await?;
                        self.upload_file(&token, &media).await?
                    }
                    Err(e) => return Err(e),
                }
            };
            // Video/audio → msg_type = "media"; generic files (pdf, doc, etc.) → msg_type = "file"
            let is_media = media.mime_type.starts_with("video/") || media.mime_type.starts_with("audio/");
            let msg_type = if is_media { "media" } else { "file" };
            let content = serde_json::to_string(&json!({ "file_key": file_key }))?;
            self.send_message_with_token_retry(
                &app_id,
                &app_secret,
                &receive_id,
                receive_id_type,
                msg_type,
                &content,
            )
            .await?;
        }
        log::info!(
            "feishu outbound media account={} file={}",
            ctx.account_id,
            media.file_name
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_feishu_response_accepts_zero_code() {
        let resp = serde_json::json!({"code": 0, "msg": "success"});
        assert!(check_feishu_response(&resp).is_ok());
    }

    #[test]
    fn check_feishu_response_rejects_nonzero_code() {
        let resp = serde_json::json!({
            "code": 230001,
            "msg": "invalid file_type"
        });
        let err = check_feishu_response(&resp).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("230001"), "{message}");
        assert!(message.contains("invalid file_type"), "{message}");
    }
}
