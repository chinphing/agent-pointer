//! Resolve optional reference `image` args (local path, `~`, URL) for generation APIs.

use anyhow::{Context, Result};
use base64::Engine;

const MAX_REF_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// 内联图片 data URL（`data:image/png;base64,...`）。
///
/// 注意与用户卷存储键区分：附件/生成图路径形如 `data:attachments/<会话>/x.png`，
/// 同样以 `data:` 开头，但它必须读本地文件转 base64，不能原样发给云端。
fn is_inline_image_data_url(raw: &str) -> bool {
    raw.starts_with("data:image/")
}

/// Turn tool `image` / `imageUrl` into a value cloud APIs accept (HTTP(S) or `data:` URL).
pub fn resolve_reference_image_for_api(raw: &str) -> Result<String> {
    resolve_reference_image_for_api_in_env(raw, None)
}

/// 同 [`resolve_reference_image_for_api`]，本地路径按**会话环境**解析。
///
/// 沙箱档位下参考图可能是工作区路径（`~/.pointer/.../ref.png`），宿主上没有这个文件；
/// `env = None`（没有会话环境 / local 档位未缓存）时行为与
/// [`resolve_reference_image_for_api`] 完全一致（宿主读取）。
pub fn resolve_reference_image_for_api_in_env(
    raw: &str,
    env: Option<&dyn crate::env::Environment>,
) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty reference image");
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || is_inline_image_data_url(trimmed)
    {
        return Ok(trimmed.to_string());
    }

    let path_ref = trimmed
        .strip_prefix("file://")
        .map(str::trim)
        .unwrap_or(trimmed);

    let preview = crate::media::read_media_ref_preview_in_env(path_ref, env)
        .with_context(|| format!("read reference image {path_ref}"))?;

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(preview.data_base64.trim())
        .context("decode reference image base64")?;
    if bytes.len() > MAX_REF_IMAGE_BYTES {
        anyhow::bail!(
            "reference image exceeds {} MB",
            MAX_REF_IMAGE_BYTES / (1024 * 1024)
        );
    }

    let mime = preview.mime_type.trim();
    if !mime.starts_with("image/") {
        anyhow::bail!("reference image must be an image file (got {mime})");
    }

    log::info!(
        "media_generation: resolved reference image path={path_ref} bytes={} mime={mime}",
        bytes.len()
    );

    Ok(format!("data:{mime};base64,{}", preview.data_base64.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_through_https() {
        let u = "https://example.com/a.png";
        assert_eq!(resolve_reference_image_for_api(u).unwrap(), u);
    }

    #[test]
    fn passes_through_inline_image_data_url() {
        let u = "data:image/png;base64,AAAA";
        assert_eq!(resolve_reference_image_for_api(u).unwrap(), u);
    }

    #[test]
    fn storage_rel_key_is_not_treated_as_data_url() {
        // `data:attachments/...` 是用户卷存储键，不是内联 data URL：应走本地读取，
        // 不存在时报读取错误，而不是原样透传给云端。
        let err = resolve_reference_image_for_api("data:attachments/no-such-conv/x.png")
            .expect_err("storage rel key must be resolved locally");
        assert!(
            err.to_string().contains("read reference image"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn resolves_tilde_desktop_jpg_if_present() {
        let home = dirs::home_dir().expect("home");
        let path = home.join("Desktop/baby_cover.jpg");
        if !path.is_file() {
            return;
        }
        let raw = "~/Desktop/baby_cover.jpg";
        let out = resolve_reference_image_for_api(raw).expect("resolve");
        assert!(out.starts_with("data:image/"));
        assert!(out.contains(";base64,"));
    }
}
