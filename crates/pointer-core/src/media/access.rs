//! Path allowlist for App UI media preview (local files referenced in assistant replies).

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

use super::path_hint::MEDIA_URI_SCHEME;

/// `~` 展开用的家目录：**进程宿主 home**。
///
/// 用户写的 `~/Desktop/x.jpg` 指的是这台机器上的家目录，不是沙箱里的 `/home/pointer`，
/// 所以取 `process_io()`（宿主进程视图）的 `home_root()`，而不是会话环境的 `home_root()`
/// ——后者是挂载给容器的用户树。取不到就报错，不猜。
fn host_home_root() -> Result<PathBuf> {
    let home = crate::env::process_io().home_root().to_path_buf();
    if home.as_os_str().is_empty() {
        anyhow::bail!("home dir for ~");
    }
    Ok(home)
}

pub fn expand_root(raw: &str) -> Result<PathBuf> {
    expand_root_at(raw, Some(host_home_root()?.as_path()))
}

/// Same as [`expand_root`], with an explicit home for `~` expansion.
///
/// Callers that already know the home (tests, sandboxed hosts) avoid the
/// process-global `HOME` lookup entirely.
pub fn expand_root_at(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty media root");
    }
    if trimmed == "~" {
        let home = home.context("home dir for ~")?;
        return Ok(home.to_path_buf());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = home.context("home dir for ~/")?;
        return Ok(home.join(rest));
    }
    if let Some(rest) = trimmed.strip_prefix("~\\") {
        let home = home.context("home dir for ~\\")?;
        return Ok(home.join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

pub fn path_has_traversal(raw: &str) -> bool {
    Path::new(raw.trim())
        .components()
        .any(|c| matches!(c, Component::ParentDir))
}

/// Strip a `file://` URI to a local path string (`file:///Users/a` → `/Users/a`).
pub fn strip_file_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.to_lowercase().starts_with("file://") {
        return None;
    }
    let rest = trimmed.get(7..).map(str::trim).filter(|s| !s.is_empty())?;
    if rest.starts_with('/') {
        let without = rest.trim_start_matches('/');
        if without.len() >= 2 {
            let bytes = without.as_bytes();
            if bytes.get(1) == Some(&b':') && bytes.first().is_some_and(|c| c.is_ascii_alphabetic())
            {
                return Some(without.replace('\\', "/"));
            }
        }
        return Some(rest.to_string());
    }
    Some(rest.replace('\\', "/"))
}

/// True when `raw` refers to a user machine path (not `conversation-media/` rel).
pub fn is_user_filesystem_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if strip_file_uri(trimmed).is_some() {
        return true;
    }
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        return true;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes.get(2).is_some_and(|c| *c == b'\\' || *c == b'/')
    {
        return true;
    }
    Path::new(trimmed).is_absolute()
}

/// 候选宿主路径的存在性：`recover_nested_absolute_path` 处理的是**这台机器**上的绝对路径
/// （用户写下的 `/Users/…`），所以问宿主进程环境。
fn host_entry_exists(path: &Path) -> bool {
    crate::env::process_io()
        .metadata(path)
        .map(|meta| meta.is_file || meta.is_dir)
        .unwrap_or(false)
}

/// Recover an absolute user path that was joined onto a workspace/sandbox root
/// after its leading `/` was stripped (e.g. `{sandbox}/Users/me/.pi/agent/models.json`).
pub fn recover_nested_absolute_path(path: &Path) -> Option<PathBuf> {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.len() < 2 {
        return None;
    }
    for marker in ["/Users/", "/home/", "/tmp/", "/private/", "/opt/", "/var/"] {
        let mut last_idx = None;
        let mut start = 0;
        while let Some(rel) = normalized.get(start..).and_then(|s| s.find(marker)) {
            let idx = start + rel;
            if idx > 0 {
                last_idx = Some(idx);
            }
            start = idx + marker.len();
            if start >= normalized.len() {
                break;
            }
        }
        if let Some(idx) = last_idx {
            let nested = PathBuf::from(&normalized[idx..]);
            if host_entry_exists(&nested) {
                return Some(nested);
            }
        }
    }
    recover_nested_windows_drive_path(&normalized)
}

fn recover_nested_windows_drive_path(normalized: &str) -> Option<PathBuf> {
    let bytes = normalized.as_bytes();
    let mut last_drive = None;
    let mut i = 1;
    while i + 1 < bytes.len() {
        if bytes[i] == b':'
            && bytes[i - 1].is_ascii_alphabetic()
            && (bytes[i + 1] == b'/' || bytes[i + 1] == b'\\')
            && i > 1
        {
            last_drive = Some(i - 1);
        }
        i += 1;
    }
    let idx = last_drive?;
    let nested = PathBuf::from(&normalized[idx..]);
    if host_entry_exists(&nested) {
        Some(nested)
    } else {
        None
    }
}

pub fn normalize_user_path(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty path");
    }
    if let Some(path) = strip_file_uri(trimmed) {
        return Ok(PathBuf::from(path));
    }
    if trimmed.starts_with(MEDIA_URI_SCHEME) {
        return Ok(PathBuf::from(trimmed));
    }
    if trimmed == "~" || trimmed.starts_with("~/") || trimmed.starts_with("~\\") {
        return expand_root(trimmed);
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        return Ok(path);
    }
    if trimmed.starts_with("./") || trimmed.starts_with("../") {
        return Ok(std::env::current_dir()?.join(trimmed));
    }
    Ok(path)
}

/// 应用媒体预览的准入：文件存在且能规范化。
///
/// `env` 是**这次预览**的执行环境（local 档位是用户卷的宿主视图，沙箱档位是容器环境）：
/// 存在性与 `canonicalize` 都问它，不拿宿主文件系统去验容器路径。
pub fn assert_app_media_preview_allowed(
    env: &dyn crate::env::Environment,
    path: &Path,
) -> Result<()> {
    let meta = env
        .metadata(path)
        .with_context(|| format!("media path is not a file: {}", path.display()))?;
    if !meta.is_file {
        anyhow::bail!("media path is not a file: {}", path.display());
    }
    env.canonicalize(path)
        .with_context(|| format!("resolve media path {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilde_desktop_is_user_filesystem_path() {
        assert!(is_user_filesystem_path("~/Desktop/baby_cover.jpg"));
        assert!(!is_user_filesystem_path("conv-id/att.png"));
    }

    #[test]
    fn normalize_expands_tilde() {
        let home = host_home_root().expect("home");
        let path = normalize_user_path("~/Desktop/baby_cover.jpg").expect("path");
        assert_eq!(path, home.join("Desktop/baby_cover.jpg"));
    }

    #[test]
    fn recover_nested_absolute_from_sandbox_join() {
        use std::fs;
        let real =
            std::env::temp_dir().join(format!("pointer-nested-abs-{}.json", uuid::Uuid::new_v4()));
        fs::write(&real, b"{}").unwrap();
        let real_unix = real.to_string_lossy().replace('\\', "/");
        let suffix = real_unix.trim_start_matches('/');
        let doubled = PathBuf::from(format!("/tmp/fake-session-sandbox/{suffix}"));
        let recovered = recover_nested_absolute_path(&doubled).expect("recover nested abs");
        assert_eq!(recovered, real);
        let _ = fs::remove_file(&real);
    }
}
