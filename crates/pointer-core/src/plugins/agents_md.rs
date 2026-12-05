//! `AGENTS.md` 工程指令（设计稿 §4.4 / §4.2）。
//!
//! 对齐 Codex 发现链 + Hermes 注入形态：全局一份 + 从 git 根沿工作区路径
//! 一路拼接，每轮写入 system **cacheable** 的 `# Project Context`
//! （不是 user 消息）。
//!
//! 规则：
//! - 全局：会话 home 下的 `.pointer/AGENTS.md`；没有会话时才用进程用户的 `~/.pointer`；
//! - 项目：会话工作区当作 cwd（不使用进程 cwd）。从该目录向上找 `.git`
//!   （目录或 worktree 文件），再从 git 根沿路径走到工作区，每层最多一份；
//!   有会话时这条链停在该用户的 data 或 home，不走到宿主的 git 根；
//! - 找不到 git 根时只读工作区根上的那一份；
//! - 合并顺序：全局 → git 根 → … → 工作区（近处在后）；同一路径只注入一次；
//! - 不扫描旁支子目录，也不按当前打开的文件动态附加；
//! - 不读文件系统根（`/` / `C:\`）上的同名文件；
//! - 发现 ≠ 执行：仅读取文本注入 Prompt，不改变任何运行时行为。

use anyhow::{anyhow, Result};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// AGENTS.md 文件名。
pub const AGENTS_MD: &str = "AGENTS.md";

const GLOBAL_LABEL: &str = "~/.pointer/AGENTS.md";
const WORKSPACE_LABEL: &str = "AGENTS.md";
/// Stop walking parents / git-root→cwd components (typical repos are far shallower).
const MAX_ANCESTORS: usize = 64;

fn is_filesystem_root(path: &Path) -> bool {
    let mut comps = path.components();
    match comps.next() {
        Some(std::path::Component::RootDir) => comps.next().is_none(),
        Some(std::path::Component::Prefix(_)) => {
            matches!(comps.next(), Some(std::path::Component::RootDir)) && comps.next().is_none()
        }
        _ => false,
    }
}

fn pointer_home_dir_no_create() -> Option<PathBuf> {
    crate::storage::pointer_home_dir_no_create()
}

fn same_dir(env: &dyn crate::env::Environment, a: &Path, b: &Path) -> bool {
    normalized_dir(env, a) == normalized_dir(env, b)
}

fn posix_rel(root: &Path, file: &Path) -> String {
    match file.strip_prefix(root) {
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => AGENTS_MD.to_string(),
    }
}

fn path_has_git_marker(env: &dyn crate::env::Environment, dir: &Path) -> bool {
    env.exists(&dir.join(".git"))
}

