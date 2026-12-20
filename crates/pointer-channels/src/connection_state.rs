use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::config::OwnerId;

static CONNECTED: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();

fn store() -> &'static Mutex<HashMap<String, bool>> {
    CONNECTED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn key(owner: &OwnerId, channel: &str, account_id: &str) -> String {
    format!("{}:{}:{}", owner.as_str(), channel, account_id)
}

pub fn set_connected(owner: &OwnerId, channel: &str, account_id: &str, connected: bool) {
    if owner.is_empty() {
        return;
    }
    let k = key(owner, channel, account_id);
    if connected {
        store().lock().insert(k, true);
    } else {
        store().lock().remove(&k);
    }
}

pub fn is_connected(owner: &OwnerId, channel: &str, account_id: &str) -> bool {
    if owner.is_empty() {
        return false;
    }
    store()
        .lock()
        .get(&key(owner, channel, account_id))
        .copied()
        .unwrap_or(false)
}

/// Marks connected on creation; clears on drop (disconnect / task end).
pub struct ConnectionGuard {
    owner: OwnerId,
    channel: String,
    account_id: String,
}

impl ConnectionGuard {
    pub fn connect(owner: &OwnerId, channel: &str, account_id: &str) -> Self {
        set_connected(owner, channel, account_id, true);
        Self {
            owner: owner.clone(),
            channel: channel.into(),
            account_id: account_id.into(),
        }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        set_connected(&self.owner, &self.channel, &self.account_id, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_state_is_isolated_per_owner() {
        let a = OwnerId::new("conn-owner-a");
        let b = OwnerId::new("conn-owner-b");
        set_connected(&a, "feishu", "default", true);
        assert!(is_connected(&a, "feishu", "default"));
        assert!(!is_connected(&b, "feishu", "default"));
        {
            let _guard = ConnectionGuard::connect(&a, "dingtalk", "default");
            assert!(is_connected(&a, "dingtalk", "default"));
            assert!(!is_connected(&b, "dingtalk", "default"));
        }
        assert!(!is_connected(&a, "dingtalk", "default"));
    }
}
