//! 企业下发 / 市场资源头像的公共拉取与缓存。
//!
//! 三类资源（连接器市场、企业插件、企业技能）共用同一套流程：
//! 目录条目里带 `avatarUrl` → 带 Bearer 拉取 → 缓存到
//! `{cache_root}/<slug>/<version>.<ext>`（扩展名按响应类型 / 魔数补齐）；没有 `avatarUrl` / 404 / 失败返回 `None`，
//! 不写负缓存（下次调用会重试）。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// 目录条目里的头像信息（控制面 `avatarUrl` + 版本号）。
#[derive(Debug, Clone, Copy)]
pub struct RemoteAvatar<'a> {
    pub slug: &'a str,
    pub version: &'a str,
    pub avatar_url: &'a str,
}

/// slug 能否安全地作为缓存目录名（与连接器 id 校验同口径，拒绝路径穿越）。
pub fn is_safe_avatar_slug(slug: &str) -> bool {
    let t = slug.trim();
    !t.is_empty()
        && t != "."
        && t != ".."
        && !t.contains(['/', '\\'])
        && !t.contains("..")
        && !t.starts_with('.')
}

/// 头像地址解析：绝对 URL 原样用；相对路径拼到控制面 base。
pub fn resolve_avatar_url(base: &str, avatar_url: &str) -> String {
    let avatar_url = avatar_url.trim();
    if avatar_url.starts_with("http://") || avatar_url.starts_with("https://") {
        return avatar_url.to_string();
    }
    let base = base.trim_end_matches('/');
    if avatar_url.starts_with('/') {
        format!("{base}{avatar_url}")
    } else {
        format!("{base}/{avatar_url}")
    }
}

/// 版本号做缓存文件名前的校验：只允许安全字符，避免路径穿越。
pub fn avatar_cache_key(version: &str) -> Option<String> {
    let v = version.trim();
    if v.is_empty() || v.len() > 64 || v == "." || v == ".." {
        return None;
    }
    let safe = v
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'));
    safe.then(|| v.to_string())
}

/// 头像缓存可用的扩展名。Tauri asset 协议按路径后缀 + 魔数判 MIME：
/// 无扩展名的 SVG 会被判成 `text/html`，`<img>` 加载失败，所以缓存文件必须带后缀。
const AVATAR_CACHE_EXTS: &[&str] = &["svg", "png", "jpg", "jpeg", "webp", "gif", "ico", "bin"];

/// 按响应 `Content-Type` 或字节魔数推断头像扩展名（不依赖文件名）。
fn avatar_extension(content_type: Option<&str>, bytes: &[u8]) -> &'static str {
    if let Some(ct) = content_type {
        let ct = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        match ct.as_str() {
            "image/svg+xml" => return "svg",
            "image/png" => return "png",
            "image/jpeg" | "image/jpg" => return "jpg",
            "image/webp" => return "webp",
            "image/gif" => return "gif",
            "image/x-icon" | "image/vnd.microsoft.icon" => return "ico",
            _ => {}
        }
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return "png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "jpg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "gif";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return "ico";
    }
    // SVG 是文本，没有魔数：去掉 BOM / 前导空白后看开头。
    let head = &bytes[..bytes.len().min(512)];
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with("<svg") || (text.starts_with("<?xml") && text.contains("<svg")) {
        return "svg";
    }
    "bin"
}

/// 查找已缓存头像：优先带扩展名的新路径；旧版无扩展名缓存按内容识别后重命名迁移。
fn find_cached_avatar(dir: &Path, version: &str) -> Option<PathBuf> {
    for ext in AVATAR_CACHE_EXTS {
        let path = dir.join(format!("{version}.{ext}"));
        if path.is_file() {
            return Some(path);
        }
    }
    let legacy = dir.join(version);
    if !legacy.is_file() {
        return None;
    }
    let bytes = std::fs::read(&legacy).ok()?;
    let ext = avatar_extension(None, &bytes);
    let migrated = dir.join(format!("{version}.{ext}"));
    if std::fs::rename(&legacy, &migrated).is_ok() {
        Some(migrated)
    } else {
        // 迁移失败时不要返回无扩展名路径（SVG 会被 asset 协议判成 text/html）。
        None
    }
}

