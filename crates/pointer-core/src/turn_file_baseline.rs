//! Per-turn file content baselines for review (first read before edit/write).
//!
//! Storage follows the execution environment. Local writes
//! `{app_data}/turn-baselines/{conversation_id}/{turn_id}/{sha256(path)}.txt`.
//! A sandbox writes `{data_root}/turn-baselines/...` (guest `~/.pointer/turn-baselines`).
//! Each baseline has a sibling `.path` file recording `data:` or `home:` plus the
//! relative segment. A stored host absolute path is refused and not opened.
//! and `summary.json` for the page-footer file list (written once when the UI
//! freezes the turn — same rows the user already sees).
//!
//! On the first successful mutating file tool in a turn for a path, callers persist
//! the pre-write content. Review diffs that snapshot against the next later
//! baseline for the same path, or the on-disk file when none exists.

use crate::storage;
use crate::text_diff::compute_diff_lines;
use anyhow::{anyhow, bail, Context, Result};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

/// Skip baselines larger than this (bytes) to avoid blowing app-data disk.
pub const MAX_BASELINE_BYTES: usize = 5 * 1024 * 1024;

thread_local! {
    static TURN_BASELINE_CTX: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// Lead user message id for the active turn, keyed by conversation.
/// File tools reuse this for the whole turn. The next lead `run_chat` replaces it.
static ACTIVE_TURN_IDS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn turn_id_map() -> std::sync::MutexGuard<'static, HashMap<String, String>> {
    ACTIVE_TURN_IDS.lock().unwrap_or_else(|poisoned| {
        warn!("turn_file_baseline: turn-id map lock poisoned; continuing with inner data");
        poisoned.into_inner()
    })
}

/// Remember the lead user message id for this conversation's active turn.
pub fn remember_active_turn_id(conversation_id: &str, turn_id: &str) {
    let conversation_id = conversation_id.trim();
    let turn_id = turn_id.trim();
    if conversation_id.is_empty() || turn_id.is_empty() {
        warn!(
            "turn_file_baseline: skip pin empty id conversation_id={conversation_id} turn_id={turn_id}"
        );
        return;
    }
    let mut map = turn_id_map();
    if map.get(conversation_id).map(String::as_str) == Some(turn_id) {
        return;
    }
    info!("turn_file_baseline: pin turn conversation_id={conversation_id} turn_id={turn_id}");
    map.insert(conversation_id.to_string(), turn_id.to_string());
}

fn pinned_turn_id(conversation_id: &str) -> Option<String> {
    let conversation_id = conversation_id.trim();
    if conversation_id.is_empty() {
        return None;
    }
    turn_id_map().get(conversation_id).cloned()
}

/// Sets conversation + turn ids for baseline capture on the current worker thread.
pub struct TurnBaselineGuard {
    previous: Option<(String, String)>,
}

impl TurnBaselineGuard {
    pub fn enter(conversation_id: impl Into<String>, turn_id: impl Into<String>) -> Self {
        let conversation_id = conversation_id.into();
        let turn_id = turn_id.into();
        let next = if conversation_id.trim().is_empty() || turn_id.trim().is_empty() {
            None
        } else {
            Some((conversation_id, turn_id))
        };
        let previous =
            TURN_BASELINE_CTX.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), next));
        Self { previous }
    }
}

impl Drop for TurnBaselineGuard {
    fn drop(&mut self) {
        TURN_BASELINE_CTX.with(|cell| {
            *cell.borrow_mut() = self.previous.take();
        });
    }
}

fn current_ctx() -> Option<(String, String)> {
    TURN_BASELINE_CTX.with(|cell| cell.borrow().clone())
}

fn sandbox_baseline_env(env: &dyn crate::env::Environment) -> bool {
    !env.path_map().is_host_passthrough()
}

/// 基线目录跟着执行环境走。沙箱写在自己的 `~/.pointer/turn-baselines`，本地写应用数据目录。
fn baseline_root(
    env: &dyn crate::env::Environment,
    conversation_id: &str,
    turn_id: &str,
) -> Result<PathBuf> {
    let conv = sanitize_id(conversation_id);
    let turn = sanitize_id(turn_id);
    if conv.is_empty() || turn.is_empty() {
        return Err(anyhow!("conversation_id and turn_id are required"));
    }
    if sandbox_baseline_env(env) {
        let data = path_text(env.data_root());
        let data = data.trim_end_matches('/');
        if data.is_empty() {
            bail!("沙箱环境没有数据目录，无法读写回合基线");
        }
        return Ok(PathBuf::from(format!(
            "{data}/turn-baselines/{conv}/{turn}"
        )));
    }
    Ok(storage::app_data_dir()?
        .join("turn-baselines")
        .join(conv)
        .join(turn))
}

fn child_path(root: &Path, name: &str) -> PathBuf {
    let text = path_text(root);
    if crate::workspace_resolve::looks_like_sandbox_guest_path(&text) {
        let root = text.trim_end_matches('/');
        return PathBuf::from(format!("{root}/{name}"));
    }
    root.join(name)
}

