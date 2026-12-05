//! Conversation ownership for managed worktrees.
//!
//! Each managed checkout stores a versioned `pointer-thread.json` inside its own
//! git administration directory (`git rev-parse --git-path`), not in the working
//! tree — so it never shows up in `git status` and survives branch switches.
//!
//! Binding is atomic: publishing uses `Environment::create_new` (`O_EXCL`), so two
//! conversations racing for the same checkout cannot both win.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use super::git::{active_git_env, git_path};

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

/// 发布 `pointer-thread.json`：一次 `create_new`（`O_EXCL`）落位。
///
/// 落位问调用方绑定的 `Environment`：沙箱档位下这份记录在容器里的 git 目录中，
/// 宿主 `tempfile` 建不出来。目标已存在时 `create_new` 自己失败——两个会话同时
/// 抢同一 checkout 只有一个能成功，没有「先查再写」的窗口，也不会覆盖赢家。
fn publish_owner_record(path: &Path, bytes: &[u8]) -> Result<()> {
    let env = active_git_env()?;
    let directory = path.parent().context("worktree metadata has no parent")?;
    env.create_dir_all(directory).with_context(|| {
        format!(
            "cannot create worktree metadata dir {}",
            directory.display()
        )
    })?;
    env.create_new(path, bytes).map_err(|error| {
        if crate::env::is_already_exists(&error) {
            anyhow::anyhow!("worktree was concurrently assigned to another conversation")
        } else {
            error.context(format!("cannot write worktree owner at {}", path.display()))
        }
    })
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

    /// 原子写在**会话环境**里完成：落位走绑定的 `Environment::create_new`。
    ///
    /// 用一个只看得见用户 `home` / `data` 的环境（路径表未命中即拒绝）：写盘若还走
    /// 宿主 `tempfile` / `fs`，沙箱档位下这份记录就会落到宿主而不是容器里的 git 目录。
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
        // `create_new` 一次落位：目录里只有这份记录，没有临时文件中转。
        let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec![OWNER_FILENAME.to_string()], "{entries:?}");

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
