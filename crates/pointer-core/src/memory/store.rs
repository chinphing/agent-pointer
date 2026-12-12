//! Bounded curated memory (MEMORY.md + USER.md) with frozen system-prompt snapshot.

use anyhow::{anyhow, Context, Result};
use parking_lot::RwLock;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::env::session_env::{user_env, EnvUse};
use crate::env::Environment;
use crate::user_storage::memories_root_dir;

pub const ENTRY_DELIMITER: &str = "\n§\n";
pub const DEFAULT_MEMORY_CHAR_LIMIT: usize = 2200;
pub const DEFAULT_USER_CHAR_LIMIT: usize = 1375;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTarget {
    Memory,
    User,
}

impl MemoryTarget {
    fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "memory" => Some(Self::Memory),
            "user" => Some(Self::User),
            _ => None,
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::Memory => "MEMORY.md",
            Self::User => "USER.md",
        }
    }

    fn block_title(self) -> &'static str {
        match self {
            Self::Memory => "MEMORY (agent notes)",
            Self::User => "USER PROFILE (who the user is)",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct MemoryStoreInner {
    memory_entries: Vec<String>,
    user_entries: Vec<String>,
    snapshot_memory: String,
    snapshot_user: String,
    hydrated: bool,
}

type MemorySlot = Arc<RwLock<MemoryStoreInner>>;

pub struct MemoryStore {
    slots: RwLock<HashMap<String, MemorySlot>>,
}

impl MemoryStore {
    pub fn open_default() -> Result<Self> {
        let marker = memories_root_dir()?;
        log::info!(
            "memory: store ready; files are written under each user data tree ({})",
            marker.display()
        );
        Ok(Self {
            slots: RwLock::new(HashMap::new()),
        })
    }

    /// 调用方给出的目录不再作为记忆文件的位置。文件写到该用户的 data/memories。
    pub fn open_in_dir(memories_root: PathBuf) -> Self {
        log::warn!(
            "memory: ignoring supplied root {}; files go to the user data tree",
            memories_root.display()
        );
        Self {
            slots: RwLock::new(HashMap::new()),
        }
    }

    fn slot_key(session_user_id: &str) -> String {
        session_user_id.trim().to_string()
    }

    fn slot(&self, session_user_id: &str) -> MemorySlot {
        let key = Self::slot_key(session_user_id);
        {
            let g = self.slots.read();
            if let Some(slot) = g.get(&key) {
                return slot.clone();
            }
        }
        let mut g = self.slots.write();
        g.entry(key)
            .or_insert_with(|| Arc::new(RwLock::new(MemoryStoreInner::default())))
            .clone()
    }

    /// 记忆文件所在的执行环境（**后台用途**）。
    ///
    /// 记忆是后台上下文：容器 / 远端档位下只复用已存在的用户环境，拿不到就报错。
    /// **不回落**宿主视图——回落会把笔记写到容器看不见的地方（容器的 `~/.pointer` 就是
    /// 用户卷的挂载源，写到宿主别处等于写丢）。
    fn env_for(session_user_id: &str) -> Result<Arc<dyn Environment>> {
        user_env(session_user_id, EnvUse::Background)
    }

    /// Load this user's files into an isolated in-memory slot (idempotent).
    pub fn ensure_loaded(&self, session_user_id: &str) -> Result<()> {
        let slot = self.slot(session_user_id);
        if slot.read().hydrated {
            return Ok(());
        }
        let env = Self::env_for(session_user_id)?;
        self.reload_into(env.as_ref(), &slot, session_user_id)
    }

    /// Switch-style alias used by chat/tool paths; does not clobber other users.
    pub fn ensure_session_user(&self, session_user_id: &str) -> Result<()> {
        self.ensure_loaded(session_user_id)
    }

    pub fn reload_snapshot_for_conversation(&self, conversation_id: &str) -> Result<()> {
        let uid = crate::user_storage::session_user_id_for_conversation(conversation_id)?;
        self.reload_snapshot_for(&uid)
    }

    /// 记忆目录（**环境坐标**）：`env.data_root()/memories`。
    pub fn memories_dir_for_user(&self, session_user_id: &str) -> Result<PathBuf> {
        let env = Self::env_for(session_user_id)?;
        Self::user_base_dir(env.as_ref())
    }

    /// 记忆目录（**环境坐标**）：`env.data_root()/memories`。
    ///
    /// local 档位就是宿主上的用户数据卷（`{app_data}/users/{key}/home/.pointer/memories`），
    /// 容器档位是容器里的 `~/.pointer/memories`——两者是同一份卷（`~/.pointer` 的挂载源），
    /// 所以目录必须由环境回答，不能由进程所在的宿主推。
    fn user_base_dir(env: &dyn Environment) -> Result<PathBuf> {
        let data_root = env.data_root();
        if data_root.as_os_str().is_empty() {
            anyhow::bail!("执行环境缺少数据卷根，无法读写记忆");
        }
        Ok(data_root.join("memories"))
    }

    pub fn reload_snapshot_for(&self, session_user_id: &str) -> Result<()> {
        let slot = self.slot(session_user_id);
        let env = Self::env_for(session_user_id)?;
        self.reload_into(env.as_ref(), &slot, session_user_id)
    }

    fn reload_into(
        &self,
        env: &dyn Environment,
        slot: &MemorySlot,
        session_user_id: &str,
    ) -> Result<()> {
        let base_dir = Self::user_base_dir(env)?;
        env.create_dir_all(&base_dir)
            .with_context(|| format!("create memories dir {}", base_dir.display()))?;
        let memory_entries =
            Self::read_entries(env, &base_dir.join(MemoryTarget::Memory.file_name()))?;
        let user_entries = Self::read_entries(env, &base_dir.join(MemoryTarget::User.file_name()))?;
        let snapshot_memory = Self::render_snapshot_block(
            MemoryTarget::Memory,
            &memory_entries,
            DEFAULT_MEMORY_CHAR_LIMIT,
        );
        let snapshot_user =
            Self::render_snapshot_block(MemoryTarget::User, &user_entries, DEFAULT_USER_CHAR_LIMIT);
        let mut g = slot.write();
        g.memory_entries = memory_entries;
        g.user_entries = user_entries;
        g.snapshot_memory = snapshot_memory;
        g.snapshot_user = snapshot_user;
        g.hydrated = true;
        log::info!(
            "memory: reloaded snapshot session_user_id={} memory_entries={} user_entries={}",
            session_user_id.trim(),
            g.memory_entries.len(),
            g.user_entries.len()
        );
        Ok(())
    }

    /// Cacheable system slices to append after `[Environment]`.
    pub fn snapshot_blocks(
        &self,
        session_user_id: &str,
        memory_enabled: bool,
        user_profile_enabled: bool,
    ) -> Vec<String> {
        if let Err(e) = self.ensure_loaded(session_user_id) {
            log::warn!(
                "memory: ensure_loaded failed session_user_id={}: {e:#}",
                session_user_id.trim()
            );
            return Vec::new();
        }
        let slot = self.slot(session_user_id);
        let g = slot.read();
        let mut out = Vec::new();
        if memory_enabled && !g.snapshot_memory.is_empty() {
            out.push(g.snapshot_memory.clone());
        }
        if user_profile_enabled && !g.snapshot_user.is_empty() {
            out.push(g.snapshot_user.clone());
        }
        out
    }

    pub fn dispatch_tool(&self, session_user_id: &str, args: &Value) -> Result<String> {
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let target = args
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or("memory");
        let target = MemoryTarget::parse(target)
            .ok_or_else(|| anyhow!("Invalid target '{target}'. Use 'memory' or 'user'."))?;
        let content = args.get("content").and_then(|v| v.as_str());
        let old_text = args.get("old_text").and_then(|v| v.as_str());

        let memory_limit = args
            .get("_memory_char_limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MEMORY_CHAR_LIMIT);
        let user_limit = args
            .get("_user_char_limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_USER_CHAR_LIMIT);

        let env = Self::env_for(session_user_id)?;
        let result = match action {
            "add" => {
                let content = content
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!("Content is required for 'add'."))?;
                self.add(
                    env.as_ref(),
                    session_user_id,
                    target,
                    content,
                    memory_limit,
                    user_limit,
                )?
            }
            "replace" => {
                let old_text = old_text
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!("old_text is required for 'replace'."))?;
                let content = content
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!("content is required for 'replace'."))?;
                self.replace(
                    env.as_ref(),
                    session_user_id,
                    target,
                    old_text,
                    content,
                    memory_limit,
                    user_limit,
                )?
            }
            "remove" => {
                let old_text = old_text
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!("old_text is required for 'remove'."))?;
                self.remove(env.as_ref(), session_user_id, target, old_text)?
            }
            _ => {
                return Err(anyhow!(
                    "Unknown action '{action}'. Use: add, replace, remove."
                ))
            }
        };
        Ok(serde_json::to_string(&result)?)
    }

    fn add(
        &self,
        env: &dyn Environment,
        session_user_id: &str,
        target: MemoryTarget,
        content: &str,
        memory_limit: usize,
        user_limit: usize,
    ) -> Result<Value> {
        let limit = self.char_limit(target, memory_limit, user_limit);
        let slot = self.slot(session_user_id);
        let mut g = slot.write();
        self.reload_target_under_lock(env, &mut g, target)?;
        let entries = self.entries_mut(&mut g, target);
        if entries.iter().any(|e| e == content) {
            return Ok(self.success_response(
                target,
                entries,
                limit,
                Some("Entry already exists (no duplicate added)."),
            ));
        }
        let mut trial = entries.clone();
        trial.push(content.to_string());
        let new_total = Self::joined_len(&trial);
        if new_total > limit {
            let current = Self::joined_len(entries);
            return Ok(json!({
                "success": false,
                "error": format!(
                    "Memory at {current}/{limit} chars. Adding this entry ({} chars) would exceed the limit. Consolidate with replace/remove, then retry.",
                    content.chars().count()
                ),
                "current_entries": entries.clone(),
                "usage": format!("{current}/{limit}"),
            }));
        }
        entries.push(content.to_string());
        let out_entries = entries.clone();
        self.persist_under_lock(env, &g, target)?;
        Ok(self.success_response(target, &out_entries, limit, Some("Entry added.")))
    }

    fn replace(
        &self,
        env: &dyn Environment,
        session_user_id: &str,
        target: MemoryTarget,
        old_text: &str,
        new_content: &str,
        memory_limit: usize,
        user_limit: usize,
    ) -> Result<Value> {
        let limit = self.char_limit(target, memory_limit, user_limit);
        let slot = self.slot(session_user_id);
        let mut g = slot.write();
        self.reload_target_under_lock(env, &mut g, target)?;
        let entries = self.entries_mut(&mut g, target);
        let matches: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.contains(old_text))
            .map(|(i, _)| i)
            .collect();
        if matches.is_empty() {
            return Ok(json!({
                "success": false,
                "error": format!("No entry matched '{old_text}'."),
            }));
        }
        if matches.len() > 1 {
            let unique: std::collections::HashSet<_> =
                matches.iter().map(|i| &entries[*i]).collect();
            if unique.len() > 1 {
                let previews: Vec<String> = matches
                    .iter()
                    .map(|i| truncate_preview(&entries[*i], 80))
                    .collect();
                return Ok(json!({
                    "success": false,
                    "error": format!("Multiple entries matched '{old_text}'. Be more specific."),
                    "matches": previews,
                }));
            }
        }
        let idx = matches[0];
        let mut trial = entries.clone();
        trial[idx] = new_content.to_string();
        let new_total = Self::joined_len(&trial);
        if new_total > limit {
            let current = Self::joined_len(entries);
            return Ok(json!({
                "success": false,
                "error": format!(
                    "Replacement would put memory at {new_total}/{limit} chars. Shorten or remove other entries first."
                ),
                "current_entries": entries.clone(),
                "usage": format!("{current}/{limit}"),
            }));
        }
        entries[idx] = new_content.to_string();
        let out_entries = entries.clone();
        self.persist_under_lock(env, &g, target)?;
        Ok(self.success_response(target, &out_entries, limit, Some("Entry replaced.")))
    }

    fn remove(
        &self,
        env: &dyn Environment,
        session_user_id: &str,
        target: MemoryTarget,
        old_text: &str,
    ) -> Result<Value> {
        let limit = DEFAULT_MEMORY_CHAR_LIMIT; // usage string only
        let user_limit = DEFAULT_USER_CHAR_LIMIT;
        let slot = self.slot(session_user_id);
        let mut g = slot.write();
        self.reload_target_under_lock(env, &mut g, target)?;
        let entries = self.entries_mut(&mut g, target);
        let matches: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.contains(old_text))
            .map(|(i, _)| i)
            .collect();
        if matches.is_empty() {
            return Ok(json!({
                "success": false,
                "error": format!("No entry matched '{old_text}'."),
            }));
        }
        if matches.len() > 1 {
            let unique: std::collections::HashSet<_> =
                matches.iter().map(|i| &entries[*i]).collect();
            if unique.len() > 1 {
                let previews: Vec<String> = matches
                    .iter()
                    .map(|i| truncate_preview(&entries[*i], 80))
                    .collect();
                return Ok(json!({
                    "success": false,
                    "error": format!("Multiple entries matched '{old_text}'. Be more specific."),
                    "matches": previews,
                }));
            }
        }
        entries.remove(matches[0]);
        let out_entries = entries.clone();
        self.persist_under_lock(env, &g, target)?;
        let lim = self.char_limit(target, limit, user_limit);
        Ok(self.success_response(target, &out_entries, lim, Some("Entry removed.")))
    }

    fn success_response(
        &self,
        target: MemoryTarget,
        entries: &[String],
        limit: usize,
        message: Option<&str>,
    ) -> Value {
        let current = Self::joined_len(entries);
        let pct = if limit > 0 {
            ((current as f64 / limit as f64) * 100.0).min(100.0) as u32
        } else {
            0
        };
        let mut o = json!({
            "success": true,
            "target": match target { MemoryTarget::Memory => "memory", MemoryTarget::User => "user" },
            "entries": entries,
            "usage": format!("{pct}% — {current}/{limit} chars"),
            "entry_count": entries.len(),
        });
        if let Some(m) = message {
            o["message"] = json!(m);
        }
        o
    }

    fn path_for(env: &dyn Environment, target: MemoryTarget) -> Result<PathBuf> {
        Ok(Self::user_base_dir(env)?.join(target.file_name()))
    }

    fn char_limit(&self, target: MemoryTarget, memory_limit: usize, user_limit: usize) -> usize {
        match target {
            MemoryTarget::Memory => memory_limit,
            MemoryTarget::User => user_limit,
        }
    }

    fn entries_mut<'a>(
        &self,
        g: &'a mut MemoryStoreInner,
        target: MemoryTarget,
    ) -> &'a mut Vec<String> {
        match target {
            MemoryTarget::Memory => &mut g.memory_entries,
            MemoryTarget::User => &mut g.user_entries,
        }
    }

    fn reload_target_under_lock(
        &self,
        env: &dyn Environment,
        g: &mut MemoryStoreInner,
        target: MemoryTarget,
    ) -> Result<()> {
        let path = Self::path_for(env, target)?;
        if let Some(bak) = Self::detect_external_drift(
            env,
            &path,
            self.char_limit(target, DEFAULT_MEMORY_CHAR_LIMIT, DEFAULT_USER_CHAR_LIMIT),
        )? {
            return Err(anyhow!(
                "Refusing to write {}: external drift detected. Backup: {}",
                path.display(),
                bak.display()
            ));
        }
        let fresh = Self::read_entries(env, &path)?;
        match target {
            MemoryTarget::Memory => g.memory_entries = fresh,
            MemoryTarget::User => g.user_entries = fresh,
        }
        Ok(())
    }

    fn persist_under_lock(
        &self,
        env: &dyn Environment,
        g: &MemoryStoreInner,
        target: MemoryTarget,
    ) -> Result<()> {
        let entries = match target {
            MemoryTarget::Memory => &g.memory_entries,
            MemoryTarget::User => &g.user_entries,
        };
        Self::write_entries(env, &Self::path_for(env, target)?, entries)
    }

    fn read_entries(env: &dyn Environment, path: &Path) -> Result<Vec<String>> {
        if !env.exists(path) {
            return Ok(vec![]);
        }
        let raw = env
            .read_to_string(path)
            .with_context(|| format!("read memory file {}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(vec![]);
        }
        let entries: Vec<String> = raw
            .split(ENTRY_DELIMITER)
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(String::from)
            .collect();
        Ok(dedupe_preserve_order(entries))
    }

    /// 原子写：先写 `*.md.tmp` 再 `env.rename`。
    ///
    /// 落盘坐标与原子性都由环境回答——容器档位下 `write_file_sync` / `rename` 是环境侧
    /// 的写入与改名，不再假设进程就在宿主上。**必须 fsync**：记忆丢了没有第二次机会，
    /// 只进页缓存的字节被 kill / 断电就没了。
    fn write_entries(env: &dyn Environment, path: &Path, entries: &[String]) -> Result<()> {
        if let Some(parent) = path.parent() {
            env.create_dir_all(parent)?;
        }
        let content = if entries.is_empty() {
            String::new()
        } else {
            entries.join(ENTRY_DELIMITER)
        };
        let tmp = path.with_extension("md.tmp");
        env.write_file_sync(&tmp, content.as_bytes())
            .with_context(|| format!("create temp memory file {}", tmp.display()))?;
        env.rename(&tmp, path)
            .with_context(|| format!("atomic rename to {}", path.display()))?;
        Ok(())
    }

    fn render_snapshot_block(target: MemoryTarget, entries: &[String], limit: usize) -> String {
        if entries.is_empty() {
            return String::new();
        }
        let content = entries.join(ENTRY_DELIMITER);
        let current = content.chars().count();
        let pct = if limit > 0 {
            ((current as f64 / limit as f64) * 100.0).min(100.0) as u32
        } else {
            0
        };
        let sep = "═".repeat(46);
        format!(
            "{sep}\n{} [{pct}% — {current}/{limit} chars]\n{sep}\n{content}",
            target.block_title()
        )
    }

    fn joined_len(entries: &[String]) -> usize {
        if entries.is_empty() {
            return 0;
        }
        entries.join(ENTRY_DELIMITER).chars().count()
    }

    fn detect_external_drift(
        env: &dyn Environment,
        path: &Path,
        char_limit: usize,
    ) -> Result<Option<PathBuf>> {
        if !env.exists(path) {
            return Ok(None);
        }
        let raw = env.read_to_string(path)?;
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let parsed: Vec<String> = raw
            .split(ENTRY_DELIMITER)
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(String::from)
            .collect();
        let roundtrip = parsed.join(ENTRY_DELIMITER);
        let max_entry = parsed.iter().map(|e| e.chars().count()).max().unwrap_or(0);
        let drift = raw.trim() != roundtrip || max_entry > char_limit;
        if !drift {
            return Ok(None);
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let bak = path.with_extension(format!("md.bak.{ts}"));
        env.copy_file(path, &bak)?;
        log::warn!(
            "memory: external drift on {}; backup at {}",
            path.display(),
            bak.display()
        );
        Ok(Some(bak))
    }
}

pub fn memories_dir() -> Result<PathBuf> {
    memories_root_dir()
}

fn dedupe_preserve_order(entries: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .filter(|e| seen.insert(e.clone()))
        .collect()
}

fn truncate_preview(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    format!("{}...", s.chars().take(max).collect::<String>())
}

/// Count non-synthetic user turns in history (for memory review nudge).
pub fn count_real_user_turns(history: &[crate::models::ChatMessage]) -> u32 {
    history
        .iter()
        .filter(|m| matches!(m.role, crate::models::Role::User))
        .filter(|m| !crate::message_context::is_synthetic_user_content(&m.content))
        .count() as u32
}

pub fn memory_review_due(user_turns: u32, interval: u32) -> bool {
    interval > 0 && user_turns > 0 && user_turns.is_multiple_of(interval)
}

pub fn skill_review_due(cumulative_tool_iters: u32, interval: u32) -> bool {
    interval > 0 && cumulative_tool_iters > 0 && cumulative_tool_iters.is_multiple_of(interval)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{ChatMessage, Role};
    use crate::test_support::{isolate_app_data_dir, AppDataDirGuard};

    /// 隔离 app data，并把这些用例钉在**容器档位**口径上（per-user 记忆树，按用户隔离；
    /// local 档位按单机单用户共用宿主目录）。档位 guard 必须活到用例结束，随返回值交回。
    fn isolated_store() -> (AppDataDirGuard, crate::env::TestTierOverride, MemoryStore) {
        let guard = isolate_app_data_dir();
        let tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        let store = MemoryStore::open_default().unwrap();
        (guard, tier, store)
    }

    /// 记忆读写走 `user_env(uid, EnvUse::Background)`：先把该用户的环境登记进用户索引
    /// （根就在本用例的临时 app data 下），公开入口才能按用户拿到同一棵树。
    fn register_user_env(uid: &str) {
        let layout = crate::user_data_paths::ensure_user_layout(
            uid,
            "",
            crate::env::skill_bucket_mode_for_user(uid),
        )
        .expect("user layout");
        crate::env::session_env::remember_user_env_for_test(
            uid,
            &layout.home,
            &layout.data,
            &layout.data.join("workspaces"),
        );
    }

    /// 摘掉用户级环境缓存。
    ///
    /// 缓存是**进程级**的：留着就把「指向已删临时目录的环境」递给下一个用例
    /// （每个用例各自一个临时 app data 根），所以用例结束要清掉自己用过的用户。
    fn forget_user_env(uid: &str) {
        crate::env::session_env::forget_user_env(&crate::user_key::user_key(uid));
    }

    #[test]
    fn add_replace_remove_roundtrip() {
        let (_guard, _tier, store) = isolated_store();
        let uid = "mem-roundtrip";
        register_user_env(uid);
        store.reload_snapshot_for(uid).unwrap();
        let add = store
            .dispatch_tool(
                uid,
                &json!({"action": "add", "target": "memory", "content": "Prefers Rust"}),
            )
            .unwrap();
        assert!(add.contains("\"success\":true"));
        let rep = store
            .dispatch_tool(
                uid,
                &json!({
                    "action": "replace",
                    "target": "memory",
                    "old_text": "Rust",
                    "content": "Prefers Rust and TypeScript"
                }),
            )
            .unwrap();
        assert!(rep.contains("\"success\":true"));
        let rem = store
            .dispatch_tool(
                uid,
                &json!({
                    "action": "remove",
                    "target": "memory",
                    "old_text": "TypeScript"
                }),
            )
            .unwrap();
        assert!(rem.contains("\"success\":true"));
        store.reload_snapshot_for(uid).unwrap();
        let blocks = store.snapshot_blocks(uid, true, false);
        assert!(blocks.is_empty());
        forget_user_env(uid);
    }

    #[test]
    fn per_user_memory_dirs_are_isolated() {
        let (_guard, _tier, store) = isolated_store();
        let (uid_a, uid_b) = ("mem-iso-a", "mem-iso-b");
        register_user_env(uid_a);
        register_user_env(uid_b);
        store
            .dispatch_tool(
                uid_a,
                &json!({"action": "add", "target": "memory", "content": "A note"}),
            )
            .unwrap();
        store
            .dispatch_tool(
                uid_b,
                &json!({"action": "add", "target": "memory", "content": "B note"}),
            )
            .unwrap();
        store.reload_snapshot_for(uid_a).unwrap();
        let blocks = store.snapshot_blocks(uid_a, true, false);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].contains("A note"));
        assert!(!blocks[0].contains("B note"));
        store.reload_snapshot_for(uid_b).unwrap();
        let blocks_b = store.snapshot_blocks(uid_b, true, false);
        assert!(blocks_b[0].contains("B note"));
        assert!(!blocks_b[0].contains("A note"));
        let dir_a = crate::user_data_paths::memories_host_dir(uid_a, "").unwrap();
        let dir_b = crate::user_data_paths::memories_host_dir(uid_b, "").unwrap();
        assert_ne!(dir_a, dir_b);
        assert!(dir_a.join("MEMORY.md").is_file());
        assert!(dir_b.join("MEMORY.md").is_file());
        assert!(
            !dir_a.starts_with(crate::user_storage::memories_root_dir().unwrap()),
            "记忆不能写回系统目录的 memories/"
        );
        forget_user_env(uid_a);
        forget_user_env(uid_b);
    }

    #[test]
    fn concurrent_users_do_not_share_snapshot_slot() {
        let (_guard, _tier, store) = isolated_store();
        let (uid_a, uid_b) = ("mem-cc-a", "mem-cc-b");
        register_user_env(uid_a);
        register_user_env(uid_b);
        let store = std::sync::Arc::new(store);
        std::thread::scope(|scope| {
            let a = store.clone();
            scope.spawn(move || {
                a.dispatch_tool(
                    uid_a,
                    &json!({"action": "add", "target": "memory", "content": "A concurrent"}),
                )
                .unwrap();
                a.reload_snapshot_for(uid_a).unwrap();
                let blocks = a.snapshot_blocks(uid_a, true, false);
                assert!(blocks[0].contains("A concurrent"));
                assert!(!blocks[0].contains("B concurrent"));
            });
            let b = store.clone();
            scope.spawn(move || {
                b.dispatch_tool(
                    uid_b,
                    &json!({"action": "add", "target": "memory", "content": "B concurrent"}),
                )
                .unwrap();
                b.reload_snapshot_for(uid_b).unwrap();
                let blocks = b.snapshot_blocks(uid_b, true, false);
                assert!(blocks[0].contains("B concurrent"));
                assert!(!blocks[0].contains("A concurrent"));
            });
        });
        forget_user_env(uid_a);
        forget_user_env(uid_b);
    }

    /// 记忆按 `EnvUse::Background` 取环境：写与读都落在**环境**给出的数据卷里。
    #[test]
    fn memory_roundtrip_through_background_env() {
        let (_guard, _tier, store) = isolated_store();
        let uid = "mem-bg-roundtrip";
        register_user_env(uid);
        let env = MemoryStore::env_for(uid).expect("background env");
        let base = MemoryStore::user_base_dir(env.as_ref()).expect("memories dir");
        assert!(
            base.starts_with(env.data_root()),
            "记忆目录必须由环境的数据卷根拼出来：{}",
            base.display()
        );

        let out = store
            .dispatch_tool(
                uid,
                &json!({"action": "add", "target": "memory", "content": "背景环境笔记"}),
            )
            .unwrap();
        assert!(out.contains("\"success\":true"));

        let raw = env
            .read_to_string(&base.join("MEMORY.md"))
            .expect("read memory file through env");
        assert!(raw.contains("背景环境笔记"));

        // 换一个 store（空 slots）读回：读路径同样走环境，而不是进程所在的宿主。
        let fresh = MemoryStore::open_default().unwrap();
        let blocks = fresh.snapshot_blocks(uid, true, false);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].contains("背景环境笔记"));
        forget_user_env(uid);
    }

    /// 环境回答不了数据卷根时报错，**不回落**宿主目录。
    #[test]
    fn env_without_data_root_fails_closed() {
        let (_guard, _tier, store) = isolated_store();
        let uid = "mem-fail-closed";
        let slot = store.slot(uid);
        // 整机 `LocalEnv` 的 `data_root` 是空的：它描述的是「整机宿主」，不是用户卷。
        let host_root = tempfile::tempdir().expect("temp host root");
        let host_only = crate::env::LocalEnv::new(host_root.path());
        let err = store
            .reload_into(&host_only, &slot, uid)
            .expect_err("没有数据卷根必须报错");
        assert!(
            err.to_string().contains("数据卷根"),
            "unexpected error: {err:#}"
        );
        assert_eq!(
            std::fs::read_dir(host_root.path()).expect("read host root").count(),
            0,
            "记忆不能回落到宿主目录"
        );
        assert!(!slot.read().hydrated, "失败不应把槽位标成已加载");
    }

    /// 拿不到用户环境（空用户 id）时明确报错，而不是写进某个宿主目录。
    #[test]
    fn empty_user_id_reports_missing_env() {
        let (_guard, _tier, store) = isolated_store();
        let err = store.ensure_loaded("").expect_err("空用户 id 必须报错");
        assert!(
            err.to_string().contains("无法确定用户"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn review_due_every_n_turns() {
        assert!(!memory_review_due(0, 10));
        assert!(!memory_review_due(9, 10));
        assert!(memory_review_due(10, 10));
        assert!(!memory_review_due(11, 10));
    }

    #[test]
    fn count_skips_synthetic_users() {
        let history = vec![
            ChatMessage {
                turn_elapsed_ms: None,
                id: "1".into(),
                role: Role::User,
                content: "hello".into(),
                status: "done".into(),
                created_at: 0,
                tool_calls: None,
                tool_call_id: None,
                tool_name: None,
                error_message: None,
                reasoning: None,
                thoughts: None,
                headline: None,
                raw_content: None,
                tool_raw_output: None,
                agent_id: None,
                agent_instance_id: None,
                agent_name: None,
                agent_trace: None,
                image_slot_labels: None,
                images_base64: None,
                computer_round_screen_rel_path: None,
                ui_bindings: None,
                context_state: None,
                attachments: None,
                anchor_message_id: None,
                trace_id: None,
                task_id: None,
                spawn_depth: None,
                agent_chain: None,
            },
            ChatMessage {
                turn_elapsed_ms: None,
                id: "2".into(),
                role: Role::User,
                content: "[Conversation summary (auto-compression)] foo".into(),
                status: "done".into(),
                created_at: 0,
                tool_calls: None,
                tool_call_id: None,
                tool_name: None,
                error_message: None,
                reasoning: None,
                thoughts: None,
                headline: None,
                raw_content: None,
                tool_raw_output: None,
                agent_id: None,
                agent_instance_id: None,
                agent_name: None,
                agent_trace: None,
                image_slot_labels: None,
                images_base64: None,
                computer_round_screen_rel_path: None,
                ui_bindings: None,
                context_state: None,
                attachments: None,
                anchor_message_id: None,
                trace_id: None,
                task_id: None,
                spawn_depth: None,
                agent_chain: None,
            },
        ];
        assert_eq!(count_real_user_turns(&history), 1);
    }
}