fn normalized_dir(env: &dyn crate::env::Environment, path: &Path) -> PathBuf {
    env.canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn within_root(env: &dyn crate::env::Environment, path: &Path, root: &Path) -> bool {
    let path = normalized_dir(env, path);
    let root = normalized_dir(env, root);
    path == root || path.starts_with(&root)
}

/// `None` keeps the old unbounded walk (tests). `Some` stops at those session roots.
fn parent_inside_bounds(
    env: &dyn crate::env::Environment,
    parent: &Path,
    bounds: Option<&[PathBuf]>,
) -> bool {
    match bounds {
        None => true,
        Some(roots) => roots.iter().any(|root| within_root(env, parent, root)),
    }
}

fn workspace_inside_bounds(
    env: &dyn crate::env::Environment,
    cwd: &Path,
    bounds: Option<&[PathBuf]>,
) -> bool {
    match bounds {
        None => true,
        Some(roots) if roots.is_empty() => false,
        Some(roots) => roots.iter().any(|root| within_root(env, cwd, root)),
    }
}

/// Walk up from `start` until `.git` exists. Filesystem root is never a git root.
/// Session bounds stop the walk at the user's data or home.
fn find_git_root(
    env: &dyn crate::env::Environment,
    start: &Path,
    bounds: Option<&[PathBuf]>,
) -> Option<PathBuf> {
    let mut cursor = start.to_path_buf();
    for depth in 0..=MAX_ANCESTORS {
        if is_filesystem_root(&cursor) {
            log::info!(
                "agents_md: stop at filesystem root, no git marker start={}",
                start.display()
            );
            return None;
        }
        if path_has_git_marker(env, &cursor) {
            log::info!(
                "agents_md: git root={} depth={} start={}",
                cursor.display(),
                depth,
                start.display()
            );
            return Some(cursor);
        }
        match cursor.parent() {
            Some(parent) if parent_inside_bounds(env, parent, bounds) => {
                cursor = parent.to_path_buf();
            }
            Some(_) => {
                log::info!(
                    "agents_md: stop at session root, no git marker start={}",
                    start.display()
                );
                return None;
            }
            None => return None,
        }
    }
    log::warn!(
        "agents_md: ancestor walk exceeded max={} start={}",
        MAX_ANCESTORS,
        start.display()
    );
    None
}

/// Directories from git root down to cwd (inclusive). No git → cwd only. Never walks siblings.
fn project_search_dirs(
    env: &dyn crate::env::Environment,
    cwd: &Path,
    bounds: Option<&[PathBuf]>,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    if is_filesystem_root(cwd) {
        log::warn!(
            "agents_md: skip filesystem root workspace={}",
            cwd.display()
        );
        return (None, Vec::new());
    }
    let cwd = match env.canonicalize(cwd) {
        Ok(p) => p,
        Err(e) => {
            log::warn!(
                "agents_md: canonicalize failed path={} err={e}",
                cwd.display()
            );
            cwd.to_path_buf()
        }
    };
    if is_filesystem_root(&cwd) {
        log::warn!(
            "agents_md: skip filesystem root workspace={}",
            cwd.display()
        );
        return (None, Vec::new());
    }
    if !workspace_inside_bounds(env, &cwd, bounds) {
        log::warn!(
            "agents_md: workspace is outside the session home and data path={}",
            cwd.display()
        );
        return (None, Vec::new());
    }
    let Some(git_root) = find_git_root(env, &cwd, bounds) else {
        log::info!("agents_md: no git root, cwd only cwd={}", cwd.display());
        return (None, vec![cwd]);
    };
    if !cwd.starts_with(&git_root) {
        log::warn!(
            "agents_md: cwd not under git root, cwd only cwd={} git_root={}",
            cwd.display(),
            git_root.display()
        );
        return (None, vec![cwd]);
    }
    let mut dirs = Vec::new();
    let mut cursor = git_root.clone();
    loop {
        dirs.push(cursor.clone());
        if cursor == cwd {
            break;
        }
        let Ok(rel) = cwd.strip_prefix(&cursor) else {
            log::warn!(
                "agents_md: strip_prefix failed cursor={} cwd={}",
                cursor.display(),
                cwd.display()
            );
            break;
        };
        let Some(next) = rel.components().next() else {
            break;
        };
        cursor = cursor.join(next);
        if dirs.len() > MAX_ANCESTORS {
            log::warn!(
                "agents_md: git-root-to-cwd walk exceeded max={} cwd={}",
                MAX_ANCESTORS,
                cwd.display()
            );
            break;
        }
    }
    (Some(git_root), dirs)
}

/// 目录下的 `AGENTS.md`（文件或指向文件的符号链接）。目录 / 非常规文件记 warn。
fn agents_md_in_dir(env: &dyn crate::env::Environment, dir: &Path) -> Option<PathBuf> {
    if is_filesystem_root(dir) {
        log::warn!("agents_md: skip filesystem root root={}", dir.display());
        return None;
    }
    let path = dir.join(AGENTS_MD);
    if env.metadata(&path).map(|m| m.is_file).unwrap_or(false) {
        return Some(path);
    }
    if env.metadata(&path).map(|m| m.is_dir).unwrap_or(false) {
        log::warn!(
            "agents_md: skip, path is a directory path={}",
            path.display()
        );
    }
    None
}

fn already_have(
    env: &dyn crate::env::Environment,
    out: &[(String, PathBuf)],
    path: &Path,
) -> bool {
    out.iter().any(|(_, p)| p == path || same_dir(env, p, path))
}

/// 全局 + git 根→工作区路径。`pointer_home` 为 `None` 时跳过全局层。
pub fn discover_agents_md_chain(
    env: &dyn crate::env::Environment,
    workspace_root: Option<&Path>,
    pointer_home: Option<&Path>,
) -> Vec<(String, PathBuf)> {
    discover_agents_md_chain_bounded(env, workspace_root, pointer_home, None)
}

fn discover_agents_md_chain_bounded(
    env: &dyn crate::env::Environment,
    workspace_root: Option<&Path>,
    pointer_home: Option<&Path>,
    bounds: Option<&[PathBuf]>,
) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if let Some(home) = pointer_home {
        if let Some(path) = agents_md_in_dir(env, home) {
            out.push((GLOBAL_LABEL.to_string(), path));
        }
    }
    let Some(cwd) = workspace_root else {
        return out;
    };
    let (git_root, dirs) = project_search_dirs(env, cwd, bounds);
    let label_root = git_root.as_deref().unwrap_or(cwd);
    for dir in dirs {
        let Some(path) = agents_md_in_dir(env, &dir) else {
            continue;
        };
        if already_have(env, &out, &path) {
            continue;
        }
        let label = if git_root.is_some() {
            posix_rel(label_root, &path)
        } else {
            WORKSPACE_LABEL.to_string()
        };
        out.push((label, path));
    }
    out
}

