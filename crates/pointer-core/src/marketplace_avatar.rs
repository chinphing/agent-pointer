//! 企业下发 / 市场资源头像的公共拉取与缓存。
//!
//! 三类资源（连接器市场、企业插件、企业技能）共用同一套流程：
//! 目录条目里带 `avatarUrl` → 带 Bearer 拉取 → 缓存到
//! `{cache_root}/<slug>/<version>`；没有 `avatarUrl` / 404 / 失败返回 `None`，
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
    let path = dir.join(&version);
    if path.is_file() {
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
    let bytes = resp.bytes().await?.to_vec();
    if bytes.is_empty() {
        return Ok(None);
    }
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("创建头像缓存目录失败: {}", dir.display()))?;
    let tmp = dir.join(format!("{version}.part"));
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
}
