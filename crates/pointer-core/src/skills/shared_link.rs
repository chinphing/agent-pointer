//! Shared system/org skill buckets as directory symlinks.
//!
//! Docker overlays `{app_data}/skills` and `{app_data}/org-skills` into the
//! sandbox. Local (and host-side settings under Docker) use the same shared
//! trees via symlinks under each user's `home/.pointer/skills/{system,org}`
//! so every user sees identical content without per-user copies.

use anyhow::{bail, Context, Result};
use std::path::Path;

/// Ensure `link` is a directory symlink to `target`.
///
/// Returns `true` when a new link was created or refreshed.
/// Falls back is the caller's job (e.g. copy) when this returns `Err`.
///
/// 符号链接本身没有 `Environment` API（`metadata` / `canonicalize` 会跟出软链），
/// 所以 `symlink_metadata` 与 `symlink` 仍走宿主；其余建目录 / 改名 / 删除走 `process_io()`。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub fn ensure_shared_bucket_symlink(link: &Path, target: &Path) -> Result<bool> {
    let io = crate::env::process_io();
    io.create_dir_all(target)
        .with_context(|| format!("create shared skill root {}", target.display()))?;
    let target_canon = io
        .canonicalize(target)
        .with_context(|| format!("canonicalize shared skill root {}", target.display()))?;

    if let Some(parent) = link.parent() {
        io.create_dir_all(parent)
            .with_context(|| format!("create {}", parent.display()))?;
    }

    // 符号链接探测必须用 `symlink_metadata`：`Environment::metadata` 会 canonicalize，
    // 软链会被解析成目标，`is_symlink` 永远是 false。
    if let Ok(meta) = std::fs::symlink_metadata(link) {
        if meta.file_type().is_symlink() {
            let resolved_canon = io
                .canonicalize(link)
                .unwrap_or_else(|_| link.to_path_buf());
            if resolved_canon == target_canon {
                return Ok(false);
            }
            log::info!(
                "skills link: retarget {} -> {} (was {})",
                link.display(),
                target_canon.display(),
                resolved_canon.display()
            );
            io.remove_file(link)
                .with_context(|| format!("remove stale symlink {}", link.display()))?;
        } else if io.metadata(link).map(|m| m.is_dir).unwrap_or(false) {
            // Migrate former per-user copies to the shared symlink.
            // Prefer rename-away: Docker Desktop often puts `deny delete` ACLs on
            // overlay mount points while a sandbox is up — remove_dir_all fails,
            // but renaming the top-level dir can also fail for the same reason.
            log::info!(
                "skills link: replace directory {} with symlink to {}",
                link.display(),
                target_canon.display()
            );
            let backup = link.with_file_name(format!(
                "{}.pre-shared-{}",
                link.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("skills-bucket"),
                std::process::id()
            ));
            match io.rename(link, &backup) {
                Ok(()) => {
                    if let Err(err) = io.remove_dir_all(&backup) {
                        log::warn!(
                            "skills link: left backup {} after rename ({err})",
                            backup.display()
                        );
                    }
                }
                Err(rename_err) => {
                    io.remove_dir_all(link).with_context(|| {
                        format!(
                            "remove skill bucket {} (rename failed: {rename_err})",
                            link.display()
                        )
                    })?;
                }
            }
        } else {
            bail!(
                "skills link path exists and is not a directory/symlink: {}",
                link.display()
            );
        }
    }

    symlink_dir(&target_canon, link).with_context(|| {
        format!(
            "symlink {} -> {}",
            link.display(),
            target_canon.display()
        )
    })?;
    log::info!(
        "skills link: {} -> {}",
        link.display(),
        target_canon.display()
    );
    Ok(true)
}

fn symlink_dir(target: &Path, link: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)?;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        bail!("directory symlinks are not supported on this platform");
    }
}

// 宿主访问例外：符号链接探测仍走宿主（`Environment` 没有 symlink / read_link API，
// `metadata` / `canonicalize` 会跟出软链，`is_symlink` 恒 false）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// True when `path` is a symlink whose ultimate target is `expected` (or under it).
pub fn is_symlink_to(path: &Path, expected: &Path) -> bool {
    let io = crate::env::process_io();
    // `Environment::metadata` 会 canonicalize 掉软链，只能问宿主 `symlink_metadata`。
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let Ok(expected_canon) = io.canonicalize(expected) else {
        return false;
    };
    let Ok(resolved) = io.canonicalize(path) else {
        return false;
    };
    resolved == expected_canon || resolved.starts_with(&expected_canon)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    #[test]
    fn creates_and_reuses_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let home_bucket = tmp.path().join("home").join("org");
        fs::create_dir_all(shared.join("demo")).unwrap();
        fs::write(shared.join("demo").join("SKILL.md"), "x").unwrap();

        assert!(ensure_shared_bucket_symlink(&home_bucket, &shared).unwrap());
        assert!(is_symlink_to(&home_bucket, &shared));
        assert!(home_bucket.join("demo").join("SKILL.md").is_file());

        assert!(!ensure_shared_bucket_symlink(&home_bucket, &shared).unwrap());
        assert!(is_symlink_to(&home_bucket, &shared));
    }

    #[test]
    fn replaces_real_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("shared");
        let home_bucket = tmp.path().join("home").join("system");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(home_bucket.join("old-copy")).unwrap();
        assert!(ensure_shared_bucket_symlink(&home_bucket, &shared).unwrap());
        assert!(is_symlink_to(&home_bucket, &shared));
        assert!(!home_bucket.join("old-copy").exists());
    }
}