/// 工作区根 + 本机 `~/.pointer`（生产发现入口）。
pub fn discover_agents_md(
    env: &dyn crate::env::Environment,
    workspace_root: &Path,
) -> Vec<PathBuf> {
    discover_agents_md_chain(
        env,
        Some(workspace_root),
        pointer_home_dir_no_create().as_deref(),
    )
    .into_iter()
    .map(|(_, p)| p)
    .collect()
}

fn read_agents_md_file(env: &dyn crate::env::Environment, path: &Path) -> Result<String> {
    let content = env
        .read_to_string(path)
        .map_err(|e| anyhow!("读取 {path:?} 失败: {e}"))?;
    Ok(content.trim().to_string())
}

fn merge_labeled_files(
    env: &dyn crate::env::Environment,
    files: &[(String, PathBuf)],
) -> Result<String> {
    let mut parts = Vec::new();
    for (label, path) in files {
        let body = read_agents_md_file(env, path)?;
        if body.is_empty() {
            log::info!("agents_md: skip empty file path={}", path.display());
            continue;
        }
        parts.push(format!("## {label}\n\n{body}"));
    }
    Ok(parts.join("\n\n"))
}

/// 读取全局 + 工作区根并合并。任一层缺失则跳过该层。
pub fn read_merged_agents_md(
    env: &dyn crate::env::Environment,
    workspace_root: &Path,
) -> Result<String> {
    let files = discover_agents_md_chain(
        env,
        Some(workspace_root),
        pointer_home_dir_no_create().as_deref(),
    );
    merge_labeled_files(env, &files)
}

/// `~/.pointer` 的宿主兜底：只在没有会话环境（`conversation_id` 为空）时用，
/// 且 `~` 由调用方给的环境回答——不再读进程家目录。
fn resolved_pointer_home(
    env: &dyn crate::env::Environment,
    override_home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(home) = override_home {
        return Some(home.to_path_buf());
    }
    let home = env.home_root();
    if home.as_os_str().is_empty() {
        log::warn!("agents_md: 执行环境没有 home 根，跳过 ~/.pointer/AGENTS.md");
        return None;
    }
    Some(home.join(".pointer"))
}

const PROJECT_CONTEXT_PREAMBLE: &str = concat!(
    "# Project Context\n\n",
    "The following project context files have been loaded and should be followed:\n\n",
);

fn format_project_context_block(merged: &str) -> String {
    format!("{PROJECT_CONTEXT_PREAMBLE}{merged}")
}

