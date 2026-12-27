//! Per-user skill catalog store.
//!
//! Disk `user_settings` are isolated by uid; skill **catalogs** must match that
//! contract. A process-global [`super::SkillRegistry`] was overwritten by whoever
//! last called `reload_meta` (settings LocalEnv vs chat DockerEnv), so concurrent
//! users saw each other's paths or an empty list.
//!
//! Keyed by [`crate::user_key::user_key`] — same normalization as home volumes.

use super::SkillRegistry;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;

/// Process-wide map: `user_key(uid)` → that user's skill catalog.
///
/// `conversation_overlays` holds per-conversation snapshots built at turn start for
/// session-level summoning (an expert plugin's skills loaded into a fork of the base
/// catalog). A conversation with no overlay falls back to the user's base catalog.
#[derive(Default)]
pub struct SkillRegistryStore {
    inner: RwLock<HashMap<String, Arc<SkillRegistry>>>,
    conversation_overlays: RwLock<HashMap<String, Arc<SkillRegistry>>>,
}

impl SkillRegistryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registry for `session_user_id` (empty → anon bucket).
    pub fn for_user(&self, session_user_id: &str) -> Arc<SkillRegistry> {
        let key = crate::user_key::user_key(session_user_id);
        if let Some(existing) = self.inner.read().get(&key).cloned() {
            return existing;
        }
        let mut g = self.inner.write();
        g.entry(key)
            .or_insert_with(|| Arc::new(SkillRegistry::new()))
            .clone()
    }

    /// Registry for one conversation: the conversation overlay when present, else
    /// the user's base catalog. `skill_read` resolves through here so a summoned
    /// expert's skills are readable only inside that conversation.
    pub fn for_conversation(
        &self,
        session_user_id: &str,
        conversation_id: &str,
    ) -> Arc<SkillRegistry> {
        let cid = conversation_id.trim();
        if !cid.is_empty() {
            if let Some(overlay) = self.conversation_overlays.read().get(cid).cloned() {
                return overlay;
            }
        }
        self.for_user(session_user_id)
    }

    /// Install / replace the overlay for `conversation_id` (turn start rebuilds it).
    pub fn set_conversation_overlay(&self, conversation_id: &str, registry: Arc<SkillRegistry>) {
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
    pub fn conversation_overlay(&self, conversation_id: &str) -> Option<Arc<SkillRegistry>> {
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
        overlay: Option<Arc<SkillRegistry>>,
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
    use crate::models::SkillDef;

    fn sample(id: &str, source: &str) -> SkillDef {
        SkillDef {
            id: id.into(),
            name: id.into(),
            description: "d".into(),
            tags: vec![],
            system_prompt: String::new(),
            tool_names: vec![],
            scenario: String::new(),
            builtin: false,
            resource_files: vec![],
            source: Some(source.into()),
            provenance: "org".into(),
            mutable: false,
            plugin_id: None,
            default_enabled: false,
            ..Default::default()
        }
    }

    #[test]
    fn distinct_users_get_isolated_registries() {
        let store = SkillRegistryStore::new();
        let a = store.for_user("alice");
        let b = store.for_user("bob");
        a.register(sample("only-a", "/host/alice/skill"));
        b.register(sample("only-b", "/guest/bob/skill"));
        assert!(a.get("only-a").is_some());
        assert!(a.get("only-b").is_none());
        assert!(b.get("only-b").is_some());
        assert!(b.get("only-a").is_none());
        assert_eq!(
            a.get("only-a").unwrap().source.as_deref(),
            Some("/host/alice/skill")
        );
        assert_eq!(
            b.get("only-b").unwrap().source.as_deref(),
            Some("/guest/bob/skill")
        );
    }

    #[test]
    fn same_user_returns_same_arc() {
        let store = SkillRegistryStore::new();
        let a1 = store.for_user("alice");
        let a2 = store.for_user("alice");
        assert!(Arc::ptr_eq(&a1, &a2));
    }

    #[test]
    fn reload_on_a_does_not_clear_b() {
        let store = SkillRegistryStore::new();
        let a = store.for_user("alice");
        let b = store.for_user("bob");
        a.register(sample("only-a", "/host/alice/skill"));
        b.register(sample("only-b", "/guest/bob/skill"));
        // No env bound → reload_meta skips wipe; either way B must keep its entry.
        let _ = a.reload_meta(None);
        assert!(
            b.get("only-b").is_some(),
            "alice reload must not clear bob's skill catalog"
        );
        assert_eq!(
            b.get("only-b").unwrap().source.as_deref(),
            Some("/guest/bob/skill")
        );
    }

    #[test]
    fn conversation_overlay_is_scoped_to_one_conversation() {
        let store = SkillRegistryStore::new();
        let base = store.for_user("alice");
        base.register(sample("base-skill", "/host/alice/base"));
        let overlay = Arc::new(base.fork());
        overlay.register(sample("expert-skill", "/host/alice/expert"));
        store.set_conversation_overlay("conv-1", overlay);

        let summoned = store.for_conversation("alice", "conv-1");
        assert!(summoned.get("expert-skill").is_some());
        assert!(summoned.get("base-skill").is_some());

        let other = store.for_conversation("alice", "conv-2");
        assert!(other.get("expert-skill").is_none());
        assert!(other.get("base-skill").is_some());
        // 基表没被 overlay 污染。
        assert!(base.get("expert-skill").is_none());
    }

    #[test]
    fn clearing_overlay_falls_back_to_user_registry() {
        let store = SkillRegistryStore::new();
        let base = store.for_user("alice");
        base.register(sample("base-skill", "/host/alice/base"));
        let overlay = Arc::new(base.fork());
        overlay.register(sample("expert-skill", "/host/alice/expert"));
        store.set_conversation_overlay("conv-1", overlay);
        assert!(store.for_conversation("alice", "conv-1").get("expert-skill").is_some());

        store.clear_conversation_overlay("conv-1");
        let reg = store.for_conversation("alice", "conv-1");
        assert!(reg.get("expert-skill").is_none());
        assert!(reg.get("base-skill").is_some());
    }

    #[test]
    fn overlay_snapshot_and_restore_roundtrip() {
        let store = SkillRegistryStore::new();
        let base = store.for_user("alice");
        base.register(sample("base-skill", "/host/alice/base"));
        let overlay = Arc::new(base.fork());
        overlay.register(sample("expert-skill", "/host/alice/expert"));
        store.set_conversation_overlay("conv-1", overlay.clone());

        // Snapshot the existing overlay, replace it, then restore.
        let snapshot = store.conversation_overlay("conv-1");
        assert!(snapshot.is_some());
        store.clear_conversation_overlay("conv-1");
        assert!(store
            .for_conversation("alice", "conv-1")
            .get("expert-skill")
            .is_none());
        store.restore_conversation_overlay("conv-1", snapshot);
        let restored = store.for_conversation("alice", "conv-1");
        assert!(Arc::ptr_eq(&restored, &overlay));
        assert!(restored.get("expert-skill").is_some());

        // Snapshot of a conversation with no overlay restores to "no overlay".
        assert!(store.conversation_overlay("conv-2").is_none());
        let temp = Arc::new(base.fork());
        store.set_conversation_overlay("conv-2", temp);
        store.restore_conversation_overlay("conv-2", None);
        assert!(store.conversation_overlay("conv-2").is_none());
        assert!(Arc::ptr_eq(
            &store.for_conversation("alice", "conv-2"),
            &base
        ));
    }
}
