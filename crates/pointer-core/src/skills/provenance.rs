//! Skill provenance and mutation policy (Hermes-aligned).

use super::external::{manifest_path_in_dir, system_skills_dir};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const BUNDLED_MANIFEST: &str = ".bundled_manifest";
const USAGE_JSON: &str = ".usage.json";
const EXTERNAL_PROBE_MARKER: &str = "external_skills_probe_done";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkillProvenanceKind {
    System,
    User,
    /// Codex / Agent `~/.agents/skills` compatibility path (read-only in Pointer).
    External,
    /// 企业控制面下发（用户树 `skills/org`，只读策略）。
    Org,
}

impl SkillProvenanceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::External => "external",
            Self::Org => "org",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UsageRecord {
    #[serde(default)]
    pinned: bool,
    #[serde(default, rename = "agentCreated")]
    agent_created: bool,
    #[serde(default, rename = "importedFrom")]
    imported_from: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct UsageStore {
    #[serde(default)]
    skills: HashMap<String, UsageRecord>,
}

pub fn skill_dir_hash(
    env: &dyn crate::env::Environment,
    skill_dir: &Path,
) -> Result<String> {
    let manifest = manifest_path_in_dir(env, skill_dir)
        .ok_or_else(|| anyhow!("missing SKILL.md in {}", skill_dir.display()))?;
    let bytes = env.read_file(&manifest)?;
    let digest = Sha256::digest(bytes);
    Ok(format!("{:x}", digest))
}

pub fn read_bundled_manifest_names(root: &Path) -> HashSet<String> {
    let path = root.join(BUNDLED_MANIFEST);
    let Ok(io) = crate::env::io_for_path(&path) else {
        return HashSet::new();
    };
    if !io.exists(&path) {
        return HashSet::new();
    }
    let Ok(raw) = io.read_to_string(&path) else {
        return HashSet::new();
    };
    raw.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            Some(line.split(':').next()?.trim().to_string())
        })
        .collect()
}

pub fn read_bundled_origin_hash(root: &Path, skill_id: &str) -> Option<String> {
    let path = root.join(BUNDLED_MANIFEST);
    let raw = crate::env::io_for_path(&path)
        .ok()?
        .read_to_string(&path)
        .ok()?;
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, ':');
        let name = parts.next()?.trim();
        if name == skill_id {
            return parts.next().map(str::trim).map(str::to_string);
        }
    }
    None
}

pub fn upsert_bundled_manifest_entry(root: &Path, skill_id: &str, hash: &str) -> Result<()> {
    let path = root.join(BUNDLED_MANIFEST);
    let io = crate::env::io_for_path(&path)?;
    upsert_bundled_manifest_entry_in(io.as_ref(), root, skill_id, hash)
}

/// 显式注入环境的版本。
///
/// 系统技能桶的初始化（`ensure_user_layout` → 技能桶软链）必须走这里：`io_for_path`
/// 对宿主路径会回落到 `process_io()`，那条路要重新推导一次环境，不如由调用方把已经
/// 拿到的宿主 IO 直接传进来。
pub(crate) fn upsert_bundled_manifest_entry_in(
    io: &dyn crate::env::Environment,
    root: &Path,
    skill_id: &str,
    hash: &str,
) -> Result<()> {
    let path = root.join(BUNDLED_MANIFEST);
    let mut lines: Vec<String> = if io.exists(&path) {
        io.read_to_string(&path)?
            .lines()
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    let entry = format!("{skill_id}:{hash}");
    let mut replaced = false;
    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed
            .split(':')
            .next()
            .is_some_and(|n| n.trim() == skill_id)
        {
            *line = entry.clone();
            replaced = true;
            break;
        }
    }
    if !replaced {
        lines.push(entry);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    atomic_write_in(io, &path, out.as_bytes())?;
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let io = crate::env::io_for_path(path)?;
    atomic_write_in(io.as_ref(), path, bytes)
}

fn atomic_write_in(io: &dyn crate::env::Environment, path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("invalid path: {}", path.display()))?;
    io.create_dir_all(parent)?;
    let tmp = path.with_extension("tmp");
    io.write_file(&tmp, bytes)?;
    io.rename(&tmp, path)?;
    Ok(())
}

