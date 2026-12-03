//! Shared system/org skill buckets as directory symlinks.
//!
//! Docker overlays `{app_data}/skills` and `{app_data}/org-skills` into the
//! sandbox. Local (and host-side settings under Docker) use the same shared
//! trees via symlinks under each user's `home/.pointer/skills/{system,org}`
//! so every user sees identical content without per-user copies.

use anyhow::{bail, Context, Result};
use std::fs;
use std::path::Path;

// 宿主访问例外：共享桶符号链接在 `host::skills_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Ensure `link` is a directory symlink to `target`.
///
/// Returns `true` when a new link was created or refreshed.
/// Falls back is the caller's job (e.g. copy) when this returns `Err`.
pub fn ensure_shared_bucket_symlink(link: &Path, target: &Path) -> Result<bool> {
    fs::create_dir_all(target)
        .with_context(|| format!("create shared skill root {}", target.display()))?;
    let target_canon = target
        .canonicalize()
        .with_context(|| format!("canonicalize shared skill root {}", target.display()))?;

    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("create {}", parent.display()))?;
    }

    if let Ok(meta) = fs::symlink_metadata(link) {
        if meta.file_type().is_symlink() {
            let current = fs::read_link(link)
                .with_context(|| format!("read link {}", link.display()))?;
            let resolved = if current.is_absolute() {
                current
            } else {
                link.parent().unwrap_or(link).join(current)
            };
            let resolved_canon = resolved.canonicalize().unwrap_or(resolved);
            if resolved_canon == target_canon {
                return Ok(false);
            }
            log::info!(
                "skills link: retarget {} -> {} (was {})",
                link.display(),
                target_canon.display(),
                resolved_canon.display()
            );
            fs::remove_file(link)
                .with_context(|| format!("remove stale symlink {}", link.display()))?;
        } else if meta.is_dir() {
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
            match fs::rename(link, &backup) {
                Ok(()) => {
                    if let Err(err) = fs::remove_dir_all(&backup) {
                        log::warn!(
                            "skills link: left backup {} after rename ({err})",
                            backup.display()
                        );
                    }
                }
                Err(rename_err) => {
                    fs::remove_dir_all(link).with_context(|| {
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

// 宿主访问例外：共享桶符号链接在 `host::skills_root()` 下（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// True when `path` is a symlink whose ultimate target is `expected` (or under it).
pub fn is_symlink_to(path: &Path, expected: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_symlink() {
        return false;
    }
    let Ok(expected_canon) = expected.canonicalize() else {
        return false;
    };
    let Ok(link) = fs::read_link(path) else {
        return false;
    };
    let resolved = if link.is_absolute() {
        link
    } else {
        path.parent().unwrap_or(path).join(link)
    };
    resolved
        .canonicalize()
        .map(|c| c == expected_canon || c.starts_with(&expected_canon))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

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
