//! Conversation ownership for managed worktrees.
//!
//! Each managed checkout stores a versioned `pointer-thread.json` inside its own
//! git administration directory (`git rev-parse --git-path`), not in the working
//! tree — so it never shows up in `git status` and survives branch switches.
//!
//! Binding is atomic: publishing uses `persist_noclobber`, so two conversations
//! racing for the same checkout cannot both win.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use super::git::{active_git_env, git_path, read_bytes};

const OWNER_FILENAME: &str = "pointer-thread.json";
const OWNER_VERSION: u8 = 1;

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnerRecord {
    version: u8,
    owner_thread_id: String,
}

pub(crate) fn owner(checkout: &Path) -> Result<Option<String>> {
    let path = metadata_path(checkout)?;
    let contents = match super::git::read_bytes(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot read worktree owner at {}", path.display()));
        }
    };
    let record: OwnerRecord = serde_json::from_slice(&contents)
        .with_context(|| format!("invalid worktree owner at {}", path.display()))?;
    if record.version != OWNER_VERSION || record.owner_thread_id.is_empty() {
        bail!("invalid worktree owner at {}", path.display());
    }
    Ok(Some(record.owner_thread_id))
}

pub(crate) fn bind_thread(checkout: &Path, thread_id: &str) -> Result<()> {
    if thread_id.trim().is_empty() {
        bail!("worktree owner id cannot be empty");
    }
    if let Some(existing) = owner(checkout)? {
        if existing == thread_id {
            return Ok(());
        }
        bail!("worktree already belongs to {existing}");
    }

    let path = metadata_path(checkout)?;
    let record = OwnerRecord {
        version: OWNER_VERSION,
        owner_thread_id: thread_id.to_owned(),
    };
    let bytes = serde_json::to_vec(&record)?;
    publish_owner_record(&path, &bytes)
}

/// 发布 `pointer-thread.json`：先写同目录临时文件，再 `rename` 落位。
///
/// 临时文件与落位都问调用方绑定的 `Environment`（`write_file` / `rename`）：
/// 沙箱档位下这份记录在容器里的 git 目录中，宿主 `tempfile` 建不出来。
/// 落位前先查目标是否已存在（并发写时后来者按「已被占用」退出），落位后再读回
/// 确认内容是自己写的——两层检查把「两个会话都拿到同一 checkout」的窗口压到最小；
/// `Environment` 没有 O_EXCL 语义，无法完全等价于 `persist_noclobber`。
fn publish_owner_record(path: &Path, bytes: &[u8]) -> Result<()> {
    let env = active_git_env()?;
    let directory = path.parent().context("worktree metadata has no parent")?;
    env.create_dir_all(directory).with_context(|| {
        format!(
            "cannot create worktree metadata dir {}",
            directory.display()
        )
    })?;
    let temporary = directory.join(format!(
        "{OWNER_FILENAME}.{}.{}.tmp",
        std::process::id(),
        next_temp_seq()
    ));
    env.write_file(&temporary, bytes).with_context(|| {
        format!(
            "cannot write worktree metadata temp {}",
            temporary.display()
        )
    })?;
    if env.metadata(path).is_ok() {
        let _ = env.remove_file(&temporary);
        bail!("worktree was concurrently assigned to another conversation");
    }
    env.rename(&temporary, path)
        .with_context(|| format!("cannot write worktree owner at {}", path.display()))?;
    let published = read_bytes(path).map_err(|error| {
        anyhow::anyhow!(
            "cannot verify worktree owner at {}: {error}",
            path.display()
        )
    })?;
    if published != bytes {
        bail!("worktree was concurrently assigned to another conversation");
    }
    Ok(())
}

/// 同进程内并发写同一目录时，临时文件名不能撞车。
fn next_temp_seq() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn metadata_path(checkout: &Path) -> Result<PathBuf> {
    let relative = git_path(checkout, ["rev-parse", "--git-path", OWNER_FILENAME])?;
    Ok(if relative.is_absolute() {
        relative
    } else {
        checkout.join(relative)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktree::test_support::{init_repo, with_host_git};

    #[test]
    fn bind_is_idempotent_and_rejects_another_owner() {
        with_host_git(|| {
            let (temp, repo) = init_repo();
            let manager = crate::worktree::WorktreeManager::with_root(temp.path().join("wt"));
            let created = manager
                .create(&crate::worktree::CreateWorktree {
                    source_cwd: repo.clone(),
                    base: None,
                })
                .unwrap();

            manager.bind_thread(&created.root, "conv-a").unwrap();
            manager.bind_thread(&created.root, "conv-a").unwrap();
            assert_eq!(
                manager.owner(&created.root).unwrap().as_deref(),
                Some("conv-a")
            );
            assert!(manager.bind_thread(&created.root, "conv-b").is_err());
            assert!(manager.bind_thread(&created.root, "  ").is_err());
        });
    }

    #[test]
    fn owner_record_lives_outside_the_worktree() {
        with_host_git(|| {
            let (temp, repo) = init_repo();
            let manager = crate::worktree::WorktreeManager::with_root(temp.path().join("wt"));
            let created = manager
                .create(&crate::worktree::CreateWorktree {
                    source_cwd: repo,
                    base: None,
                })
                .unwrap();
            manager.bind_thread(&created.root, "conv-a").unwrap();
            assert!(!created.root.join(OWNER_FILENAME).exists());
        });
    }

    /// 原子写在**会话环境**里完成：临时文件与落位都走绑定的 `Environment`。
    ///
    /// 用一个只看得见用户 `home` / `data` 的环境（路径表未命中即拒绝）：写盘若还走
    /// 宿主 `tempfile`，沙箱档位下这份记录就会落到宿主而不是容器里的 git 目录。
    #[test]
    fn owner_record_publish_goes_through_bound_environment() {
        let root = tempfile::tempdir().unwrap();
        // macOS 的 `/var` → `/private/var`：挂载表按 realpath 记，夹具也必须先规范化。
        let base = root.path().canonicalize().unwrap();
        let home = base.join("home");
        let data = base.join("data");
        let workspace = data.join("workspaces").join("default");
        std::fs::create_dir_all(&workspace).unwrap();
        let session =
            crate::env::SessionEnv::open_roots("test", &home, &data, &workspace).unwrap();
        let env: std::sync::Arc<dyn crate::env::Environment> = session.environment();

        let path = data.join("worktrees").join("conv-a").join(OWNER_FILENAME);
        let bytes = br#"{"version":1,"ownerThreadId":"conv-a"}"#;
        crate::worktree::git::with_git_env(env.clone(), || {
            publish_owner_record(&path, bytes).expect("publish through session env");
        });
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // 临时文件不许留在 git 目录里。
        let leftovers: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        // 目标已存在：再来一次按「已被占用」退出，内容不被覆盖。
        crate::worktree::git::with_git_env(env, || {
            let error = publish_owner_record(&path, b"other").expect_err("must not clobber");
            assert!(
                format!("{error:#}").contains("concurrently assigned"),
                "{error:#}"
            );
        });
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
