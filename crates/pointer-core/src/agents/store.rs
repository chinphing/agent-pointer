//! Per-user agent catalog store.
//!
//! External agents live under each user's home tree. A process-global
//! [`super::AgentRegistry`] let one user's `reload_external` pollute another's
//! view. Isolation matches disk settings / [`crate::skills::SkillRegistryStore`].

use super::{register_builtin_agents, AgentRegistry};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;

/// Process-wide map: `user_key(uid)` → that user's agent catalog (builtins seeded).
#[derive(Default)]
pub struct AgentRegistryStore {
    inner: RwLock<HashMap<String, Arc<AgentRegistry>>>,
}

impl AgentRegistryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registry for `session_user_id` (empty → anon bucket). Builtins registered once.
    pub fn for_user(&self, session_user_id: &str) -> Arc<AgentRegistry> {
        let key = crate::user_key::user_key(session_user_id);
        if let Some(existing) = self.inner.read().get(&key).cloned() {
            return existing;
        }
        let mut g = self.inner.write();
        g.entry(key)
            .or_insert_with(|| {
                let reg = Arc::new(AgentRegistry::new());
                register_builtin_agents(&reg);
                reg
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_users_get_isolated_agent_registries() {
        let store = AgentRegistryStore::new();
        let a = store.for_user("alice");
        let b = store.for_user("bob");
        // Builtins seeded in each bucket.
        assert!(a.get("general").is_some() || a.get("coder").is_some());
        assert!(!Arc::ptr_eq(&a, &b));
        let b_before = b.list().len();
        // Reload on A must not drop B's builtins / membership.
        let _ = a.reload_external(None);
        assert!(b.list().iter().any(|d| d.builtin));
        assert_eq!(
            b.list().len(),
            b_before,
            "alice reload_external must not change bob's agent membership"
        );
    }

    #[test]
    fn same_user_returns_same_arc() {
        let store = AgentRegistryStore::new();
        let a1 = store.for_user("carol");
        let a2 = store.for_user("carol");
        assert!(Arc::ptr_eq(&a1, &a2));
    }
}
