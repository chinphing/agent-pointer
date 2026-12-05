//! Skill-local runtime directories (`.venv`) preserved across reinstall / sync.
//!
//! Admin installs a venv inside the skill tree on the deploy host; control-plane
//! zip updates must not wipe it. Zip packages must not carry a host `.venv`.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Directory names kept across skill source replacement.
pub const SKILL_RUNTIME_DIR_NAMES: &[&str] = &[".venv", "venv"];

/// True when `name` is a preserved runtime directory (`.venv` / `venv`).
pub fn is_skill_runtime_dir_name(name: &str) -> bool {
    let name = name.trim().trim_end_matches('/');
    SKILL_RUNTIME_DIR_NAMES
        .iter()
        .any(|n| name == *n || name.starts_with(&format!("{n}/")))
}

/// First path component is a preserved runtime dir (zip entry or relative path).
pub fn path_starts_with_skill_runtime_dir(rel: &Path) -> bool {
    rel.components().next().is_some_and(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(is_skill_runtime_dir_name)
    })
}

struct Stash {
    stash: PathBuf,
    restore_to: PathBuf,
}

/// Run `f` while keeping `.venv` / `venv` under `skill_dir` across replacement.
///
/// On success, stashed dirs are moved back onto `skill_dir`. On failure, stashes
/// are restored when possible, otherwise left next to the skill for recovery.
pub fn with_preserved_skill_runtime_dirs<T>(
    env: &dyn crate::env::Environment,
    skill_dir: &Path,
    f: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let stashes = stash_runtime_dirs(env, skill_dir)?;
    let result = f();
    match &result {
        Ok(_) => {
            for item in stashes {
                restore_stash(env, item, true);
            }
        }
        Err(_) => {
            for item in stashes {
                restore_stash(env, item, false);
            }
        }
    }
    result
}

// 宿主访问例外：技能运行时目录暂存/恢复在 `env.skills_root()` 下（走调用方给的会话环境）。
fn stash_runtime_dirs(env: &dyn crate::env::Environment, skill_dir: &Path) -> Result<Vec<Stash>> {
    let mut out = Vec::new();
    if !env.metadata(skill_dir).map(|m| m.is_dir).unwrap_or(false) {
        return Ok(out);
    }
    let parent = skill_dir.parent().unwrap_or(skill_dir);
    let skill_name = skill_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("skill");
    for name in SKILL_RUNTIME_DIR_NAMES {
        let src = skill_dir.join(name);
        if !env.metadata(&src).map(|m| m.is_dir).unwrap_or(false) {
            continue;
        }
        let tag = name.trim_start_matches('.');
        let stash = parent.join(format!(
            ".pointer-keep-{skill_name}-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        env.rename(&src, &stash).with_context(|| {
            format!(
                "stash skill runtime dir {} -> {}",
                src.display(),
                stash.display()
            )
        })?;
        log::info!(
            "skill runtime: stashed {} -> {}",
            src.display(),
            stash.display()
        );
        out.push(Stash {
            stash,
            restore_to: skill_dir.join(name),
        });
    }
    Ok(out)
}

// 宿主访问例外：技能运行时目录暂存/恢复在 `env.skills_root()` 下（走调用方给的会话环境）。
fn restore_stash(env: &dyn crate::env::Environment, item: Stash, replace_existing: bool) {
    let Stash { stash, restore_to } = item;
    if !env.metadata(&stash).map(|m| m.is_dir).unwrap_or(false) {
        return;
    }
    if env.exists(&restore_to) {
        if replace_existing {
            if let Err(err) = env.remove_dir_all(&restore_to) {
                log::warn!(
                    "skill runtime: clear {} before restore failed: {err}",
                    restore_to.display()
                );
                return;
            }
        } else {
            // Keep the failed install tree; drop the stash to avoid clutter.
            let _ = env.remove_dir_all(&stash);
            return;
        }
    }
    if let Some(parent) = restore_to.parent() {
        let _ = env.create_dir_all(parent);
    }
    match env.rename(&stash, &restore_to) {
        Ok(()) => log::info!(
            "skill runtime: restored {} from stash",
            restore_to.display()
        ),
        Err(err) => log::warn!(
            "skill runtime: restore {} -> {} failed: {err}",
            stash.display(),
            restore_to.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    #[test]
    fn preserve_venv_across_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let skill = tmp.path().join("demo");
        fs::create_dir_all(skill.join(".venv/bin")).unwrap();
        fs::write(skill.join(".venv/bin/python"), "old").unwrap();
        fs::write(skill.join("SKILL.md"), "old").unwrap();

        with_preserved_skill_runtime_dirs(crate::env::process_io().as_ref(), &skill, || {
            fs::remove_dir_all(&skill).unwrap();
            fs::create_dir_all(&skill).unwrap();
            fs::write(skill.join("SKILL.md"), "new").unwrap();
            Ok(())
        })
        .unwrap();

        assert_eq!(fs::read_to_string(skill.join("SKILL.md")).unwrap(), "new");
        assert_eq!(
            fs::read_to_string(skill.join(".venv/bin/python")).unwrap(),
            "old"
        );
    }

    #[test]
    fn zip_runtime_path_detection() {
        assert!(is_skill_runtime_dir_name(".venv"));
        assert!(is_skill_runtime_dir_name("venv"));
        assert!(is_skill_runtime_dir_name(".venv/lib/x"));
        assert!(!is_skill_runtime_dir_name("scripts"));
        assert!(path_starts_with_skill_runtime_dir(Path::new(
            ".venv/bin/python"
        )));
        assert!(!path_starts_with_skill_runtime_dir(Path::new(
            "scripts/run.py"
        )));
    }
}