/// 上溯边界：由**调用方给的环境**回答，不再回头查会话线程绑定。
///
/// - 宿主直通环境（`LocalEnv::new`）没有比整机更窄的边界，返回 `None`（不设边界）；
/// - 用户环境返回 `data` / `home` / `workspace` 三个根：上溯到这三个根就停，
///   宿主上同名 `AGENTS.md` / `.git` 不会被读到。
fn session_ancestor_bounds(env: &dyn crate::env::Environment) -> Option<Vec<PathBuf>> {
    if env.path_map().is_host_passthrough() {
        return None;
    }
    let mut bounds = Vec::new();
    for root in [env.data_root(), env.home_root(), env.workspace_root()] {
        if root.as_os_str().is_empty() {
            continue;
        }
        bounds.push(root.to_path_buf());
    }
    if bounds.is_empty() {
        log::warn!("agents_md: 执行环境没有 home / data / workspace 根，上溯不设边界");
    }
    Some(bounds)
}

fn session_pointer_home(conversation_id: &str) -> Option<PathBuf> {
    let env = crate::env::session_env::env_for_conversation(conversation_id)?;
    if env.path_map().is_host_passthrough() {
        log::warn!("agents_md: skip host home conversation_id={conversation_id}");
        return None;
    }
    let guest = env.home_root().join(".pointer");
    if guest.as_os_str().is_empty() {
        log::warn!("agents_md: session home is empty conversation_id={conversation_id}");
        return None;
    }
    log::info!("agents_md: session pointer home conversation_id={conversation_id}");
    Some(guest)
}

fn workspace_dir_for_agents(
    env: &dyn crate::env::Environment,
    conversation_id: &str,
    raw: &str,
) -> Option<PathBuf> {
    let root = PathBuf::from(raw);
    // 快路径：调用方给的环境里它就是个目录（宿主 / 会话两侧都对）。
    if env.metadata(&root).map(|m| m.is_dir).unwrap_or(false) {
        return Some(root);
    }
    let Some(env) = crate::env::session_env::env_for_conversation(conversation_id) else {
        log::warn!(
            "agents_md: workspace is not a directory conversation_id={conversation_id} root={raw}"
        );
        return None;
    };
    if env.path_map().is_host_passthrough() {
        log::warn!("agents_md: workspace refused conversation_id={conversation_id} root={raw}");
        return None;
    }
    if env.metadata(&root).map(|m| m.is_dir).unwrap_or(false) {
        log::info!(
            "agents_md: read session workspace conversation_id={conversation_id} session={raw}"
        );
        Some(root)
    } else {
        log::warn!(
            "agents_md: session workspace is not a directory conversation_id={conversation_id} session={raw}"
        );
        None
    }
}

/// Append Hermes-style `# Project Context` from the AGENTS.md chain
/// (system cacheable).
pub fn push_agents_md_to_cacheable(
    env: &dyn crate::env::Environment,
    cacheable: &mut Vec<String>,
    workspace_root: &str,
    conversation_id: &str,
) {
    push_agents_md_to_cacheable_with_home(env, cacheable, workspace_root, conversation_id, None);
}

