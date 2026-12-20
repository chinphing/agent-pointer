use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 2000;
const TTL: Duration = Duration::from_secs(3600);

pub struct DedupStore {
    inner: Mutex<HashMap<String, VecDeque<(String, Instant)>>>,
}

impl DedupStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    fn prune(queue: &mut VecDeque<(String, Instant)>) {
        let now = Instant::now();
        while let Some((_, t)) = queue.front() {
            if now.duration_since(*t) > TTL {
                queue.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn is_seen(&self, namespace: &str, message_id: &str) -> bool {
        let mut guard = self.inner.lock();
        let queue = guard.entry(namespace.to_string()).or_default();
        Self::prune(queue);
        queue.iter().any(|(id, _)| id == message_id)
    }

    /// Atomically check and mark a message as seen. Returns true when this call
    /// claimed it (caller should process), false when it was already seen or is
    /// still in flight.
    pub fn claim(&self, namespace: &str, message_id: &str) -> bool {
        if message_id.is_empty() || message_id == "unknown" {
            return true;
        }
        let mut guard = self.inner.lock();
        let queue = guard.entry(namespace.to_string()).or_default();
        Self::prune(queue);
        if queue.iter().any(|(id, _)| id == message_id) {
            return false;
        }
        queue.push_back((message_id.to_string(), Instant::now()));
        while queue.len() > MAX_ENTRIES {
            queue.pop_front();
        }
        true
    }

    pub fn mark_seen(&self, namespace: &str, message_id: &str) {
        let _ = self.claim(namespace, message_id);
    }

    pub fn clear_namespace(&self, namespace: &str) {
        self.inner.lock().remove(namespace);
    }

    /// Legacy helper: check and mark in one step.
    pub fn seen(&self, namespace: &str, message_id: &str) -> bool {
        if self.is_seen(namespace, message_id) {
            return true;
        }
        self.mark_seen(namespace, message_id);
        false
    }
}

impl Default for DedupStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_drops_duplicate_while_first_is_in_flight() {
        let store = DedupStore::new();
        assert!(store.claim("feishu:default", "om_1"));
        // A redelivery arriving before the first handler finishes must not run.
        assert!(!store.claim("feishu:default", "om_1"));
        assert!(store.is_seen("feishu:default", "om_1"));
        assert!(store.claim("feishu:default", "om_2"));
    }

    #[test]
    fn claim_allows_messages_without_a_stable_id() {
        let store = DedupStore::new();
        assert!(store.claim("feishu:default", ""));
        assert!(store.claim("feishu:default", ""));
        assert!(store.claim("feishu:default", "unknown"));
        assert!(store.claim("feishu:default", "unknown"));
    }

    #[test]
    fn claim_is_scoped_per_account() {
        let store = DedupStore::new();
        assert!(store.claim("feishu:default", "om_1"));
        assert!(store.claim("feishu:other", "om_1"));
    }
}
