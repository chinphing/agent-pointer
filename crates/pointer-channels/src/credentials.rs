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
