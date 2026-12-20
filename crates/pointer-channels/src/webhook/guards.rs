use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const RATE_LIMIT_MAX: u32 = 120;
const REPLAY_TTL: Duration = Duration::from_secs(600);
const REPLAY_MAX_ENTRIES: usize = 4096;
/// Platform callbacks older/newer than this are rejected (replay window).
pub const MAX_TIMESTAMP_SKEW_SECS: i64 = 300;

pub struct WebhookGuards {
    rate: Mutex<HashMap<String, (u32, Instant)>>,
    replay: Mutex<HashMap<String, Instant>>,
}

impl WebhookGuards {
    pub fn new() -> Self {
        Self {
            rate: Mutex::new(HashMap::new()),
            replay: Mutex::new(HashMap::new()),
        }
    }

    pub fn check_body_size(len: usize) -> bool {
        len <= MAX_BODY_BYTES
    }

    pub fn check_rate(&self, key: &str) -> bool {
        let mut guard = self.rate.lock();
        let now = Instant::now();
        let entry = guard.entry(key.to_string()).or_insert((0, now));
        if now.duration_since(entry.1) > RATE_LIMIT_WINDOW {
            *entry = (0, now);
        }
        if entry.0 >= RATE_LIMIT_MAX {
            return false;
        }
        entry.0 += 1;
        true
    }

    /// Returns `true` when this request key is fresh; `false` on replay.
    pub fn check_replay(&self, key: &str) -> bool {
        if key.is_empty() {
            return true;
        }
        let mut guard = self.replay.lock();
        let now = Instant::now();
        guard.retain(|_, seen| now.duration_since(*seen) <= REPLAY_TTL);
        if guard.contains_key(key) {
            return false;
        }
        if guard.len() >= REPLAY_MAX_ENTRIES {
            // Drop an arbitrary old entry; the TTL retain above already pruned
            // everything expired, so this only bounds adversarial cardinality.
            if let Some(first) = guard.keys().next().cloned() {
                guard.remove(&first);
            }
        }
        guard.insert(key.to_string(), now);
        true
    }
}

impl Default for WebhookGuards {
    fn default() -> Self {
        Self::new()
    }
}

pub fn is_timestamp_fresh_secs(timestamp: &str, max_skew_secs: i64) -> bool {
    let Ok(ts) = timestamp.trim().parse::<i64>() else {
        return false;
    };
    let now = chrono::Utc::now().timestamp();
    (now - ts).abs() <= max_skew_secs
}

pub fn is_timestamp_fresh_millis(timestamp: &str, max_skew_millis: i64) -> bool {
    let Ok(ts) = timestamp.trim().parse::<i64>() else {
        return false;
    };
    let now = chrono::Utc::now().timestamp_millis();
    (now - ts).abs() <= max_skew_millis
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_key_is_accepted_once() {
        let guards = WebhookGuards::new();
        assert!(guards.check_replay("wecom:tok:nonce-1"));
        assert!(!guards.check_replay("wecom:tok:nonce-1"));
        assert!(guards.check_replay("wecom:tok:nonce-2"));
    }

    #[test]
    fn timestamp_freshness_checks_seconds_and_millis() {
        let now_secs = chrono::Utc::now().timestamp();
        assert!(is_timestamp_fresh_secs(&now_secs.to_string(), 300));
        assert!(!is_timestamp_fresh_secs(
            &(now_secs - 301).to_string(),
            300
        ));
        let now_ms = chrono::Utc::now().timestamp_millis();
        assert!(is_timestamp_fresh_millis(&now_ms.to_string(), 300_000));
        assert!(!is_timestamp_fresh_millis(
            &(now_ms - 301_000).to_string(),
            300_000
        ));
        assert!(!is_timestamp_fresh_secs("not-a-number", 300));
    }
}