/// 页脚和 diff 用的环境。沙箱没缓存到会话环境就报错，不读本机应用数据目录。
fn env_for_baseline_store(conversation_id: &str) -> Result<Arc<dyn crate::env::Environment>> {
    if let Some(env) = crate::env::session_env::env_for_conversation(conversation_id) {
        if sandbox_baseline_env(&*env) {
            info!("turn_file_baseline: session environment conversation_id={conversation_id}");
        }
        return Ok(env);
    }
    match conversation_workspace_is_guest(conversation_id) {
        Ok(true) => {
            warn!(
                "turn_file_baseline: sandbox workspace has no session environment conversation_id={conversation_id}"
            );
            bail!(
                "工作区在沙箱内，但当前没有会话环境，无法读写回合基线（conversation={conversation_id}）"
            );
        }
        Ok(false) => {
            bail!("回合基线缺少当前用户的执行环境（conversation={conversation_id}）")
        }
        Err(error) => {
            warn!(
                "turn_file_baseline: workspace lookup failed conversation_id={conversation_id}: {error:#}"
            );
            bail!("无法确认会话工作区，已拒绝读写回合基线（conversation={conversation_id}）");
        }
    }
}

fn conversation_workspace_is_guest(conversation_id: &str) -> Result<bool> {
    let store = crate::conversation_store::global_store().context("读取会话工作区失败")?;
    let workspace = store
        .workspace_root(conversation_id)
        .with_context(|| format!("读取会话工作区失败（conversation={conversation_id}）"))?;
    Ok(crate::workspace_resolve::looks_like_sandbox_guest_path(
        workspace.trim(),
    ))
}

fn sanitize_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn path_key(abs_path: &Path) -> String {
    let normalized = abs_path.to_string_lossy().replace('\\', "/").to_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn content_path(root: &Path, abs_path: &Path) -> PathBuf {
    child_path(root, &format!("{}.txt", path_key(abs_path)))
}

fn meta_path(root: &Path, abs_path: &Path) -> PathBuf {
    child_path(root, &format!("{}.path", path_key(abs_path)))
}

fn summary_json_path(root: &Path) -> PathBuf {
    child_path(root, "summary.json")
}

/// One path changed in a lead turn (page-footer summary / reload hydrate).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TurnFileChangeEntry {
    pub path: String,
    /// 工作区相对路径（UI 展示用）。旧行没有这个字段，前端回退到字符串剥离。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "relPath"
    )]
    pub rel_path: Option<String>,
    /// `edit` or `write`.
    pub kind: String,
    pub adds: u64,
    pub dels: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct TurnFileChangeSummaryFile {
    files: Vec<TurnFileChangeEntry>,
}

/// Batch list result: one row per requested turn id (missing turns → empty files).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TurnFileChangesForTurn {
    pub turn_id: String,
    pub files: Vec<TurnFileChangeEntry>,
}

fn normalize_kind(kind: &str) -> String {
    if kind.trim().eq_ignore_ascii_case("write") {
        "write".into()
    } else {
        "edit".into()
    }
}

