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
#[derive(Default)]
pub struct SkillRegistryStore {
    inner: RwLock<HashMap<String, Arc<SkillRegistry>>>,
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
}