// 宿主访问例外：`~/.pointer/AGENTS.md` 读取（`host::user_home`）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Same as [`push_agents_md_to_cacheable`] with a test `~/.pointer` directory.
pub fn push_agents_md_to_cacheable_with_home(
    env: &dyn crate::env::Environment,
    cacheable: &mut Vec<String>,
    workspace_root: &str,
    conversation_id: &str,
    pointer_home: Option<&Path>,
) {
    let started = Instant::now();
    let raw = workspace_root.trim();
    let ancestor_bounds = session_ancestor_bounds(env);
    let pointer_home = match pointer_home {
        Some(home) => Some(home.to_path_buf()),
        None => session_pointer_home(conversation_id).or_else(|| {
            if conversation_id.trim().is_empty() {
                resolved_pointer_home(env, None)
            } else {
                log::warn!("agents_md: skip process home conversation_id={conversation_id}");
                None
            }
        }),
    };

    let workspace_root = if raw.is_empty() {
        log::info!("agents_md: skip empty workspace conversation_id={conversation_id}");
        None
    } else {
        workspace_dir_for_agents(env, conversation_id, raw)
    };

    let files = discover_agents_md_chain_bounded(
        env,
        workspace_root.as_deref(),
        pointer_home.as_deref(),
        ancestor_bounds.as_deref(),
    );
    let mut injected = false;
    match merge_labeled_files(env, &files) {
        Ok(content) if content.is_empty() => {}
        Ok(content) => {
            cacheable.push(format_project_context_block(&content));
            injected = true;
        }
        Err(err) => {
            log::warn!(
                "agents_md: 读取失败 conversation_id={conversation_id} workspace={raw} elapsed_ms={} files={} err={err:#}",
                started.elapsed().as_millis(),
                files.len()
            );
            return;
        }
    }
    let translated = workspace_root
        .as_ref()
        .is_some_and(|path| path.display().to_string() != raw);
    let git_root = if translated {
        None
    } else {
        workspace_root
            .as_ref()
            .and_then(|p| env.canonicalize(p).ok())
            .and_then(|c| find_git_root(env, &c, ancestor_bounds.as_deref()))
    };
    let elapsed_ms = started.elapsed().as_millis();
    let labels: Vec<&str> = files.iter().map(|(l, _)| l.as_str()).collect();
    let msg = format!(
        "agents_md: load conversation_id={conversation_id} workspace={} git_root={} elapsed_ms={elapsed_ms} files={} labels={labels:?} injected={injected} partition=cacheable",
        raw,
        git_root
            .as_deref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        files.len(),
    );
    if elapsed_ms >= 1000 {
        log::warn!("{msg}");
    } else {
        log::info!("{msg}");
    }
}