fn normalize_entries(files: &[TurnFileChangeEntry]) -> Vec<TurnFileChangeEntry> {
    let mut by_path: BTreeMap<String, TurnFileChangeEntry> = BTreeMap::new();
    for file in files {
        let path = file.path.trim().replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        let key = path.to_lowercase();
        let incoming = TurnFileChangeEntry {
            path,
            rel_path: file.rel_path.clone(),
            kind: normalize_kind(&file.kind),
            adds: file.adds,
            dels: file.dels,
        };
        if let Some(prev) = by_path.remove(&key) {
            let kind = if prev.kind == "write" || incoming.kind == "write" {
                "write".into()
            } else {
                "edit".into()
            };
            by_path.insert(
                key,
                TurnFileChangeEntry {
                    path: incoming.path,
                    rel_path: incoming.rel_path.clone().or_else(|| prev.rel_path.clone()),
                    kind,
                    adds: prev.adds.saturating_add(incoming.adds),
                    dels: prev.dels.saturating_add(incoming.dels),
                },
            );
        } else {
            by_path.insert(key, incoming);
        }
    }
    let mut out: Vec<_> = by_path.into_values().collect();
    out.sort_by(|a, b| {
        a.path
            .to_lowercase()
            .cmp(&b.path.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

/// Persist the UI-frozen footer list for one lead turn (one `summary.json`).
/// Call when the turn freezes — same rows already shown in the page footer.
pub fn save_turn_file_changes(
    conversation_id: &str,
    turn_id: &str,
    files: &[TurnFileChangeEntry],
) -> Result<()> {
    let conv = conversation_id.trim();
    let turn = turn_id.trim();
    if conv.is_empty() || turn.is_empty() {
        return Err(anyhow!("conversation_id and turn_id are required"));
    }
    let normalized = normalize_entries(files);
    if normalized.is_empty() {
        info!("turn_file_baseline: skip empty summary conversation_id={conv} turn_id={turn}");
        return Ok(());
    }
    let env = env_for_baseline_store(conv)?;
    let mut stored_files = Vec::with_capacity(normalized.len());
    for file in &normalized {
        let path = encode_changed_path(env.as_ref(), Path::new(&file.path))?;
        // 客户端可能没带 relPath（旧版本 / 桌面端）：按环境工作区补算。
        let rel_path = file.rel_path.clone().or_else(|| {
            Path::new(&file.path)
                .strip_prefix(env.workspace_root())
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .filter(|p| !p.trim().is_empty())
        });
        stored_files.push(TurnFileChangeEntry {
            path,
            rel_path,
            kind: file.kind.clone(),
            adds: file.adds,
            dels: file.dels,
        });
    }
    let root = baseline_root(env.as_ref(), conv, turn)?;
    env.create_dir_all(&root)
        .with_context(|| format!("create turn baseline dir {}", root.display()))?;
    let file = summary_json_path(&root);
    let payload = TurnFileChangeSummaryFile {
        files: stored_files.clone(),
    };
    let json = serde_json::to_string_pretty(&payload)
        .with_context(|| format!("serialize turn summary {}", file.display()))?;
    env.write_file(&file, json.as_bytes())
        .with_context(|| format!("write turn summary {}", file.display()))?;
    info!(
        "turn_file_baseline: saved summary conversation_id={conv} turn_id={turn} files={}",
        stored_files.len()
    );
    Ok(())
}

fn list_one_turn_file_changes(
    env: &dyn crate::env::Environment,
    conversation_id: &str,
    turn_id: &str,
) -> Result<Vec<TurnFileChangeEntry>> {
    let root = baseline_root(env, conversation_id, turn_id)?;
    if !env.exists(&root) {
        return Ok(Vec::new());
    }
    let summary = summary_json_path(&root);
    if env.exists(&summary) {
        let text = env
            .read_to_string(&summary)
            .with_context(|| format!("read turn summary {}", summary.display()))?;
        match serde_json::from_str::<TurnFileChangeSummaryFile>(&text) {
            Ok(parsed) => return Ok(display_changed_entries(env, &parsed.files)),
            Err(error) => {
                warn!(
                    "turn_file_baseline: invalid summary conversation_id={conversation_id} turn_id={turn_id}: {error}"
                );
            }
        }
    }
    // Legacy / no UI freeze yet: paths from baseline sidecars (no +/-).
    let mut by_key: BTreeMap<String, TurnFileChangeEntry> = BTreeMap::new();
    let entries = env
        .list_dir(&root)
        .with_context(|| format!("read turn baseline dir {}", root.display()))?;
    for entry in entries {
        let Some(key) = entry.name.strip_suffix(".path") else {
            continue;
        };
        let path_text = match env.read_to_string(&entry.path) {
            Ok(text) => text,
            Err(error) => {
                warn!(
                    "turn_file_baseline: read path sidecar failed conversation_id={conversation_id} turn_id={turn_id} path={}: {error:#}",
                    entry.path.display()
                );
                continue;
            }
        };
        let path = match display_changed_path(env, path_text.trim()) {
            Ok(path) => path,
            Err(error) => {
                warn!(
                    "turn_file_baseline: skip path sidecar conversation_id={conversation_id} turn_id={turn_id} path={}: {error:#}",
                    entry.path.display()
                );
                continue;
            }
        };
        by_key.insert(
            key.to_string(),
            TurnFileChangeEntry {
                rel_path: Path::new(&path)
                    .strip_prefix(env.workspace_root())
                    .ok()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .filter(|p| !p.trim().is_empty()),
                path,
                kind: "edit".into(),
                adds: 0,
                dels: 0,
            },
        );
    }
    let mut files: Vec<_> = by_key.into_values().collect();
    files.sort_by(|a, b| {
        a.path
            .to_lowercase()
            .cmp(&b.path.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(files)
}

/// List changed files for one or more lead turns (reload hydrate / empty message scan).
/// Prefers UI-frozen `summary.json`; otherwise falls back to `.path` sidecars.
/// Does not load conversation messages.
pub fn list_turn_file_changes(
    conversation_id: &str,
    turn_ids: &[String],
) -> Result<Vec<TurnFileChangesForTurn>> {
    let conv = conversation_id.trim();
    if conv.is_empty() {
        return Err(anyhow!("conversation_id is required"));
    }
    let env = env_for_baseline_store(conv)?;
    let mut out = Vec::with_capacity(turn_ids.len());
    for turn_id in turn_ids {
        let turn = turn_id.trim();
        if turn.is_empty() {
            warn!("turn_file_baseline: skip empty turn_id in list_turn_file_changes");
            continue;
        }
        let files = list_one_turn_file_changes(env.as_ref(), conv, turn)?;
        info!(
            "turn_file_baseline: list changes conversation_id={conv} turn_id={turn} files={}",
            files.len()
        );
        out.push(TurnFileChangesForTurn {
            turn_id: turn.to_string(),
            files,
        });
    }
    Ok(out)
}

/// Persist pre-write content once per (conversation, turn, path). No-op if ctx unset or already stored.
///
/// `env` is the environment that just read the file. Sandbox baselines stay in that
/// environment's data root; local baselines stay in app data.
pub fn ensure_baseline(
    env: &dyn crate::env::Environment,
    abs_path: &Path,
    content_before: &str,
) -> Result<()> {
    let Some((conversation_id, turn_id)) = current_ctx() else {
        warn!(
            "turn_file_baseline: skip ensure (no turn context) path={}",
            abs_path.display()
        );
        return Ok(());
    };
    if content_before.len() > MAX_BASELINE_BYTES {
        warn!(
            "turn_file_baseline: skip oversized baseline conversation_id={conversation_id} turn_id={turn_id} path={} bytes={}",
            abs_path.display(),
            content_before.len()
        );
        return Ok(());
    }
    let stored_path = encode_changed_path(env, abs_path)?;
    let root = baseline_root(env, &conversation_id, &turn_id)?;
    env.create_dir_all(&root)
        .with_context(|| format!("create turn baseline dir {}", root.display()))?;
    let file = content_path(&root, abs_path);
    if env.exists(&file) {
        return Ok(());
    }
    env.write_file(&file, content_before.as_bytes())
        .with_context(|| format!("write turn baseline {}", file.display()))?;
    if let Err(error) = env.write_file(meta_path(&root, abs_path).as_path(), stored_path.as_bytes())
    {
        warn!(
            "turn_file_baseline: path sidecar write failed conversation_id={conversation_id} turn_id={turn_id} path={}: {error:#}",
            abs_path.display()
        );
    }
    info!(
        "turn_file_baseline: saved conversation_id={conversation_id} turn_id={turn_id} path={} bytes={}",
        abs_path.display(),
        content_before.len()
    );
    Ok(())
}

fn read_baseline_content(
    env: &dyn crate::env::Environment,
    conversation_id: &str,
    turn_id: &str,
    abs_path: &Path,
) -> Result<Option<String>> {
    let root = baseline_root(env, conversation_id, turn_id)?;
    let file = content_path(&root, abs_path);
    if !env.exists(&file) {
        return Ok(None);
    }
    let text = env
        .read_to_string(&file)
        .with_context(|| format!("read turn baseline {}", file.display()))?;
    Ok(Some(text))
}

fn read_baseline_either(
    env: &dyn crate::env::Environment,
    conversation_id: &str,
    turn_id: &str,
    abs: &Path,
    raw_abs: &Path,
) -> Result<Option<String>> {
    match read_baseline_content(env, conversation_id, turn_id, abs)? {
        Some(text) => Ok(Some(text)),
        None if raw_abs.as_os_str() != abs.as_os_str() => {
            read_baseline_content(env, conversation_id, turn_id, raw_abs)
        }
        None => Ok(None),
    }
}

fn load_subsequent_lead_turn_ids(conversation_id: &str, turn_id: &str) -> Vec<String> {
    match crate::conversation_store::global_store() {
        Ok(store) => match store.load_subsequent_lead_turn_ids(conversation_id, turn_id) {
            Ok(ids) => ids,
            Err(error) => {
                warn!(
                    "turn_file_baseline: load_subsequent_lead_turn_ids failed conversation_id={conversation_id} turn_id={turn_id}: {error:#}"
                );
                Vec::new()
            }
        },
        Err(error) => {
            warn!(
                "turn_file_baseline: global_store unavailable for next baseline conversation_id={conversation_id}: {error:#}"
            );
            Vec::new()
        }
    }
}

fn read_next_path_baseline(
    env: &dyn crate::env::Environment,
    conversation_id: &str,
    subsequent_turn_ids: &[String],
    abs: &Path,
    raw_abs: &Path,
) -> Result<Option<(String, String)>> {
    for next_turn in subsequent_turn_ids {
        if let Some(text) = read_baseline_either(env, conversation_id, next_turn, abs, raw_abs)? {
            return Ok(Some((next_turn.clone(), text)));
        }
    }
    Ok(None)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn normalized_root(env: &dyn crate::env::Environment, path: &Path) -> String {
    let canon = env
        .canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf());
    path_text(&canon).trim_end_matches('/').to_string()
}

fn strip_text(root: &str, path: &str) -> Option<String> {
    let rest = path.strip_prefix(root)?.trim_start_matches('/');
    if rest.is_empty()
        || rest
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    Some(rest.to_string())
}

fn strip_root(env: &dyn crate::env::Environment, root: &Path, path: &Path) -> Option<String> {
    let root_raw = path_text(root).trim_end_matches('/').to_string();
    let path_raw = path_text(path).trim_end_matches('/').to_string();
    if let Some(rest) = strip_text(&root_raw, &path_raw) {
        return Some(rest);
    }
    strip_text(&normalized_root(env, root), &normalized_root(env, path))
}

fn encode_changed_path(env: &dyn crate::env::Environment, path: &Path) -> Result<String> {
    if env.path_map().is_host_passthrough() {
        log::warn!(
            "turn_file_baseline: refuse passthrough environment for {}",
            path.display()
        );
        bail!("回合基线缺少当前用户的执行环境");
    }
    let text = path_text(path);
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(&text) {
        return Ok(stored.encode());
    }
    if let Some(rel) = strip_root(env, env.data_root(), path) {
        return Ok(crate::user_data_paths::UserRelPath::new(
            crate::user_data_paths::UserRootKind::Data,
            rel,
        )?
        .encode());
    }
    if let Some(rel) = strip_root(env, env.home_root(), path) {
        return Ok(crate::user_data_paths::UserRelPath::new(
            crate::user_data_paths::UserRootKind::Home,
            rel,
        )?
        .encode());
    }
    log::warn!(
        "turn_file_baseline: path is outside the session: {}",
        path.display()
    );
    bail!("回合文件不在当前会话环境里")
}

fn display_changed_path(env: &dyn crate::env::Environment, stored: &str) -> Result<String> {
    let stored = stored.trim().replace('\\', "/");
    if stored.is_empty() {
        bail!("回合基线路径为空");
    }
    if crate::user_data_paths::is_host_absolute(&stored) {
        log::warn!("turn_file_baseline: refuse host absolute path");
        bail!("宿主绝对路径不能打开");
    }
    if let Ok(rel) = crate::user_data_paths::UserRelPath::decode(&stored) {
        let root = match rel.root {
            crate::user_data_paths::UserRootKind::Home => env.home_root(),
            crate::user_data_paths::UserRootKind::Data => env.data_root(),
        };
        return Ok(path_text(&root.join(&rel.rel)));
    }
    Ok(stored)
}

fn display_changed_entries(
    env: &dyn crate::env::Environment,
    files: &[TurnFileChangeEntry],
) -> Vec<TurnFileChangeEntry> {
    let mut shown = Vec::new();
    for file in files {
        match display_changed_path(env, &file.path) {
            Ok(path) => shown.push(TurnFileChangeEntry {
                rel_path: file.rel_path.clone().or_else(|| {
                    Path::new(&path)
                        .strip_prefix(env.workspace_root())
                        .ok()
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .filter(|p| !p.trim().is_empty())
                }),
                path,
                kind: file.kind.clone(),
                adds: file.adds,
                dels: file.dels,
            }),
            Err(error) => warn!(
                "turn_file_baseline: skip stored path {}: {error:#}",
                file.path
            ),
        }
    }
    normalize_entries(&shown)
}

fn path_needs_session_env(workspace_root: &Path, path: &str) -> bool {
    crate::workspace_resolve::looks_like_sandbox_guest_path(&path_text(workspace_root))
        || crate::workspace_resolve::looks_like_sandbox_guest_path(path)
}

/// 存储契约（`~/...`）展开：优先按会话环境的家目录，其次宿主家目录。
///
/// 前端只传契约形态，真实路径只有后端知道（容器里 `~` 是 `/home/pointer`）。
fn expand_contract_root(conversation_id: &str, workspace_root: &Path) -> PathBuf {
    let text = workspace_root.to_string_lossy();
    let trimmed = text.trim();
    if !trimmed.starts_with('~') {
        return workspace_root.to_path_buf();
    }
    let home = crate::env::session_env::env_for_conversation(conversation_id)
        .map(|env| env.home_root().to_path_buf())
        .or_else(|| crate::storage::host_home_dir().ok());
    match home {
        Some(home) => crate::user_data_paths::expand_home(trimmed, &home),
        None => workspace_root.to_path_buf(),
    }
}

/// 沙箱路径走已缓存的会话环境。本机路径走宿主。
///
/// 不调用 `effective_env()`：沙箱部署下未绑定会得到 `DeniedEnv`。
/// 也不在会话环境缺失时改读宿主上的 data 卷。
fn env_for_turn_file_diff(
    conversation_id: &str,
    workspace_root: &Path,
    path: &str,
) -> Result<Arc<dyn crate::env::Environment>> {
    let guest = path_needs_session_env(workspace_root, path);
    if let Some(env) = crate::env::session_env::env_for_conversation(conversation_id) {
        let sandbox = !env.path_map().is_host_passthrough();
        if guest {
            if !sandbox {
                warn!(
                    "turn_file_diff: session environment unusable conversation_id={conversation_id} workspace={} path={path}",
                    workspace_root.display()
                );
                bail!(
                    "沙箱会话的执行环境不可用，无法读取回合文件（conversation={conversation_id}）"
                );
            }
            info!(
                "turn_file_diff: session environment conversation_id={conversation_id} workspace={} path={path}",
                workspace_root.display()
            );
            return Ok(env);
        }
        if env.kind() == crate::env::EnvKind::Local || env.path_map().is_host_passthrough() {
            info!(
                "turn_file_diff: session environment conversation_id={conversation_id} workspace={} path={path}",
                workspace_root.display()
            );
            return Ok(env);
        }
        warn!(
            "turn_file_diff: path is outside the session environment conversation_id={conversation_id} workspace={} path={path}",
            workspace_root.display()
        );
        bail!("回合文件不在当前会话环境里（conversation={conversation_id}）");
    }
    if guest {
        warn!(
            "turn_file_diff: sandbox path has no session environment conversation_id={conversation_id} workspace={} path={path}",
            workspace_root.display()
        );
        bail!(
            "工作区在沙箱内（{}），但当前没有会话环境",
            workspace_root.display()
        );
    }
    warn!(
        "turn_file_diff: missing session environment conversation_id={conversation_id} workspace={} path={path}",
        workspace_root.display()
    );
    bail!("回合文件缺少当前用户的执行环境（conversation={conversation_id}）")
}

fn join_guest(root: &Path, relative: &str) -> PathBuf {
    let root = path_text(root);
    let root = root.trim_end_matches('/');
    let relative = relative.trim().replace('\\', "/");
    let relative = relative.trim_start_matches('/');
    PathBuf::from(format!("{root}/{relative}"))
}

fn resolve_diff_path(
    env: &dyn crate::env::Environment,
    workspace_root: &Path,
    path: &str,
) -> Result<PathBuf> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("path is required"));
    }
    let guest_file = crate::workspace_resolve::looks_like_sandbox_guest_path(trimmed);
    let absolute = guest_file || Path::new(trimmed).is_absolute();
    let joined = if !absolute {
        if crate::workspace_resolve::looks_like_sandbox_guest_path(&path_text(workspace_root)) {
            join_guest(workspace_root, trimmed)
        } else {
            workspace_root.join(trimmed)
        }
    } else if guest_file {
        PathBuf::from(trimmed.replace('\\', "/"))
    } else {
        PathBuf::from(trimmed)
    };
    // 规范化问环境：宿主路径在宿主上 realpath，guest 路径在容器里 realpath。
    // 目标可能还没创建（新建文件），解析失败就按原样用。
    Ok(env.canonicalize(&joined).unwrap_or(joined))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TurnFileDiff {
    pub path: String,
    /// 工作区相对路径（UI 展示用，例如预览标签标题）。
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "relPath"
    )]
    pub rel_path: Option<String>,
    pub baseline_missing: bool,
    pub created: bool,
    pub diff_lines: Vec<serde_json::Value>,
    pub diff_stats: serde_json::Value,
}

/// Diff this turn's baseline against the next later baseline for the same path,
/// or the current file when no later snapshot exists.
///
/// Web and the desktop client both call this. Guest `~/.pointer/...` paths are read
/// through the cached session environment. Host paths are read on the host.
/// Relative paths join `workspace_root` from the caller.
pub fn turn_file_diff(
    conversation_id: &str,
    turn_id: &str,
    workspace_root: &Path,
    path: &str,
) -> Result<TurnFileDiff> {
    // 调用方给的是存储契约形态（`~/...`）：判定宿主/沙箱与拼真实路径之前先展开。
    let expanded_root = expand_contract_root(conversation_id, workspace_root);
    let workspace_root = expanded_root.as_path();
    let env = env_for_turn_file_diff(conversation_id, workspace_root, path)?;
    // 工作区根也问环境：宿主档位就是宿主 realpath，沙箱档位在容器里 realpath。
    // 解析不出来（目录已被删）时按原样用，交给下面按基线判定。
    let root = env
        .canonicalize(workspace_root)
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let abs = resolve_diff_path(env.as_ref(), &root, path)?;
    let display_path = abs.to_string_lossy().replace('\\', "/");
    // Tool results often store a non-canonical absolute path; try both keys.
    let raw_abs = PathBuf::from(path.trim());
    let baseline = read_baseline_either(env.as_ref(), conversation_id, turn_id, &abs, &raw_abs)?;
    let baseline_missing = baseline.is_none();
    let before = baseline.unwrap_or_default();

    let subsequent = load_subsequent_lead_turn_ids(conversation_id, turn_id);
    let next_baseline =
        read_next_path_baseline(env.as_ref(), conversation_id, &subsequent, &abs, &raw_abs)?;
    let after = if let Some((next_turn_id, text)) = next_baseline {
        info!(
            "turn_file_baseline: after=next_baseline conversation_id={conversation_id} turn_id={turn_id} next_turn_id={next_turn_id} path={display_path}"
        );
        text
    } else if env.exists(&abs) {
        let meta = env
            .metadata(&abs)
            .with_context(|| format!("stat {}", abs.display()))?;
        if !meta.is_file {
            return Err(anyhow!("不是常规文件: {}", abs.display()));
        }
        env.read_to_string(&abs)
            .with_context(|| format!("read {}", abs.display()))?
    } else {
        String::new()
    };

    // File did not exist at baseline (empty snapshot) and has content after this turn.
    let created = before.is_empty() && !after.is_empty() && !baseline_missing;

    let (diff_lines, diff_stats) = compute_diff_lines(&before, &after);
    if baseline_missing {
        warn!(
            "turn_file_baseline: missing baseline conversation_id={conversation_id} turn_id={turn_id} path={display_path}"
        );
    } else {
        info!(
            "turn_file_baseline: diff conversation_id={conversation_id} turn_id={turn_id} path={display_path}"
        );
    }

    // 相对路径在服务端算：调用方给的工作区根可能是契约形态（`~/...`），
    // 浏览器做不了这个换算。落在工作区外时为 None，UI 回退到原路径。
    let rel_path = abs
        .strip_prefix(&root)
        .ok()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .filter(|p| !p.trim().is_empty());
    Ok(TurnFileDiff {
        path: display_path,
        rel_path,
        baseline_missing,
        created,
        diff_lines,
        diff_stats,
    })
}

/// Resolve the active user-turn id for baseline capture.
///
/// Reuses the id pinned at lead `run_chat` start. On a miss (process restart,
/// or a write before the pin), reads the latest real lead user id from the tail
/// and pins that. Does not load the full transcript.
pub fn resolve_active_turn_id(conversation_id: &str) -> String {
    if let Some(turn_id) = pinned_turn_id(conversation_id) {
        return turn_id;
    }
    match crate::conversation_store::global_store() {
        Ok(store) => match store.load_latest_real_lead_user_message_id(conversation_id) {
            Ok(Some(turn_id)) => {
                remember_active_turn_id(conversation_id, &turn_id);
                turn_id
            }
            Ok(None) => {
                warn!(
                    "turn_file_baseline: no user turn in history conversation_id={conversation_id}"
                );
                format!("orphan-{conversation_id}")
            }
            Err(error) => {
                warn!(
                    "turn_file_baseline: latest lead user lookup failed conversation_id={conversation_id}: {error:#}"
                );
                format!("orphan-{conversation_id}")
            }
        },
        Err(error) => {
            warn!(
                "turn_file_baseline: global_store unavailable conversation_id={conversation_id}: {error:#}"
            );
            format!("orphan-{conversation_id}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn compute_diff_detects_insert() {
        let (lines, stats) = compute_diff_lines("a\n", "a\nb\n");
        assert_eq!(stats["adds"].as_u64().unwrap(), 1);
        assert!(lines.iter().any(|line| line["type"] == "ins"));
    }

    #[test]
    fn path_key_stable_for_slash_variants() {
        let a = path_key(Path::new("/tmp/Foo/bar.ts"));
        let b = path_key(Path::new("/tmp/Foo\\bar.ts"));
        assert_eq!(a, b);
    }

    #[test]
    fn next_path_baseline_stops_at_first_existing() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(dir.path().to_path_buf());
        crate::env::session_env::remember_local_for_test("conv", dir.path());
        let env = crate::env::session_env::env_for_conversation("conv").expect("session");
        let path = env.data_root().join("file.ts");
        {
            let _guard = TurnBaselineGuard::enter("conv", "u2");
            ensure_baseline(env.as_ref(), &path, "after-u1").unwrap();
        }
        {
            let _guard = TurnBaselineGuard::enter("conv", "u3");
            ensure_baseline(env.as_ref(), &path, "after-u2").unwrap();
        }
        let found = read_next_path_baseline(
            env.as_ref(),
            "conv",
            &["u2".into(), "u3".into()],
            &path,
            &path,
        )
        .unwrap();
        crate::env::session_env::release("conv");
        assert_eq!(found, Some(("u2".into(), "after-u1".into())));
    }

    #[test]
    fn change_summary_save_and_list() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(dir.path().to_path_buf());
        crate::env::session_env::remember_local_for_test("conv", dir.path());
        let env = crate::env::session_env::env_for_conversation("conv").expect("session");
        let path_a = path_text(&env.data_root().join("a.ts"));
        let path_b = path_text(&env.data_root().join("b.ts"));
        save_turn_file_changes(
            "conv",
            "u1",
            &[
                TurnFileChangeEntry {
                    path: path_b.clone(),
                    rel_path: None,
                    kind: "edit".into(),
                    adds: 2,
                    dels: 1,
                },
                TurnFileChangeEntry {
                    path: path_a.clone(),
                    rel_path: None,
                    kind: "write".into(),
                    adds: 4,
                    dels: 0,
                },
            ],
        )
        .unwrap();
        let listed = list_turn_file_changes("conv", &["u1".into(), "missing".into()]).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].turn_id, "u1");
        assert_eq!(listed[0].files.len(), 2);
        assert_eq!(listed[0].files[0].path, path_a);
        assert_eq!(listed[0].files[0].kind, "write");
        assert_eq!(listed[0].files[0].adds, 4);
        assert_eq!(listed[0].files[1].path, path_b);
        assert_eq!(listed[0].files[1].adds, 2);
        assert!(listed[1].files.is_empty());
        crate::env::session_env::release("conv");
    }

    #[test]
    fn change_list_falls_back_to_path_sidecar() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(dir.path().to_path_buf());
        crate::env::session_env::remember_local_for_test("conv", dir.path());
        let env = crate::env::session_env::env_for_conversation("conv").expect("session");
        let path = env.data_root().join("legacy.ts");
        {
            let _guard = TurnBaselineGuard::enter("conv", "u1");
            ensure_baseline(env.as_ref(), &path, "x").unwrap();
            let outside = encode_changed_path(env.as_ref(), Path::new("/Users/someone/secret.pdf"));
            assert!(outside
                .unwrap_err()
                .to_string()
                .contains("不在当前会话环境里"));
        }
        let root = baseline_root(env.as_ref(), "conv", "u1").unwrap();
        env.write_file(
            root.join("absolute.path").as_path(),
            b"/Users/someone/secret.pdf",
        )
        .unwrap();
        let listed = list_turn_file_changes("conv", &["u1".into()]).unwrap();
        assert_eq!(listed[0].files.len(), 1);
        assert_eq!(listed[0].files[0].path, path_text(&path));
        assert!(!listed[0].files[0].path.contains("secret.pdf"));
        assert_eq!(listed[0].files[0].adds, 0);
        crate::env::session_env::release("conv");
    }

    #[test]
    fn resolve_reuses_pinned_turn_id() {
        let conv = format!("pin-{}", uuid::Uuid::new_v4());
        remember_active_turn_id(&conv, "user-1");
        assert_eq!(resolve_active_turn_id(&conv), "user-1");
        remember_active_turn_id(&conv, "user-2");
        assert_eq!(resolve_active_turn_id(&conv), "user-2");
        remember_active_turn_id("", "user-3");
        remember_active_turn_id(&conv, "  ");
        assert_eq!(resolve_active_turn_id(&conv), "user-2");
    }

    #[test]
    fn resolve_without_pin_does_not_cache_orphan() {
        let conv = format!("miss-{}", uuid::Uuid::new_v4());
        assert_eq!(resolve_active_turn_id(&conv), format!("orphan-{conv}"));
        assert!(!turn_id_map().contains_key(&conv));
    }

    #[test]
    fn host_diff_reads_the_caller_workspace() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(dir.path().join("app"));
        let workspace = dir.path().join("ws");
        std::fs::create_dir_all(workspace.join("src")).unwrap();
        let file = workspace.join("src/a.txt");
        std::fs::write(&file, "now\n").unwrap();
        let abs = file.canonicalize().unwrap();
        let conv = format!("host-diff-{}", uuid::Uuid::new_v4());
        crate::env::session_env::remember_local_for_test(&conv, &workspace);
        let env = crate::env::session_env::env_for_conversation(&conv).expect("session");
        {
            let _guard = TurnBaselineGuard::enter(&conv, "u1");
            ensure_baseline(env.as_ref(), &abs, "old\n").unwrap();
        }
        let diff = turn_file_diff(&conv, "u1", &workspace, "src/a.txt").unwrap();
        crate::env::session_env::release(&conv);
        assert!(!diff.baseline_missing);
        assert_eq!(diff.diff_stats["adds"].as_u64().unwrap(), 1);
    }

    #[test]
    fn guest_diff_without_session_env_errors() {
        let conv = format!("guest-miss-{}", uuid::Uuid::new_v4());
        let err = turn_file_diff(&conv, "u1", Path::new("/home/pointer/.pointer/workspaces/proj"), "src/a.txt")
            .unwrap_err();
        assert!(err.to_string().contains("没有会话环境"), "{err}");
    }

    #[test]
    fn session_env_rejects_a_host_passthrough() {
        let dir = tempfile::tempdir().unwrap();
        let result = crate::env::SessionEnv::try_new(
            std::sync::Arc::new(crate::env::LocalEnv::new(dir.path())),
            crate::env::SessionScope {
                id: "u:test".into(),
                home_host: dir.path().to_path_buf(),
                data_host: dir.path().to_path_buf(),
            },
        );
        let err = match result {
            Ok(_) => panic!("整机环境不能进入会话"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("整机"), "{err}");
    }

    #[test]
    fn guest_diff_reads_the_caller_project_not_the_env_workdir() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let dir = tempfile::tempdir().unwrap();
        crate::storage::set_test_app_data_dir(dir.path().join("app"));
        let conv = format!("guest-diff-{}", uuid::Uuid::new_v4());
        let project = "/home/pointer/.pointer/workspaces/proj/src/a.rs";
        let env = std::sync::Arc::new(GuestDiffEnv::new("/home/pointer/.pointer/workspaces"));
        env.put(project, b"now\n");
        {
            let _guard = TurnBaselineGuard::enter(&conv, "u1");
            ensure_baseline(env.as_ref(), Path::new(project), "old\n").unwrap();
        }
        assert!(
            env.has_under("/home/pointer/.pointer/turn-baselines/"),
            "sandbox baseline must stay in the session environment"
        );
        assert!(
            !dir.path().join("app").join("turn-baselines").exists(),
            "sandbox baseline must not be copied into host app data"
        );
        crate::env::session_env::remember_env_for_test(&conv, env.clone());
        let diff =
            turn_file_diff(&conv, "u1", Path::new("/home/pointer/.pointer/workspaces/proj"), "src/a.rs").unwrap();
        assert_eq!(diff.path, project);
        assert!(!diff.baseline_missing);
        assert_eq!(diff.diff_stats["adds"].as_u64().unwrap(), 1);
    }

    struct GuestDiffEnv {
        workspace: PathBuf,
        data: PathBuf,
        map: crate::env::PathMap,
        files: std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
    }

    impl GuestDiffEnv {
        fn new(workspace: &str) -> Self {
            Self {
                workspace: PathBuf::from(workspace),
                data: PathBuf::from("/home/pointer/.pointer"),
                map: crate::env::PathMap::new(vec![crate::env::Mount::new(
                    "/tmp/pointer-data",
                    "/home/pointer/.pointer",
                    false,
                )]),
                files: std::sync::Mutex::new(std::collections::HashMap::new()),
            }
        }

        fn put(&self, path: &str, bytes: &[u8]) {
            self.files
                .lock()
                .expect("files")
                .insert(path.replace('\\', "/"), bytes.to_vec());
        }

        fn has_under(&self, prefix: &str) -> bool {
            self.files
                .lock()
                .expect("files")
                .keys()
                .any(|key| key.starts_with(prefix))
        }

        fn lookup(&self, path: &Path) -> Option<Vec<u8>> {
            let key = path.to_string_lossy().replace('\\', "/");
            self.files.lock().expect("files").get(&key).cloned()
        }
    }

    impl crate::env::Environment for GuestDiffEnv {
        fn kind(&self) -> crate::env::EnvKind {
            crate::env::EnvKind::Headless
        }
        fn workspace_root(&self) -> &Path {
            &self.workspace
        }
        fn skills_root(&self) -> &Path {
            Path::new("/skills")
        }
        fn home_root(&self) -> &Path {
            Path::new("/home/pointer")
        }
        fn data_root(&self) -> &Path {
            &self.data
        }
        fn capabilities(&self) -> crate::env::Capabilities {
            crate::env::Capabilities::headless()
        }
        fn path_map(&self) -> &crate::env::PathMap {
            &self.map
        }
        fn exec(
            &self,
            _argv: &[String],
            _opts: crate::env::ExecOptions,
        ) -> Result<crate::env::ExecOutput> {
            Err(anyhow::anyhow!("guest diff env: exec"))
        }
        fn spawn(
            &self,
            _argv: &[String],
            _opts: crate::env::SpawnOptions,
        ) -> Result<Box<dyn crate::env::ChildHandle>> {
            Err(anyhow::anyhow!("guest diff env: spawn"))
        }
        fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
            self.lookup(path)
                .ok_or_else(|| anyhow::anyhow!("guest diff env: missing {}", path.display()))
        }
        fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
            self.put(&path.to_string_lossy(), data);
            Ok(())
        }
        /// 夹具不承载「只允许一个写者」的落位：`create_new` 不该被调用。
        fn create_new(&self, path: &Path, _data: &[u8]) -> Result<()> {
            anyhow::bail!("guest diff env: create_new not supported: {}", path.display())
        }
        fn list_dir(&self, _path: &Path) -> Result<Vec<crate::env::DirEntry>> {
            Ok(Vec::new())
        }
        fn metadata(&self, path: &Path) -> Result<crate::env::FileMetadata> {
            let bytes = self
                .lookup(path)
                .ok_or_else(|| anyhow::anyhow!("guest diff env: missing {}", path.display()))?;
            Ok(crate::env::FileMetadata {
                is_file: true,
                is_dir: false,
                is_symlink: false,
                len: bytes.len() as u64,
                modified: None,
            })
        }
        fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
            Ok(path.to_path_buf())
        }
        fn create_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn read_to_string(&self, path: &Path) -> Result<String> {
            Ok(String::from_utf8(self.read_file(path)?)?)
        }
        fn open_reader(&self, path: &Path) -> Result<Box<dyn std::io::Read + Send>> {
            Ok(Box::new(std::io::Cursor::new(self.read_file(path)?)))
        }
        fn walk(
            &self,
            _root: &Path,
            _opts: crate::env::WalkOptions,
        ) -> Result<Vec<crate::env::WalkEntry>> {
            Ok(Vec::new())
        }
        fn remove_file(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn remove_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn set_executable(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
    }
}