fn usage_path(env: &dyn crate::env::Environment) -> Result<PathBuf> {
    // 使用记录跟着**用户技能库**走：导入写的是 `skills_dir(env)`，读也必须读同一份，
    // 否则容器 / 多用户档位下用户 pin 与 agent-created 标记永远读不到。
    Ok(super::external::skills_dir(env)?.join(USAGE_JSON))
}

/// Usage store for an explicit skills root — the same directory imports write
/// into, so callers that inject a root need no process env.
fn usage_path_at(root: &Path) -> PathBuf {
    root.join(USAGE_JSON)
}

fn load_usage(env: &dyn crate::env::Environment) -> UsageStore {
    let Ok(path) = usage_path(env) else {
        return UsageStore::default();
    };
    load_usage_at_path(&path)
}

fn load_usage_at_path(path: &Path) -> UsageStore {
    let Ok(io) = crate::env::io_for_path(path) else {
        return UsageStore::default();
    };
    if !io.exists(path) {
        return UsageStore::default();
    }
    io.read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_usage(env: &dyn crate::env::Environment, store: &UsageStore) -> Result<()> {
    save_usage_at_path(&usage_path(env)?, store)
}

fn save_usage_at_path(path: &Path, store: &UsageStore) -> Result<()> {
    let io = crate::env::io_for_path(path)?;
    if let Some(parent) = path.parent() {
        io.create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    io.write_file(&tmp, serde_json::to_string_pretty(store)?.as_bytes())?;
    io.rename(&tmp, path)?;
    Ok(())
}

pub fn mark_agent_created(
    env: &dyn crate::env::Environment,
    skill_id: &str,
    imported_from: Option<&str>,
) {
    // `load_usage` 本身不失败（读不到就返回默认值），原来那层 `Ok(..) else return`
    // 的 else 永远不执行，clippy 的等价化因此推断不出错误类型，直接摊平。
    let mut store = load_usage(env);
    mark_in_store(&mut store, skill_id, imported_from);
    if let Err(e) = save_usage(env, &store) {
        log::warn!("provenance: save usage failed for {skill_id}: {e:#}");
    }
}

/// Same record, written under an explicit skills root (no env).
pub fn mark_agent_created_at(root: &Path, skill_id: &str, imported_from: Option<&str>) {
    let path = usage_path_at(root);
    let mut store = load_usage_at_path(&path);
    mark_in_store(&mut store, skill_id, imported_from);
    if let Err(e) = save_usage_at_path(&path, &store) {
        log::warn!("provenance: save usage failed for {skill_id}: {e:#}");
    }
}

fn mark_in_store(store: &mut UsageStore, skill_id: &str, imported_from: Option<&str>) {
    let rec = store.skills.entry(skill_id.trim().to_string()).or_default();
    rec.agent_created = true;
    if let Some(src) = imported_from.filter(|s| !s.is_empty()) {
        rec.imported_from = Some(src.to_string());
    }
}

/// 从 origin manifest 里删掉一条（技能下架时用）。
pub fn remove_manifest_entry(root: &Path, skill_id: &str) -> Result<()> {
    let path = root.join(BUNDLED_MANIFEST);
    let io = crate::env::io_for_path(&path)?;
    if !io.exists(&path) {
        return Ok(());
    }
    let kept: Vec<String> = io
        .read_to_string(&path)?
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return true;
            }
            trimmed.split(':').next().map(str::trim) != Some(skill_id)
        })
        .map(str::to_string)
        .collect();
    if kept.iter().all(|line| line.trim().is_empty()) {
        let _ = io.remove_file(&path);
        return Ok(());
    }
    let mut body = kept.join("\n");
    body.push('\n');
    atomic_write(&path, body.as_bytes())?;
    Ok(())
}

pub fn is_pinned(env: &dyn crate::env::Environment, skill_id: &str) -> bool {
    load_usage(env)
        .skills
        .get(skill_id)
        .is_some_and(|r| r.pinned)
}

pub fn is_system_bundled(skill_id: &str) -> bool {
    system_skills_dir()
        .ok()
        .map(|root| read_bundled_manifest_names(&root).contains(skill_id))
        .unwrap_or(false)
}

