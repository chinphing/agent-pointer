use anyhow::Result;
use pointer_core::local_secret;
use serde::{de::DeserializeOwned, Serialize};
use std::fs;
use std::path::PathBuf;

use crate::config::OwnerId;

fn creds_dir(owner: &OwnerId) -> Result<PathBuf> {
    if owner.is_empty() {
        anyhow::bail!("channel credentials owner is empty");
    }
    let dir = pointer_core::storage::app_data_dir()?
        .join("channel_credentials")
        .join(owner.path_segment());
    if !dir.exists() {
        fs::create_dir_all(&dir)?;
    }
    Ok(dir)
}

fn creds_path(owner: &OwnerId, channel: &str, account_id: &str, suffix: &str) -> Result<PathBuf> {
    Ok(creds_dir(owner)?.join(format!("{channel}_{account_id}_{suffix}.dat")))
}

/// Move owner-scoped channel credentials to another owner when the target file
/// does not exist yet. Used on desktop when the owner follows the logged-in
/// user id.
pub fn migrate_owner_credentials_to(from: &OwnerId, to: &OwnerId) -> Result<()> {
    let root = pointer_core::storage::app_data_dir()?.join("channel_credentials");
    migrate_owner_credentials_at(&root, from, to)
}

fn migrate_owner_credentials_at(root: &std::path::Path, from: &OwnerId, to: &OwnerId) -> Result<()> {
    if from.is_empty() || to.is_empty() || from == to {
        return Ok(());
    }
    let from_dir = root.join(from.path_segment());
    if !from_dir.exists() {
        return Ok(());
    }
    let to_dir = root.join(to.path_segment());
    let mut moved = 0usize;
    for entry in fs::read_dir(&from_dir)? {
        let entry = entry?;
        if !entry.path().is_file() {
            continue;
        }
        let target = to_dir.join(entry.file_name());
        if target.exists() {
            continue;
        }
        fs::create_dir_all(&to_dir)?;
        match fs::rename(entry.path(), &target) {
            Ok(()) => {}
            Err(_) => {
                fs::copy(entry.path(), &target)?;
                fs::remove_file(entry.path())?;
            }
        }
        moved += 1;
    }
    if moved > 0 {
        log::info!(
            "channel credentials migrated owner={} -> owner={} files={moved}",
            from.as_str(),
            to.as_str()
        );
    }
    Ok(())
}

pub fn save_encrypted_json<T: Serialize>(
    owner: &OwnerId,
    channel: &str,
    account_id: &str,
    value: &T,
) -> Result<()> {
    let raw = serde_json::to_string(value)?;
    let enc = local_secret::encrypt_local_secret(&raw)?;
    fs::write(creds_path(owner, channel, account_id, "creds")?, enc)?;
    log::info!(
        "channel credentials saved owner={} channel={channel} account={account_id}",
        owner.as_str()
    );
    Ok(())
}

pub fn load_encrypted_json<T: DeserializeOwned>(
    owner: &OwnerId,
    channel: &str,
    account_id: &str,
) -> Result<Option<T>> {
    let path = creds_path(owner, channel, account_id, "creds")?;
    if !path.exists() {
        return Ok(None);
    }
    let enc = fs::read(&path)?;
    let raw = local_secret::decrypt_local_secret(&enc)?;
    Ok(Some(serde_json::from_str(&raw)?))
}

pub fn save_sync_cursor(
    owner: &OwnerId,
    channel: &str,
    account_id: &str,
    cursor: &str,
) -> Result<()> {
    fs::write(
        creds_path(owner, channel, account_id, "sync")?,
        cursor.as_bytes(),
    )?;
    Ok(())
}

pub fn load_sync_cursor(
    owner: &OwnerId,
    channel: &str,
    account_id: &str,
) -> Result<Option<String>> {
    let path = creds_path(owner, channel, account_id, "sync")?;
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8(fs::read(path)?)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_owner_credentials_moves_files_without_overwriting_target() {
        let dir = tempfile::tempdir().unwrap();
        let from = OwnerId::local_admin();
        let to = OwnerId::new("0ceff437d7ba6420a5d7a38e24bf92a8");
        let from_dir = dir.path().join(from.path_segment());
        let to_dir = dir.path().join(to.path_segment());
        fs::create_dir_all(&from_dir).unwrap();
        fs::create_dir_all(&to_dir).unwrap();
        fs::write(from_dir.join("weixin_default_creds.dat"), "encrypted").unwrap();
        fs::write(from_dir.join("feishu_default_sync.dat"), "cursor").unwrap();
        fs::write(to_dir.join("feishu_default_sync.dat"), "existing").unwrap();

        migrate_owner_credentials_at(dir.path(), &from, &to).unwrap();

        assert!(!from_dir.join("weixin_default_creds.dat").exists());
        assert_eq!(
            fs::read_to_string(to_dir.join("weixin_default_creds.dat")).unwrap(),
            "encrypted"
        );
        assert_eq!(
            fs::read_to_string(to_dir.join("feishu_default_sync.dat")).unwrap(),
            "existing"
        );
        assert!(from_dir.join("feishu_default_sync.dat").exists());
    }
}
