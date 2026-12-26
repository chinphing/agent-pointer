use anyhow::Result;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use parking_lot::Mutex;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::OwnerId;

const PAIRING_CHANNELS: &[&str] = &["feishu", "dingtalk", "wecom", "weixin"];

const PENDING_TTL: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingRecord {
    sender_id: String,
    #[serde(default)]
    issued_at: i64,
}

/// Channel-level activation state. Once the owner approves the first pairing
/// request, the whole channel account is active for all colleagues.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActivationState {
    #[serde(default)]
    pub activated: bool,
    #[serde(default)]
    pub activated_sender_id: Option<String>,
    #[serde(default)]
    pub activated_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingFile {
    #[serde(default)]
    approved: Vec<String>,
    #[serde(default)]
    activation: ActivationState,
}

#[derive(Default)]
pub struct PairingStore {
    approved: Mutex<HashMap<String, HashSet<String>>>,
    pending: Mutex<HashMap<String, HashMap<String, PendingRecord>>>,
    activation: Mutex<HashMap<String, ActivationState>>,
    in_memory: bool,
}

impl PairingStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Test-only store that keeps pairing state in memory without touching
    /// the real app-data directory.
    #[cfg(test)]
    pub fn new_in_memory() -> Self {
        Self {
            in_memory: true,
            ..Self::default()
        }
    }

    fn dir() -> Result<PathBuf> {
        let dir = pointer_core::storage::app_data_dir()?.join("channel_pairing");
        if !dir.exists() {
            fs::create_dir_all(&dir)?;
        }
        Ok(dir)
    }

    fn owner_dir(owner: &OwnerId) -> Result<PathBuf> {
        if owner.is_empty() {
            anyhow::bail!("pairing owner is empty");
        }
        let dir = Self::dir()?.join(owner.path_segment());
        if !dir.exists() {
            fs::create_dir_all(&dir)?;
        }
        Ok(dir)
    }

    fn path(owner: &OwnerId, channel: &str, account_id: &str) -> Result<PathBuf> {
        Ok(Self::owner_dir(owner)?.join(format!("{channel}_{account_id}.json")))
    }

    fn pending_path(owner: &OwnerId, channel: &str, account_id: &str) -> Result<PathBuf> {
        Ok(Self::owner_dir(owner)?.join(format!("{channel}_{account_id}.pending.json")))
    }

    fn legacy_path(channel: &str, account_id: &str) -> Result<PathBuf> {
        Ok(Self::dir()?.join(format!("{channel}_{account_id}.json")))
    }

    fn legacy_pending_path(channel: &str, account_id: &str) -> Result<PathBuf> {
        Ok(Self::dir()?.join(format!("{channel}_{account_id}.pending.json")))
    }

    fn key(owner: &OwnerId, channel: &str, account_id: &str) -> String {
        format!("{}:{}:{}", owner.path_segment(), channel, account_id)
    }

    fn now_ts() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    fn parse_pending_file(raw: &str) -> HashMap<String, PendingRecord> {
        let value: serde_json::Value = serde_json::from_str(raw).unwrap_or(serde_json::Value::Null);
        let Some(obj) = value.as_object() else {
            return HashMap::new();
        };
        let mut out = HashMap::new();
        for (code, entry) in obj {
            if let Some(sender_id) = entry.as_str() {
                out.insert(
                    code.clone(),
                    PendingRecord {
                        sender_id: sender_id.to_string(),
                        issued_at: 0,
                    },
                );
                continue;
            }
            if let Ok(record) = serde_json::from_value::<PendingRecord>(entry.clone()) {
                if !record.sender_id.is_empty() {
                    out.insert(code.clone(), record);
                }
            }
        }
        out
    }

    fn is_expired(record: &PendingRecord, now: i64) -> bool {
        if record.issued_at <= 0 {
            return true;
        }
        now.saturating_sub(record.issued_at) > PENDING_TTL.as_secs() as i64
    }

    fn prune_pending_map(
        map: &mut HashMap<String, PendingRecord>,
        approved_senders: &HashSet<String>,
    ) -> usize {
        let now = Self::now_ts();
        let before = map.len();
        map.retain(|_, record| {
            !approved_senders.contains(&record.sender_id) && !Self::is_expired(record, now)
        });
        before.saturating_sub(map.len())
    }

    fn parse_pairing_file(raw: &str) -> (HashSet<String>, ActivationState) {
        if let Ok(file) = serde_json::from_str::<PairingFile>(raw) {
            let first_approved = file.approved.first().cloned();
            let approved: HashSet<String> = file.approved.into_iter().collect();
            let mut activation = file.activation;
            if !activation.activated && !approved.is_empty() {
                // Legacy approved sender records predate channel activation:
                // treat an existing approval as an already activated channel.
                // The first approved sender is the one who paired first.
                activation.activated = true;
                activation.activated_sender_id = first_approved;
                activation.activated_at = Some(Self::now_ts());
            }
            return (approved, activation);
        }
        if let Ok(approved) = serde_json::from_str::<Vec<String>>(raw) {
            let first_approved = approved.first().cloned();
            let set: HashSet<String> = approved.into_iter().collect();
            let activation = if set.is_empty() {
                ActivationState::default()
            } else {
                ActivationState {
                    activated: true,
                    activated_sender_id: first_approved,
                    activated_at: Some(Self::now_ts()),
                }
            };
            return (set, activation);
        }
        (HashSet::new(), ActivationState::default())
    }

    pub fn load(&self, owner: &OwnerId, channel: &str, account_id: &str) -> Result<()> {
        if self.in_memory {
            return Ok(());
        }
        let mut path = Self::path(owner, channel, account_id)?;
        if !path.exists() && *owner == OwnerId::local_admin() {
            let legacy = Self::legacy_path(channel, account_id)?;
            if legacy.exists() {
                path = legacy;
            }
        }
        if path.exists() {
            let raw = fs::read_to_string(&path)?;
            let (approved, activation) = Self::parse_pairing_file(&raw);
            let key = Self::key(owner, channel, account_id);
            self.approved.lock().insert(key.clone(), approved);
            self.activation.lock().insert(key, activation);
        }
        self.load_pending(owner, channel, account_id)
    }

    /// Load all pairing files from disk once (call at gateway startup).
    pub fn load_all(&self) -> Result<()> {
        let dir = Self::dir()?;
        if !dir.exists() {
            return Ok(());
        }
        let mut targets: Vec<(OwnerId, String, String)> = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
                continue;
            };
            let path = entry.path();
            if path.is_dir() {
                let Ok(bytes) = URL_SAFE_NO_PAD.decode(name.as_bytes()) else {
                    log::warn!("pairing load_all skipped undecodable owner dir={name}");
                    continue;
                };
                let Ok(owner) = String::from_utf8(bytes) else {
                    log::warn!("pairing load_all skipped non-utf8 owner dir={name}");
                    continue;
                };
                let owner = OwnerId::new(owner);
                let mut stems = HashSet::new();
                for child in fs::read_dir(&path)? {
                    let child = child?;
                    let Some(file_name) = child.file_name().to_str().map(|s| s.to_string()) else {
                        continue;
                    };
                    if let Some(stem) = file_name.strip_suffix(".pending.json") {
                        stems.insert(stem.to_string());
                    } else if let Some(stem) = file_name.strip_suffix(".json") {
                        stems.insert(stem.to_string());
                    }
                }
                for stem in stems {
                    let Some((channel, account_id)) = parse_pairing_stem(&stem) else {
                        log::warn!("pairing load_all skipped unknown file stem={stem}");
                        continue;
                    };
                    targets.push((owner.clone(), channel, account_id));
                }
            } else {
                let stem = if let Some(stem) = name.strip_suffix(".pending.json") {
                    stem.to_string()
                } else if let Some(stem) = name.strip_suffix(".json") {
                    stem.to_string()
                } else {
                    continue;
                };
                let Some((channel, account_id)) = parse_pairing_stem(&stem) else {
                    log::warn!("pairing load_all skipped unknown file stem={stem}");
                    continue;
                };
                targets.push((OwnerId::local_admin(), channel, account_id));
            }
        }
        for (owner, channel, account_id) in targets {
            if let Err(e) = self.load(&owner, &channel, &account_id) {
                log::warn!(
                    "pairing load_all failed owner={} channel={channel} account={account_id}: {e:#}",
                    owner.as_str()
                );
            }
        }
        Ok(())
    }

    /// Move owner-scoped pairing files to another owner namespace when the
    /// target file does not exist yet. Used on desktop when the owner follows
    /// the logged-in user id.
    pub fn migrate_owner_to(&self, from: &OwnerId, to: &OwnerId) -> Result<()> {
        if self.in_memory || from.is_empty() || to.is_empty() || from == to {
            return Ok(());
        }
        let dir = Self::dir()?;
        migrate_owner_to_at(&dir, from, to)
    }

    /// Move legacy root-level pairing files into a specific owner namespace.
    /// Called when a legacy config is migrated to an administrator owner.
    pub fn migrate_legacy_to(&self, owner: &OwnerId) -> Result<()> {
        if owner.is_empty() {
            return Ok(());
        }
        let dir = Self::dir()?;
        let mut stems = HashSet::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
                continue;
            };
            if entry.path().is_dir() {
                continue;
            }
            if let Some(stem) = name.strip_suffix(".pending.json") {
                stems.insert(stem.to_string());
            } else if let Some(stem) = name.strip_suffix(".json") {
                stems.insert(stem.to_string());
            }
        }
        for stem in stems {
            let Some((channel, account_id)) = parse_pairing_stem(&stem) else {
                continue;
            };
            let target = Self::path(owner, &channel, &account_id)?;
            if target.exists() {
                continue;
            }
            let legacy = Self::legacy_path(&channel, &account_id)?;
            if legacy.exists() {
                fs::copy(&legacy, &target)?;
            }
            let legacy_pending = Self::legacy_pending_path(&channel, &account_id)?;
            if legacy_pending.exists() {
                let target_pending = Self::pending_path(owner, &channel, &account_id)?;
                if !target_pending.exists() {
                    fs::copy(&legacy_pending, &target_pending)?;
                }
            }
            self.load(owner, &channel, &account_id)?;
        }
        Ok(())
    }

    pub fn load_pending(&self, owner: &OwnerId, channel: &str, account_id: &str) -> Result<()> {
        if self.in_memory {
            return Ok(());
        }
        let mut path = Self::pending_path(owner, channel, account_id)?;
        if !path.exists() && *owner == OwnerId::local_admin() {
            let legacy = Self::legacy_pending_path(channel, account_id)?;
            if legacy.exists() {
                path = legacy;
            }
        }
        if !path.exists() {
            return Ok(());
        }
        let raw = fs::read_to_string(&path)?;
        let mut pending = Self::parse_pending_file(&raw);
        let key = Self::key(owner, channel, account_id);
        let approved = self
            .approved
            .lock()
            .get(&key)
            .cloned()
            .unwrap_or_default();
        let removed = Self::prune_pending_map(&mut pending, &approved);
        if removed > 0 {
            log::info!(
                "pairing pending pruned owner={} channel={channel} account={account_id} removed={removed}",
                owner.as_str()
            );
        }
        if pending.is_empty() {
            self.pending.lock().remove(&key);
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            return Ok(());
        }
        self.pending.lock().insert(key, pending);
        Ok(())
    }

    pub fn save(&self, owner: &OwnerId, channel: &str, account_id: &str) -> Result<()> {
        if self.in_memory {
            return Ok(());
        }
        let key = Self::key(owner, channel, account_id);
        let set = self.approved.lock().get(&key).cloned().unwrap_or_default();
        let activation = self
            .activation
            .lock()
            .get(&key)
            .cloned()
            .unwrap_or_default();
        let file = PairingFile {
            approved: set.into_iter().collect(),
            activation,
        };
        fs::write(
            Self::path(owner, channel, account_id)?,
            serde_json::to_string_pretty(&file)?,
        )?;
        Ok(())
    }

    fn save_pending(&self, owner: &OwnerId, channel: &str, account_id: &str) -> Result<()> {
        if self.in_memory {
            return Ok(());
        }
        let key = Self::key(owner, channel, account_id);
        let pending = self
            .pending
            .lock()
            .get(&key)
            .cloned()
            .unwrap_or_default();
        let path = Self::pending_path(owner, channel, account_id)?;
        if pending.is_empty() {
            if path.exists() {
                fs::remove_file(path)?;
            }
            return Ok(());
        }
        fs::write(path, serde_json::to_string_pretty(&pending)?)?;
        Ok(())
    }

    pub fn activation(&self, owner: &OwnerId, channel: &str, account_id: &str) -> ActivationState {
        let key = Self::key(owner, channel, account_id);
        self.activation
            .lock()
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    pub fn is_allowed(
        &self,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
        sender_id: &str,
        dm_policy: &str,
        allow_from: &[String],
        is_group: bool,
    ) -> PairingDecision {
        if dm_policy == "disabled" {
            return PairingDecision::Deny;
        }
        let explicitly_allowed = allow_from.iter().any(|x| x == "*" || x == sender_id);
        if is_group {
            if dm_policy == "open" || explicitly_allowed {
                return PairingDecision::Allow;
            }
            if dm_policy == "allowlist" {
                return PairingDecision::Deny;
            }
            let key = Self::key(owner, channel, account_id);
            let activated = self
                .activation
                .lock()
                .get(&key)
                .map(|a| a.activated)
                .unwrap_or(false);
            return if activated {
                PairingDecision::Allow
            } else {
                PairingDecision::Deny
            };
        }
        if dm_policy == "open" || explicitly_allowed {
            return PairingDecision::Allow;
        }
        if dm_policy == "allowlist" {
            return PairingDecision::Deny;
        }
        let key = Self::key(owner, channel, account_id);
        let activated = self
            .activation
            .lock()
            .get(&key)
            .map(|a| a.activated)
            .unwrap_or(false);
        if activated {
            return PairingDecision::Allow;
        }
        PairingDecision::NeedPairing
    }

    pub fn issue_code(
        &self,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
        sender_id: &str,
    ) -> (String, i64) {
        let code: String = rand::thread_rng()
            .sample_iter(&rand::distributions::Alphanumeric)
            .take(8)
            .map(char::from)
            .collect();
        let key = Self::key(owner, channel, account_id);
        let now = Self::now_ts();
        let approved = self.approved.lock().get(&key).cloned().unwrap_or_default();
        {
            let mut guard = self.pending.lock();
            let map = guard.entry(key).or_default();
            Self::prune_pending_map(map, &approved);
            map.retain(|_, record| record.sender_id != sender_id);
            map.insert(
                code.clone(),
                PendingRecord {
                    sender_id: sender_id.to_string(),
                    issued_at: now,
                },
            );
        }
        if let Err(e) = self.save_pending(owner, channel, account_id) {
            log::warn!(
                "pairing pending save failed owner={} channel={channel} account={account_id}: {e:#}",
                owner.as_str()
            );
        }
        log::info!(
            "pairing issued owner={} channel={channel} account={account_id} sender={sender_id} code={code}",
            owner.as_str()
        );
        (code, now)
    }

    pub fn approve(
        &self,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
        code: &str,
    ) -> Result<bool> {
        self.load_pending(owner, channel, account_id)?;
        let key = Self::key(owner, channel, account_id);
        let normalized = code.trim();
        let matched = {
            let pending = self.pending.lock();
            pending.get(&key).and_then(|m| {
                m.iter()
                    .find(|(c, _)| c.as_str() == normalized || c.eq_ignore_ascii_case(normalized))
                    .map(|(c, r)| (c.clone(), r.sender_id.clone()))
            })
        };
        let Some((matched_code, sender)) = matched else {
            let count = self
                .pending
                .lock()
                .get(&key)
                .map(|m| m.len())
                .unwrap_or(0);
            log::warn!(
                "pairing approve miss owner={} channel={channel} account={account_id} code={normalized} pending_count={count}",
                owner.as_str()
            );
            return Ok(false);
        };
        self.approved
            .lock()
            .entry(key.clone())
            .or_default()
            .insert(sender.clone());
        {
            let mut guard = self.pending.lock();
            if let Some(map) = guard.get_mut(&key) {
                map.clear();
            }
        }
        self.activation.lock().insert(
            key,
            ActivationState {
                activated: true,
                activated_sender_id: Some(sender.clone()),
                activated_at: Some(Self::now_ts()),
            },
        );
        self.save(owner, channel, account_id)?;
        if let Err(e) = self.save_pending(owner, channel, account_id) {
            log::warn!(
                "pairing pending save failed owner={} channel={channel} account={account_id}: {e:#}",
                owner.as_str()
            );
        }
        log::info!(
            "pairing approved owner={} channel={channel} account={account_id} sender={sender} code={matched_code}",
            owner.as_str()
        );
        Ok(true)
    }

    pub fn list_pending(
        &self,
        owner: &OwnerId,
        channel: &str,
        account_id: &str,
    ) -> Vec<(String, String, i64)> {
        let key = Self::key(owner, channel, account_id);
        let approved = self.approved.lock().get(&key).cloned().unwrap_or_default();
        let mut guard = self.pending.lock();
        let map = guard.entry(key).or_default();
        let removed = Self::prune_pending_map(map, &approved);
        if removed > 0 {
            log::info!(
                "pairing pending pruned on list owner={} channel={channel} account={account_id} removed={removed}",
                owner.as_str()
            );
            let _ = self.save_pending(owner, channel, account_id);
        }
        map.iter()
            .map(|(code, record)| (code.clone(), record.sender_id.clone(), record.issued_at))
            .collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PairingDecision {
    Allow,
    Deny,
    NeedPairing,
}

fn parse_pairing_stem(stem: &str) -> Option<(String, String)> {
    for channel in PAIRING_CHANNELS {
        let prefix = format!("{channel}_");
        if let Some(account_id) = stem.strip_prefix(&prefix) {
            if !account_id.is_empty() {
                return Some((channel.to_string(), account_id.to_string()));
            }
        }
    }
    None
}

fn migrate_owner_to_at(dir: &Path, from: &OwnerId, to: &OwnerId) -> Result<()> {
    let from_dir = dir.join(from.path_segment());
    if !from_dir.exists() {
        return Ok(());
    }
    let to_dir = dir.join(to.path_segment());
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
            "pairing migrated owner={} -> owner={} files={moved}",
            from.as_str(),
            to.as_str()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_pending_without_timestamp_is_expired() {
        let record = PendingRecord {
            sender_id: "u1".into(),
            issued_at: 0,
        };
        assert!(PairingStore::is_expired(&record, PairingStore::now_ts()));
    }

    #[test]
    fn fresh_pending_is_not_expired() {
        let now = PairingStore::now_ts();
        let record = PendingRecord {
            sender_id: "u1".into(),
            issued_at: now,
        };
        assert!(!PairingStore::is_expired(&record, now));
    }

    #[test]
    fn parse_pairing_stem_wecom_default() {
        assert_eq!(
            parse_pairing_stem("wecom_default"),
            Some(("wecom".into(), "default".into()))
        );
    }

    #[test]
    fn parse_pairing_stem_unknown() {
        assert_eq!(parse_pairing_stem("unknown_default"), None);
    }

    #[test]
    fn legacy_approved_array_activates_channel() {
        let (approved, activation) = PairingStore::parse_pairing_file(r#"["alice"]"#);
        assert!(approved.contains("alice"));
        assert!(activation.activated);
        assert_eq!(activation.activated_sender_id.as_deref(), Some("alice"));
    }

    #[test]
    fn legacy_approved_array_keeps_first_sender_as_owner() {
        let (_, activation) = PairingStore::parse_pairing_file(r#"["owner","colleague"]"#);
        assert_eq!(activation.activated_sender_id.as_deref(), Some("owner"));
    }

    #[test]
    fn empty_pairing_file_is_not_activated() {
        let (approved, activation) = PairingStore::parse_pairing_file("[]");
        assert!(approved.is_empty());
        assert!(!activation.activated);
    }

    #[test]
    fn first_dm_pairs_then_whole_channel_is_active() {
        let store = PairingStore::new_in_memory();
        let owner = OwnerId::new("owner-a");
        let (channel, account) = ("feishu", "default");

        assert_eq!(
            store.is_allowed(&owner, channel, account, "alice", "pairing", &[], false),
            PairingDecision::NeedPairing
        );
        let (code, _) = store.issue_code(&owner, channel, account, "alice");
        assert!(store.approve(&owner, channel, account, &code).unwrap());
        assert!(store.activation(&owner, channel, account).activated);

        // Once activated, other colleagues' DMs and group messages need no pairing.
        assert_eq!(
            store.is_allowed(&owner, channel, account, "bob", "pairing", &[], false),
            PairingDecision::Allow
        );
        assert_eq!(
            store.is_allowed(&owner, channel, account, "bob", "pairing", &[], true),
            PairingDecision::Allow
        );
    }

    #[test]
    fn group_never_triggers_pairing_before_activation() {
        let store = PairingStore::new_in_memory();
        let owner = OwnerId::new("owner-a");
        assert_eq!(
            store.is_allowed(&owner, "feishu", "default", "alice", "pairing", &[], true),
            PairingDecision::Deny
        );
        assert!(store.list_pending(&owner, "feishu", "default").is_empty());
    }

    #[test]
    fn allowlist_is_not_bypassed_by_activation() {
        let store = PairingStore::new_in_memory();
        let owner = OwnerId::new("owner-a");
        let (code, _) = store.issue_code(&owner, "feishu", "default", "alice");
        assert!(store.approve(&owner, "feishu", "default", &code).unwrap());

        assert_eq!(
            store.is_allowed(&owner, "feishu", "default", "bob", "allowlist", &[], false),
            PairingDecision::Deny
        );
        assert_eq!(
            store.is_allowed(
                &owner,
                "feishu",
                "default",
                "bob",
                "allowlist",
                &["bob".to_string()],
                false
            ),
            PairingDecision::Allow
        );
    }

    #[test]
    fn pairing_state_is_isolated_per_owner() {
        let store = PairingStore::new_in_memory();
        let owner_a = OwnerId::new("owner-a");
        let owner_b = OwnerId::new("owner-b");
        let (code, _) = store.issue_code(&owner_a, "feishu", "default", "alice");
        assert!(store.approve(&owner_a, "feishu", "default", &code).unwrap());

        assert!(store.activation(&owner_a, "feishu", "default").activated);
        assert!(!store.activation(&owner_b, "feishu", "default").activated);
        assert_eq!(
            store.is_allowed(&owner_b, "feishu", "default", "bob", "pairing", &[], false),
            PairingDecision::NeedPairing
        );
    }

    #[test]
    fn open_and_disabled_policies() {
        let store = PairingStore::new_in_memory();
        let owner = OwnerId::new("owner-a");
        assert_eq!(
            store.is_allowed(&owner, "feishu", "default", "alice", "open", &[], false),
            PairingDecision::Allow
        );
        assert_eq!(
            store.is_allowed(&owner, "feishu", "default", "alice", "disabled", &[], false),
            PairingDecision::Deny
        );
    }

    #[test]
    fn migrate_owner_to_moves_files_without_overwriting_target() {
        let dir = tempfile::tempdir().unwrap();
        let from = OwnerId::local_admin();
        let to = OwnerId::new("0ceff437d7ba6420a5d7a38e24bf92a8");
        let from_dir = dir.path().join(from.path_segment());
        let to_dir = dir.path().join(to.path_segment());
        fs::create_dir_all(&from_dir).unwrap();
        fs::create_dir_all(&to_dir).unwrap();
        fs::write(from_dir.join("feishu_default.json"), "{}").unwrap();
        fs::write(from_dir.join("dingtalk_default.json"), "source").unwrap();
        fs::write(to_dir.join("dingtalk_default.json"), "target").unwrap();

        migrate_owner_to_at(dir.path(), &from, &to).unwrap();

        assert!(!from_dir.join("feishu_default.json").exists());
        assert!(to_dir.join("feishu_default.json").exists());
        assert_eq!(
            fs::read_to_string(to_dir.join("dingtalk_default.json")).unwrap(),
            "target"
        );
        assert!(from_dir.join("dingtalk_default.json").exists());
    }
}