pub fn is_agent_created(env: &dyn crate::env::Environment, skill_id: &str) -> bool {
    if is_system_bundled(skill_id) {
        return false;
    }
    let usage = load_usage(env);
    if usage.skills.get(skill_id).is_some_and(|r| r.agent_created) {
        return true;
    }
    // Under user dir and not in bundled manifest => treat as user/agent skill.
    let Ok(root) = super::external::skills_dir(env) else {
        return false;
    };
    let dir = root.join(skill_id);
    crate::env::io_for_path(&dir)
        .ok()
        .and_then(|io| io.metadata(&dir).ok())
        .is_some_and(|meta| meta.is_dir)
}

pub fn is_curation_eligible(env: &dyn crate::env::Environment, skill_id: &str) -> bool {
    is_agent_created(env, skill_id) && !is_pinned(env, skill_id)
}

pub fn resolve_provenance_for_path(skill_id: &str, skill_dir: &Path) -> SkillProvenanceKind {
    if super::external::is_agents_skills_path(skill_dir) {
        return SkillProvenanceKind::External;
    }
    if super::external::is_org_skills_path(skill_dir) {
        return SkillProvenanceKind::Org;
    }
    if super::external::is_system_skills_path(skill_dir) {
        return SkillProvenanceKind::System;
    }
    let _ = skill_id;
    SkillProvenanceKind::User
}

pub fn is_mutable(
    env: &dyn crate::env::Environment,
    skill_id: &str,
    skill_dir: &Path,
) -> bool {
    match resolve_provenance_for_path(skill_id, skill_dir) {
        SkillProvenanceKind::System
        | SkillProvenanceKind::External
        | SkillProvenanceKind::Org => false,
        SkillProvenanceKind::User => !is_pinned(env, skill_id),
    }
}

pub fn external_probe_marker_path() -> Result<PathBuf> {
    Ok(super::external::pointer_home_dir()?.join(EXTERNAL_PROBE_MARKER))
}

pub fn should_prompt_external_import() -> bool {
    external_probe_marker_path()
        .ok()
        .and_then(|p| crate::env::io_for_path(&p).ok().map(|io| !io.exists(&p)))
        .unwrap_or(false)
}

pub fn mark_external_import_prompt_done() -> Result<()> {
    let path = external_probe_marker_path()?;
    atomic_write(&path, b"")?;
    Ok(())
}

pub fn sync_bundled_entry_if_unchanged(
    env: &dyn crate::env::Environment,
    root: &Path,
    skill_id: &str,
    skill_dir: &Path,
) -> Result<bool> {
    let hash = skill_dir_hash(env, skill_dir)?;
    if let Some(origin) = read_bundled_origin_hash(root, skill_id) {
        if origin != hash {
            log::info!("bundled skill user-modified, skip sync: {skill_id}");
            return Ok(false);
        }
    }
    upsert_bundled_manifest_entry(root, skill_id, &hash)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn bundled_manifest_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        upsert_bundled_manifest_entry(root, "alpha", "hash1").unwrap();
        upsert_bundled_manifest_entry(root, "beta", "hash2").unwrap();
        let names = read_bundled_manifest_names(root);
        assert!(names.contains("alpha"));
        assert!(names.contains("beta"));
        assert_eq!(
            read_bundled_origin_hash(root, "alpha").as_deref(),
            Some("hash1")
        );
    }

    /// 使用记录跟着**用户技能库**走：导入写进去的那份，`is_agent_created` 必须读得到。
    ///
    /// 以前读的是进程 `~/.pointer/skills/.usage.json`，而导入写的是会话用户库——
    /// 容器 / 多用户档位下「agent 创建」标记永远读不到（用户 pin 同样丢）。
    #[test]
    fn usage_record_lives_in_the_session_user_library() {
        let home = tempfile::TempDir::new().unwrap();
        let (env, user) =
            crate::test_support::bind_user_home("provenance-session-user", home.path());
        mark_agent_created(crate::env::require_session().expect("bound session").environment().as_ref(), "session-usage-skill", Some("zip"));
        let usage = home.path().join(".pointer/skills/user/.usage.json");
        assert!(usage.is_file(), "{}", usage.display());
        assert!(is_agent_created(crate::env::require_session().expect("bound session").environment().as_ref(), "session-usage-skill"));
        drop(env);
        drop(user);
    }
}
