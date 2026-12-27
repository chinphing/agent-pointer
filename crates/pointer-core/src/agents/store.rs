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
///
/// `conversation_overlays` holds per-conversation snapshots built at turn start for
/// session-level summoning (an expert plugin's agents loaded into a fork of the base
/// catalog). A conversation with no overlay falls back to the user's base catalog.
#[derive(Default)]
pub struct AgentRegistryStore {
    inner: RwLock<HashMap<String, Arc<AgentRegistry>>>,
    conversation_overlays: RwLock<HashMap<String, Arc<AgentRegistry>>>,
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

    /// Registry for one conversation: the conversation overlay when present, else
    /// the user's base catalog. Sub-agent / member resolution goes through here so a
    /// summoned expert's agents are visible only inside that conversation.
    pub fn for_conversation(
        &self,
        session_user_id: &str,
        conversation_id: &str,
    ) -> Arc<AgentRegistry> {
        let cid = conversation_id.trim();
        if !cid.is_empty() {
            if let Some(overlay) = self.conversation_overlays.read().get(cid).cloned() {
                return overlay;
            }
        }
        self.for_user(session_user_id)
    }

    /// Install / replace the overlay for `conversation_id` (turn start rebuilds it).
    pub fn set_conversation_overlay(&self, conversation_id: &str, registry: Arc<AgentRegistry>) {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return;
        }
        self.conversation_overlays
            .write()
            .insert(cid.to_string(), registry);
    }

    /// Drop the overlay for `conversation_id` (no expert summoned this turn).
    pub fn clear_conversation_overlay(&self, conversation_id: &str) {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return;
        }
        self.conversation_overlays.write().remove(cid);
    }

    /// Snapshot the overlay currently installed for `conversation_id`
    /// (`None` = no overlay). Paired with [`Self::restore_conversation_overlay`]
    /// to undo a one-turn summons override.
    pub fn conversation_overlay(&self, conversation_id: &str) -> Option<Arc<AgentRegistry>> {
        let cid = conversation_id.trim();
        if cid.is_empty() {
            return None;
        }
        self.conversation_overlays.read().get(cid).cloned()
    }

    /// Restore a snapshot taken by [`Self::conversation_overlay`]:
    /// `Some(registry)` reinstalls it, `None` clears the overlay.
    pub fn restore_conversation_overlay(
        &self,
        conversation_id: &str,
        overlay: Option<Arc<AgentRegistry>>,
    ) {
        match overlay {
            Some(registry) => self.set_conversation_overlay(conversation_id, registry),
            None => self.clear_conversation_overlay(conversation_id),
        }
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

    #[test]
    fn overlay_snapshot_and_restore_roundtrip() {
        let store = AgentRegistryStore::new();
        let base = store.for_user("carol");
        let overlay = Arc::new(base.fork());
        store.set_conversation_overlay("conv-1", overlay.clone());

        let snapshot = store.conversation_overlay("conv-1");
        assert!(snapshot.is_some());
        store.clear_conversation_overlay("conv-1");
        assert!(store.conversation_overlay("conv-1").is_none());
        store.restore_conversation_overlay("conv-1", snapshot);
        let restored = store.for_conversation("carol", "conv-1");
        assert!(Arc::ptr_eq(&restored, &overlay));

        // No overlay → snapshot None → restore clears the temporary overlay.
        let temp = Arc::new(base.fork());
        store.set_conversation_overlay("conv-2", temp);
        store.restore_conversation_overlay("conv-2", None);
        assert!(store.conversation_overlay("conv-2").is_none());
        assert!(Arc::ptr_eq(
            &store.for_conversation("carol", "conv-2"),
            &base
        ));
    }
}