/// 拉取并缓存一个目录条目的头像，返回本地缓存路径。
///
/// - `cache_root` 是该类资源的头像缓存根（如 `{app_data}/connectors-marketplace/avatars`）。
/// - 命中本地缓存直接返回；否则带 Bearer 拉取并原子落盘。
/// - 没有 `avatarUrl` / slug 或版本号不合法 → `Ok(None)`，不发请求。
/// - 拉取失败 / 非 2xx / 空响应 → `Ok(None)`，不写负缓存（下次调用会重试）。
pub async fn cached_avatar_path(
    auth: &crate::platform_auth::PlatformAuthManager,
    cache_root: &Path,
    item: RemoteAvatar<'_>,
) -> Result<Option<PathBuf>> {
    let avatar_url = item.avatar_url.trim();
    if avatar_url.is_empty() || !is_safe_avatar_slug(item.slug) {
        return Ok(None);
    }
    let Some(version) = avatar_cache_key(item.version) else {
        return Ok(None);
    };
    let dir = cache_root.join(item.slug.trim());
    if let Some(path) = find_cached_avatar(&dir, &version) {
        return Ok(Some(path));
    }
    let url = resolve_avatar_url(&auth.request_base(), avatar_url);
    let resp = auth
        .with_token_retry(|token| {
            let url = url.clone();
            async move {
                reqwest::Client::new()
                    .get(&url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .context("拉取资源头像失败")
            }
        })
        .await?;
    if !resp.status().is_success() {
        log::debug!("资源头像不可用（HTTP {}）：{url}", resp.status());
        return Ok(None);
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = resp.bytes().await?.to_vec();
    if bytes.is_empty() {
        return Ok(None);
    }
    let ext = avatar_extension(content_type.as_deref(), &bytes);
    let path = dir.join(format!("{version}.{ext}"));
    if path.is_file() {
        return Ok(Some(path));
    }
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建头像缓存目录失败: {}", dir.display()))?;
    let tmp = dir.join(format!("{version}.{ext}.part"));
    std::fs::write(&tmp, &bytes)
        .with_context(|| format!("写入头像缓存失败: {}", tmp.display()))?;
    if let Err(err) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("写入头像缓存失败: {}", path.display()));
    }
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_validation_rejects_traversal() {
        assert!(is_safe_avatar_slug("feishu"));
        assert!(is_safe_avatar_slug("a-b_c.1"));
        for bad in ["", " ", ".", "..", "../escape", "a/b", "a\\b", ".hidden", "a..b"] {
            assert!(!is_safe_avatar_slug(bad), "should reject {bad:?}");
        }
    }

    #[test]
    fn avatar_extension_detects_svg_from_content_type_or_text() {
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(avatar_extension(Some("image/svg+xml"), svg), "svg");
        assert_eq!(avatar_extension(Some("image/svg+xml; charset=utf-8"), svg), "svg");
        assert_eq!(avatar_extension(None, svg), "svg");
        assert_eq!(avatar_extension(None, b"  <?xml version=\"1.0\"?><svg/>"), "svg");
    }

    #[test]
    fn avatar_extension_sniffs_binary_magic() {
        assert_eq!(
            avatar_extension(None, &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            "png"
        );
        assert_eq!(avatar_extension(None, &[0xFF, 0xD8, 0xFF, 0xE0]), "jpg");
        assert_eq!(avatar_extension(None, b"GIF89a..."), "gif");
        assert_eq!(avatar_extension(None, b"RIFF1234WEBP"), "webp");
        assert_eq!(avatar_extension(None, &[0x00, 0x00, 0x01, 0x00]), "ico");
        assert_eq!(avatar_extension(None, b"not-an-image"), "bin");
    }

    #[test]
    fn find_cached_avatar_migrates_legacy_extensionless_svg() {
        let dir = tempfile::tempdir().expect("tempdir");
        let legacy = dir.path().join("1.0.1");
        std::fs::write(&legacy, b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").expect("write");
        let path = find_cached_avatar(dir.path(), "1.0.1").expect("migrated");
        assert_eq!(path, dir.path().join("1.0.1.svg"));
        assert!(!legacy.exists(), "旧的无扩展名缓存应被重命名");
    }
}