/// Process-start log. Inject runs each LLM round via [`push_agents_md_to_cacheable`].
pub fn log_agents_md_startup() {
    log::info!(
        "agents_md: system cacheable inject enabled (global ~/.pointer/AGENTS.md + git-root-to-workspace chain)"
    );
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use std::fs;

    #[test]
    fn injects_global_and_workspace_into_cacheable() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        let root = tmp.path().join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(home.join("AGENTS.md"), "global rules\n").unwrap();
        fs::write(root.join("AGENTS.md"), "root rules\n").unwrap();
        fs::write(root.join("src/AGENTS.md"), "src rules\n").unwrap();

        let root_s = root.to_str().expect("utf-8 temp path");
        let mut cacheable = Vec::new();
        push_agents_md_to_cacheable_with_home(crate::env::process_io().as_ref(), &mut cacheable, root_s, "test", Some(&home));
        assert_eq!(cacheable.len(), 1);
        assert!(cacheable[0].starts_with("# Project Context\n"));
        assert!(cacheable[0].contains("have been loaded and should be followed"));
        assert!(cacheable[0].contains("## ~/.pointer/AGENTS.md"));
        assert!(cacheable[0].contains("## AGENTS.md"));
        assert!(cacheable[0].contains("global rules"));
        assert!(cacheable[0].contains("root rules"));
        assert!(!cacheable[0].contains("src rules"));
        assert!(!cacheable[0].contains("工程指令"));
        assert!(!cacheable[0].contains("[PROJECT RULES]"));
    }

    #[test]
    fn injects_global_when_workspace_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("AGENTS.md"), "global only\n").unwrap();
        let mut cacheable = Vec::new();
        push_agents_md_to_cacheable_with_home(crate::env::process_io().as_ref(), &mut cacheable, "", "test", Some(&home));
        assert_eq!(cacheable.len(), 1);
        assert!(cacheable[0].starts_with("# Project Context\n"));
        assert!(cacheable[0].contains("global only"));
    }

    #[test]
    fn noop_without_agents_md() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        fs::create_dir_all(&home).unwrap();
        let root_s = tmp.path().to_str().expect("utf-8 temp path");
        let mut cacheable = Vec::new();
        push_agents_md_to_cacheable_with_home(crate::env::process_io().as_ref(), &mut cacheable, root_s, "test", Some(&home));
        assert!(cacheable.is_empty());
    }

    #[test]
    fn noop_empty_files() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        let root = tmp.path().join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(home.join("AGENTS.md"), "  \n").unwrap();
        fs::write(root.join("AGENTS.md"), "  \n").unwrap();
        let root_s = root.to_str().expect("utf-8 temp path");
        let mut cacheable = Vec::new();
        push_agents_md_to_cacheable_with_home(crate::env::process_io().as_ref(), &mut cacheable, root_s, "test", Some(&home));
        assert!(cacheable.is_empty());
    }

    fn init_git(dir: &Path) {
        fs::create_dir_all(dir.join(".git")).unwrap();
    }

    #[test]
    fn discovers_global_then_workspace_root_only() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        let root = tmp.path().join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(root.join("src/nested")).unwrap();
        fs::write(home.join("AGENTS.md"), "global rules\n").unwrap();
        fs::write(root.join("AGENTS.md"), "root rules\n").unwrap();
        fs::write(root.join("src/AGENTS.md"), "src rules\n").unwrap();

        let files = discover_agents_md_chain(crate::env::process_io().as_ref(), Some(&root), Some(&home));
        let labels: Vec<&str> = files.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, vec![GLOBAL_LABEL, WORKSPACE_LABEL]);
        let merged = merge_labeled_files(crate::env::process_io().as_ref(), &files).unwrap();
        let g = merged.find("global rules").expect("global");
        let r = merged.find("root rules").expect("root");
        assert!(g < r);
        assert!(!merged.contains("src rules"));
    }

    #[test]
    fn workspace_only_when_global_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        let root = tmp.path().join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("AGENTS.md"), "root rules\n").unwrap();
        let files = discover_agents_md_chain(crate::env::process_io().as_ref(), Some(&root), Some(&home));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, WORKSPACE_LABEL);
    }

    #[test]
    fn skips_duplicate_when_workspace_is_pointer_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("AGENTS.md"), "once\n").unwrap();
        let files = discover_agents_md_chain(crate::env::process_io().as_ref(), Some(&home), Some(&home));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, GLOBAL_LABEL);
    }

    #[test]
    fn concatenates_git_root_to_workspace_not_siblings() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        let repo = tmp.path().join("repo");
        let web = repo.join("packages/web");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&web).unwrap();
        fs::create_dir_all(repo.join("packages/api")).unwrap();
        init_git(&repo);
        fs::write(home.join("AGENTS.md"), "global rules\n").unwrap();
        fs::write(repo.join("AGENTS.md"), "repo rules\n").unwrap();
        fs::write(repo.join("packages/AGENTS.md"), "packages rules\n").unwrap();
        fs::write(web.join("AGENTS.md"), "web rules\n").unwrap();
        fs::write(repo.join("packages/api/AGENTS.md"), "api rules\n").unwrap();

        let files = discover_agents_md_chain(crate::env::process_io().as_ref(), Some(&web), Some(&home));
        let labels: Vec<&str> = files.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                GLOBAL_LABEL,
                "AGENTS.md",
                "packages/AGENTS.md",
                "packages/web/AGENTS.md",
            ]
        );
        let merged = merge_labeled_files(crate::env::process_io().as_ref(), &files).unwrap();
        assert!(merged.find("global rules").unwrap() < merged.find("repo rules").unwrap());
        assert!(merged.find("repo rules").unwrap() < merged.find("packages rules").unwrap());
        assert!(merged.find("packages rules").unwrap() < merged.find("web rules").unwrap());
        assert!(!merged.contains("api rules"));
    }

    #[test]
    fn git_worktree_file_counts_as_root() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let nested = repo.join("pkg");
        fs::create_dir_all(&nested).unwrap();
        fs::write(repo.join(".git"), "gitdir: /tmp/fake.git\n").unwrap();
        fs::write(repo.join("AGENTS.md"), "repo\n").unwrap();
        fs::write(nested.join("AGENTS.md"), "pkg\n").unwrap();
        let labels: Vec<String> = discover_agents_md_chain(crate::env::process_io().as_ref(), Some(&nested), None)
            .into_iter()
            .map(|(l, _)| l)
            .collect();
        assert_eq!(
            labels,
            vec!["AGENTS.md".to_string(), "pkg/AGENTS.md".to_string()]
        );
    }

    #[test]
    fn discover_empty_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("pointer-home");
        fs::create_dir_all(&home).unwrap();
        assert!(discover_agents_md_chain(crate::env::process_io().as_ref(), Some(tmp.path()), Some(&home)).is_empty());
    }

    #[test]
    fn skips_directory_named_agents_md() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("AGENTS.md")).unwrap();
        assert!(discover_agents_md_chain(crate::env::process_io().as_ref(), Some(root), None).is_empty());
    }

    #[test]
    fn ancestor_walk_stops_at_session_data_root() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside-repo");
        let data = outside.join("user/data");
        let workspace = data.join("workspaces/proj");
        fs::create_dir_all(&workspace).unwrap();
        init_git(&outside);
        fs::write(outside.join("AGENTS.md"), "HOST-LEAK\n").unwrap();
        fs::write(workspace.join("AGENTS.md"), "inside\n").unwrap();

        let stopped = discover_agents_md_chain_bounded(
        crate::env::process_io().as_ref(),
            Some(&workspace),
            None,
            Some(std::slice::from_ref(&data)),
        );
        let stopped_text = merge_labeled_files(crate::env::process_io().as_ref(), &stopped).unwrap();
        assert!(stopped_text.contains("inside"));
        assert!(!stopped_text.contains("HOST-LEAK"));

        init_git(&data);
        fs::write(data.join("AGENTS.md"), "data rules\n").unwrap();
        let kept = discover_agents_md_chain_bounded(
        crate::env::process_io().as_ref(),
            Some(&workspace),
            None,
            Some(std::slice::from_ref(&data)),
        );
        let kept_text = merge_labeled_files(crate::env::process_io().as_ref(), &kept).unwrap();
        assert!(kept_text.contains("data rules"));
        assert!(kept_text.contains("inside"));
        assert!(!kept_text.contains("HOST-LEAK"));
    }

    #[test]
    fn skips_unix_filesystem_root() {
        if !cfg!(unix) {
            return;
        }
        assert!(discover_agents_md_chain(crate::env::process_io().as_ref(), Some(Path::new("/")), None).is_empty());
    }

    /// ② 上溯边界由**传入环境**的根回答：工作区在会话环境里，宿主上它父目录那份
    /// `AGENTS.md`（诱饵）与 `.git` 都不该被读到。
    #[test]
    fn workspace_walk_stops_at_env_roots_and_ignores_host_agents_md() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let data = home.join("data");
        let workspace = tmp.path().join("host/ws");
        fs::create_dir_all(&workspace).unwrap();
        // 诱饵：宿主上的同名文件与 git 根，都在会话根之外
        fs::write(tmp.path().join("host/AGENTS.md"), "HOST-LEAK\n").unwrap();
        init_git(&tmp.path().join("host"));
        // 工作区自己那份要读到
        fs::write(workspace.join("AGENTS.md"), "inside\n").unwrap();

        let session =
            crate::env::SessionEnv::open_roots("agents-md-decoy", &home, &data, &workspace).unwrap();
        let env = session.environment();
        let mut cacheable = Vec::new();
        push_agents_md_to_cacheable(
            env.as_ref(),
            &mut cacheable,
            workspace.to_str().expect("utf-8 temp path"),
            "",
        );
        let text = cacheable.join("\n");
        assert!(text.contains("inside"), "cacheable={cacheable:?}");
        assert!(
            !text.contains("HOST-LEAK"),
            "宿主同名 AGENTS.md 被读进来了：{cacheable:?}"
        );
    }
}
