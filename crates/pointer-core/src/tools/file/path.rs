use anyhow::{anyhow, Result};
use globset::{Glob, GlobSetBuilder};
use std::path::{Component, Path, PathBuf};

use crate::env::{ReadScope, WriteScope};
use crate::session_ctx::SessionCtx;

/// 当前生效的读权限范围：只认分发点给出的 `ctx`。
fn effective_read_scope(ctx: &SessionCtx) -> ReadScope {
    ctx.read_scope()
}

/// 当前生效的写权限范围：只认分发点给出的 `ctx`。
fn effective_write_scope(ctx: &SessionCtx) -> WriteScope {
    ctx.write_scope()
}

// Predefined file type globs (align with ripgrep; small curated set).
const FILE_TYPE_GLOBS: &[(&str, &[&str])] = &[
    ("rust", &["*.rs"]),
    ("toml", &["*.toml"]),
    ("py", &["*.py", "*.pyi"]),
    ("js", &["*.js", "*.jsx", "*.cjs", "*.mjs"]),
    ("ts", &["*.ts", "*.tsx", "*.mts", "*.cts"]),
    ("vue", &["*.vue"]),
    ("tsx", &["*.tsx"]),
    ("svelte", &["*.svelte"]),
    ("md", &["*.md", "*.mdx"]),
    ("json", &["*.json", "*.jsonc"]),
    ("yaml", &["*.yml", "*.yaml"]),
    ("html", &["*.html", "*.htm"]),
    ("css", &["*.css", "*.scss", "*.less"]),
    ("xml", &["*.xml", "*.xsl", "*.xslt"]),
    ("go", &["*.go"]),
    ("java", &["*.java"]),
    ("kt", &["*.kt", "*.kts"]),
    ("c", &["*.c", "*.h"]),
    ("cpp", &["*.cpp", "*.cc", "*.cxx", "*.hpp", "*.hh", "*.hxx"]),
    ("rb", &["*.rb", "*.rake", "*.gemspec"]),
    ("php", &["*.php", "*.phtml"]),
    ("swift", &["*.swift"]),
    ("scala", &["*.scala", "*.sc"]),
    ("sql", &["*.sql"]),
    ("sh", &["*.sh", "*.bash", "*.zsh"]),
];

/// Map user-facing type names (aliases, extensions, mixed case) to canonical keys in [`FILE_TYPE_GLOBS`].
fn normalize_file_type_name(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "rs" => "rust".to_string(),
        "python" => "py".to_string(),
        "javascript" => "js".to_string(),
        "typescript" => "ts".to_string(),
        "markdown" => "md".to_string(),
        "yml" => "yaml".to_string(),
        "kotlin" => "kt".to_string(),
        "c++" | "cxx" | "hpp" => "cpp".to_string(),
        "ruby" => "rb".to_string(),
        "shell" | "bash" | "zsh" => "sh".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn expand_file_types(types: &[String]) -> Result<Vec<String>> {
    let mut globs = Vec::new();
    for t in types {
        let canonical = normalize_file_type_name(t);
        let found = FILE_TYPE_GLOBS
            .iter()
            .find(|(name, _)| *name == canonical.as_str());
        match found {
            Some((_, g)) => globs.extend(g.iter().map(|s| s.to_string())),
            None => return Err(anyhow!("未知文件类型: {t}")),
        }
    }
    Ok(deduplicate_globs(globs))
}

pub(crate) fn deduplicate_globs(mut globs: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    globs.retain(|g| seen.insert(g.clone()));
    globs
}

pub(crate) fn build_glob_set(globs: Option<&[String]>) -> Result<Option<globset::GlobSet>> {
    if let Some(globs) = globs {
        if globs.is_empty() {
            Ok(None)
        } else {
            let mut builder = GlobSetBuilder::new();
            for g in globs {
                let glob = Glob::new(g).map_err(|e| anyhow!("无效 glob 模式 '{g}': {e}"))?;
                builder.add(glob);
            }
            let set = builder
                .build()
                .map_err(|e| anyhow!("构建 glob set 失败: {e}"))?;
            Ok(Some(set))
        }
    } else {
        Ok(None)
    }
}

/// Expand `~` / `~/…` to the session user's home directory.
fn session_home_for_tilde(ctx: &SessionCtx) -> Option<std::path::PathBuf> {
    let home = ctx.home_root().to_path_buf();
    if home.as_os_str().is_empty() {
        None
    } else {
        Some(home)
    }
}

// 宿主访问例外：`~/` 展开成宿主主目录（`host::user_home`）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
pub(crate) fn expand_user_path_for_file(
    ctx: &SessionCtx,
    user_path: &str,
) -> Result<String> {
    let session_home = session_home_for_tilde(ctx);
    let os_home = dirs::home_dir();
    expand_user_path_for_file_at(user_path, session_home.as_deref().or(os_home.as_deref()))
}

/// Same as [`expand_user_path_for_file`], with an explicit home for `~`.
pub(crate) fn expand_user_path_for_file_at(user_path: &str, home: Option<&Path>) -> Result<String> {
    let s = normalize_user_fspath(user_path);
    if s.is_empty() {
        return Ok(String::new());
    }
    if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
        return crate::media::access::expand_root_at(s, home)
            .map(|p| p.to_string_lossy().into_owned());
    }
    Ok(s.to_string())
}

/// Trim and drop redundant trailing `/` or `\` so `.../mod.rs/` resolves like `.../mod.rs`.
/// On Windows, leaves `C:\` unchanged when that is the whole path after trimming separators.
fn normalize_user_fspath(user_path: &str) -> &str {
    let s = user_path.trim();
    if s.is_empty() {
        return s;
    }
    #[cfg(unix)]
    {
        let t = s.trim_end_matches('/');
        if t.is_empty() {
            s
        } else {
            t
        }
    }
    #[cfg(windows)]
    {
        let t = s.trim_end_matches(|c| c == '/' || c == '\\');
        if t.is_empty() {
            return s;
        }
        let b = t.as_bytes();
        if b.len() == 2 && b[1] == b':' {
            return s;
        }
        t
    }
}

/// Binary-ish extensions to skip in grep
pub(crate) const SKIP_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "ico", "pdf", "zip", "gz", "7z", "rar", "exe", "dll",
    "so", "dylib", "wasm", "mp3", "mp4", "avi", "mkv", "ttf", "woff", "woff2", "eot",
];
// ---------------------------------------------------------------------------
// 环境感知的路径判定
//
// headless/desktop 档位的工作区是容器里的 `~/.pointer/...`，宿主上并不存在这条路径；
// 直接用 `Path::is_dir()` / `canonicalize()` 会误判成"工作区不存在"，让文件工具全线失败。
// 因此非 Local 档位一律走 `Environment`，且不再做宿主 canonicalize（沙箱路径已规范化）。
// ---------------------------------------------------------------------------

/// 路径是否存在：只问分发点给出的环境。
fn env_exists(ctx: &SessionCtx, path: &Path) -> bool {
    ctx.io().exists(path)
}

/// 路径是否是目录：只问分发点给出的环境。
fn env_is_dir(ctx: &SessionCtx, path: &Path) -> bool {
    ctx.io().metadata(path).map(|m| m.is_dir).unwrap_or(false)
}

/// 目录判定，**把失败原因交给调用方**。
///
/// 与 [`env_is_dir`] 的差别只在错误口径：`env_is_dir` 服务「存在吗」这类布尔
/// 场景（失败返回 false），这里服务 glob 前缀这类必须说清原因的场景——沙箱路径
/// 没有会话环境时不能报成「前缀不存在」。
pub(super) fn env_dir_state(ctx: &SessionCtx, path: &Path) -> Result<bool> {
    Ok(env_is_dir(ctx, path))
}

/// 路径规范化：只问分发点给出的环境；失败时保留原样（调用方要的是展示/比较）。
fn env_canonicalize(ctx: &SessionCtx, path: &Path) -> PathBuf {
    ctx.io()
        .canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
}

/// 工具层的工作区根：**只认分发点给出的 `ctx`**。
///
/// 不再有线程级覆盖：回合级的身份 / 环境 / 工作区由 `env::session_snapshot`
/// （task-local）承载，跨 `await`、跨线程都跟着 task 走；子 agent 换工作区时
/// 由它自己的回合快照（`session_snapshot::run_scoped`）承载，而不是改写线程局部。
/// 线程上残留的环境可能是别的用户的（并发回合复用 worker 线程时的现场故障），
/// 把它当工作区就是把别人的用户树当自己的。
pub fn workspace_root_from_ctx(ctx: &SessionCtx) -> String {
    ctx.workspace().display().to_string()
}

/// Workspace root for file/terminal tools: `ctx`'s workspace, nothing else.
///
/// **不回落到用户设置**：工作区是会话级概念，`UserSettings::workspace_root` 是
/// 桌面端遗留的「默认目录」，Web 多用户下既没有界面维护、又是进程级单文件，一旦
/// 残留沙箱路径就会顶替真实工作区。`ctx` 的工作区为空表示没有工作区上下文，由本
/// 函数报出可操作的错误。
pub fn resolve_tool_workspace_root(ctx: &SessionCtx) -> Result<PathBuf> {
    let raw = workspace_root_from_ctx(ctx);
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(anyhow!(
            "未设置工作区：本线程既没有会话工作区也没有绑定的执行环境（不会使用进程 cwd）"
        ));
    }
    let p = PathBuf::from(raw);
    // 三种失败分开报：环境没绑定 ≠ 沙箱里没这个路径 ≠ 宿主目录不存在。
    // 环境只有一个来源——分发点给出的 `ctx`。
    if let Some(err) = crate::env::workspace_dir_error(Some(ctx.io()), &p) {
        return Err(err);
    }
    if is_filesystem_root(&p) {
        return Err(anyhow!("工作区不能是文件系统根: {}", raw));
    }
    Ok(env_canonicalize(ctx, &p))
}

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

// 宿主访问例外：可写根清单含宿主标准目录（`host::user_home`）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn push_writable_root(
    ctx: &SessionCtx,
    roots: &mut Vec<PathBuf>,
    path: PathBuf,
    pinned: Option<&Path>,
) {
    if path.as_os_str().is_empty() {
        return;
    }
    let canon = env_canonicalize(ctx, &path);
    if roots.iter().any(|r| canon.starts_with(r)) {
        return;
    }
    // Never demote the conversation workspace when a broader root (home / temp_dir) is merged.
    roots.retain(|r| pinned.is_some_and(|p| r == p) || !r.starts_with(&canon));
    if roots.iter().any(|r| r == &canon) {
        return;
    }
    roots.push(canon);
}

// 宿主访问例外：可写根清单含宿主标准目录（`host::user_home` / `host::app_data`）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Allowed write roots for `file_write` / `file_edit`: workspace, home, temp, and common user data dirs.
///
/// The conversation workspace is always kept as the first entry and is never removed when
/// broader roots (home, `temp_dir`, …) are merged — nested temp workspaces would otherwise
/// disappear from the list and break any consumer that assumes `roots[0]` is the workspace.
#[cfg_attr(not(test), allow(dead_code))] // 仅测试直接调用；工具路径走 `writable_path_roots_at`
pub fn writable_path_roots(
    ctx: &SessionCtx,
    workspace_root: &Path,
) -> Result<Vec<PathBuf>> {
    writable_path_roots_at(ctx, workspace_root, dirs::home_dir().as_deref())
}

// 宿主访问例外：可写根清单含宿主标准目录（`host::user_home` / `host::app_data`）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Same as [`writable_path_roots`], with an explicit home entry (no env read).
pub fn writable_path_roots_at(
    ctx: &SessionCtx,
    workspace_root: &Path,
    home: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let mut roots = Vec::new();
    let ws = env_canonicalize(ctx, workspace_root);
    // 环境收口：非 Host 档位只放开工作区（及用户目录），不再列出 temp / desktop 等宿主目录。
    match effective_write_scope(ctx) {
        WriteScope::None => return Err(anyhow!("当前环境不允许写文件")),
        WriteScope::Workspace => return Ok(vec![ws]),
        WriteScope::User => {
            let env = ctx.io_arc();
            if env.path_map().is_host_passthrough() {
                log::warn!("file tool: user write scope refused a passthrough environment");
                return Err(anyhow!("文件工具缺少当前用户的执行环境"));
            }
            let mut scoped = Vec::new();
            for root in [env.home_root().to_path_buf(), env.data_root().to_path_buf()] {
                if root.as_os_str().is_empty() {
                    continue;
                }
                let canon = env_canonicalize(ctx, &root);
                if scoped.iter().any(|existing| existing == &canon) {
                    continue;
                }
                scoped.push(canon);
            }
            if (env.path_map().contains_guest(&ws) || env.path_map().to_agent(&ws).is_ok())
                && !scoped.iter().any(|root| ws.starts_with(root))
            {
                scoped.insert(0, ws);
            }
            if scoped.is_empty() {
                log::warn!("file tool: user write scope has no roots");
                return Err(anyhow!("当前环境不允许写文件"));
            }
            return Ok(scoped);
        }
        WriteScope::Host => {}
    }
    push_writable_root(ctx, &mut roots, ws.clone(), None);
    let pinned = roots.first().cloned();
    let pinned_ref = pinned.as_deref();

    if let Some(home) = home {
        push_writable_root(ctx, &mut roots, home.to_path_buf(), pinned_ref);
    }
    push_writable_root(ctx, &mut roots, std::env::temp_dir(), pinned_ref);

    for dir in [
        dirs::data_dir(),
        dirs::config_dir(),
        dirs::cache_dir(),
        dirs::desktop_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
    ]
    .into_iter()
    .flatten()
    {
        push_writable_root(ctx, &mut roots, dir, pinned_ref);
    }

    if let Ok(app) = crate::storage::app_data_dir() {
        push_writable_root(ctx, &mut roots, app, pinned_ref);
    }

    if roots.is_empty() {
        return Err(anyhow!("无法解析允许的写入目录"));
    }
    Ok(roots)
}

fn path_under_any_root(candidate: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| candidate.starts_with(root))
}

fn resolve_absolute_under_roots(
    ctx: &SessionCtx,
    roots: &[PathBuf],
    abs: &Path,
) -> Result<PathBuf> {
    let abs_owned = abs.to_path_buf();
    let mut probe = abs_owned.clone();
    loop {
        if probe.as_os_str().is_empty() {
            return Err(anyhow!("绝对路径不在允许的写入目录内"));
        }
        if env_exists(ctx, &probe) {
            let base = env_canonicalize(ctx, &probe);
            if !path_under_any_root(&base, roots) {
                return Err(anyhow!("绝对路径不在允许的写入目录内"));
            }
            let suffix = abs_owned
                .strip_prefix(&probe)
                .map_err(|_| anyhow!("绝对路径前缀解析失败"))?;
            for c in suffix.components() {
                match c {
                    Component::Normal(_) | Component::CurDir => {}
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err(anyhow!("绝对路径的尾部含非法路径组件"));
                    }
                }
            }
            let candidate = if suffix.as_os_str().is_empty() {
                base
            } else {
                base.join(suffix)
            };
            if !path_under_any_root(&candidate, roots) {
                return Err(anyhow!("路径不在允许的写入目录内"));
            }
            return Ok(candidate);
        }
        if !probe.pop() {
            return Err(anyhow!(
                "绝对路径不在允许的写入目录内（与已知目录无共同已存在路径）"
            ));
        }
    }
}

fn resolve_relative_under_workspace(root: &Path, user_path: &str) -> Result<PathBuf> {
    let user_path = normalize_user_fspath(user_path);
    if user_path.is_empty() {
        return Err(anyhow!("路径不能为空"));
    }
    if user_path.contains('\0') {
        return Err(anyhow!("路径含非法字符"));
    }
    let path = Path::new(user_path);
    if path.is_absolute() {
        return Err(anyhow!("相对路径含非法根组件"));
    }
    let mut acc = root.to_path_buf();
    for c in path.components() {
        match c {
            Component::Prefix(_) | Component::RootDir => {
                return Err(anyhow!("相对路径含非法根组件"));
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !acc.pop() {
                    return Err(anyhow!("路径越出工作区"));
                }
                if !acc.starts_with(root) {
                    return Err(anyhow!("路径越出工作区"));
                }
            }
            Component::Normal(s) => acc.push(s),
        }
    }
    if !acc.starts_with(root) {
        return Err(anyhow!("路径不在工作区内"));
    }
    Ok(acc)
}

/// Resolve `user_path` for `file_write` / `file_edit`.
///
/// Relative paths stay under the **conversation workspace** (`workspace_root` canonicalized).
/// Do not derive the relative base from other writable roots; [`writable_path_roots`] keeps
/// the workspace pinned at index 0, but callers should still pass `workspace_root` explicitly.
///
/// Absolute paths (including expanded `~`) may target workspace, user home, system temp,
/// standard user data dirs, or Pointer app data.
///
/// 归属证明就是 `ctx` 本身：分发点已经说清这次写属于哪个会话，这里不再向线程局部
/// 追问「有没有身份」。
pub fn resolve_writable_path(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
) -> Result<PathBuf> {
    let roots = writable_path_roots(ctx, workspace_root)?;
    let workspace = env_canonicalize(ctx, workspace_root);
    let expanded = expand_user_path_for_file(ctx, user_path)?;
    if expanded.is_empty() {
        return Err(anyhow!("路径不能为空"));
    }
    if expanded.contains('\0') {
        return Err(anyhow!("路径含非法字符"));
    }
    let path = Path::new(expanded.as_str());

    let out = if path.is_absolute() {
        resolve_absolute_under_roots(ctx, &roots, path)?
    } else {
        resolve_relative_under_workspace(&workspace, &expanded)?
    };

    if !path_under_any_root(&out, &roots) {
        return Err(anyhow!("路径不在允许的写入目录内"));
    }
    Ok(out)
}

/// Same as [`resolve_writable_path`], with an explicit home for `~` and for the
/// allowed home root — no process env involved.
// 只在测试里被调用（显式注入 home，不改进程 env）。
// 宿主访问例外：未绑定会话环境时的宿主兜底（路径规范化与存在性判定）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn resolve_writable_path_at(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
    home: Option<&Path>,
) -> Result<PathBuf> {
    let roots = writable_path_roots_at(ctx, workspace_root, home)?;
    let workspace = env_canonicalize(ctx, workspace_root);
    let expanded = expand_user_path_for_file_at(user_path, home)?;
    if expanded.is_empty() {
        return Err(anyhow!("路径不能为空"));
    }
    if expanded.contains('\0') {
        return Err(anyhow!("路径含非法字符"));
    }
    let path = Path::new(expanded.as_str());

    let out = if path.is_absolute() {
        resolve_absolute_under_roots(ctx, &roots, path)?
    } else {
        resolve_relative_under_workspace(&workspace, &expanded)?
    };

    if !path_under_any_root(&out, &roots) {
        return Err(anyhow!("路径不在允许的写入目录内"));
    }
    Ok(out)
}

/// Resolve an **absolute** path for `file:write` / `file:edit`: must stay under canonical `root`.
/// The target file (or missing parent dirs) may not exist yet; resolution walks up to an
fn resolve_absolute_under_workspace(
    ctx: &SessionCtx,
    root: &Path,
    abs: &Path,
) -> Result<PathBuf> {
    resolve_absolute_under_roots(ctx, &[env_canonicalize(ctx, root)], abs)
}

/// Resolve `user_path` (relative to root, or absolute but must stay under canonical `root`).
/// Rejects traversal outside root.
pub fn resolve_within_workspace_root(
    ctx: &SessionCtx,
    root: &Path,
    user_path: &str,
) -> Result<PathBuf> {
    let root = env_canonicalize(ctx, root);
    let user_path = normalize_user_fspath(user_path);
    if user_path.is_empty() {
        return Err(anyhow!("路径不能为空"));
    }
    if user_path.contains('\0') {
        return Err(anyhow!("路径含非法字符"));
    }
    let path = Path::new(user_path);

    let out = if path.is_absolute() {
        resolve_absolute_under_workspace(ctx, &root, path)?
    } else {
        let mut acc = root.clone();
        for c in path.components() {
            match c {
                Component::Prefix(_) | Component::RootDir => {
                    return Err(anyhow!("相对路径含非法根组件"));
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if !acc.pop() {
                        return Err(anyhow!("路径越出工作区"));
                    }
                    if !acc.starts_with(&root) {
                        return Err(anyhow!("路径越出工作区"));
                    }
                }
                Component::Normal(s) => acc.push(s),
            }
        }
        acc
    };

    if !out.starts_with(&root) {
        return Err(anyhow!("路径不在工作区内"));
    }
    Ok(out)
}

/// Absolute path string for tool JSON responses. Prefer [`Path::canonicalize`] when it succeeds.
pub(crate) fn path_display_abs(ctx: &SessionCtx, path: &Path) -> String {
    env_canonicalize(ctx, path).display().to_string()
}

/// 工作区相对路径（UI 展示用）。落在工作区外返回 `None`。
///
/// 为什么由后端算：会话里存的 `workspaceRoot` 是**契约形态**（`~/...`，见
/// `user_data_paths::contract_workspace_for_tier`），工具结果里的 `path` 是
/// **绝对形态**（沙箱里是 `/home/pointer/...`）。浏览器没有 guest 家目录的知识，
/// 两者做前缀比较必然对不上，只能靠猜。写入点知道真实工作区，这里算好，UI 直接用。
pub(crate) fn path_display_rel(ctx: &SessionCtx, path: &Path) -> Option<String> {
    let root = env_canonicalize(ctx, ctx.workspace());
    let abs = env_canonicalize(ctx, path);
    let rel = abs.strip_prefix(&root).ok()?;
    let text = rel.to_string_lossy().replace('\\', "/");
    let text = text.trim_matches('/');
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

const MAX_PATH_HINTS: usize = 8;

fn levenshtein_ascii(a: &str, b: &str) -> u32 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len() as u32;
    }
    if b.is_empty() {
        return a.len() as u32;
    }
    let mut prev: Vec<u32> = (0..=b.len()).map(|i| i as u32).collect();
    let mut curr = vec![0u32; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        curr[0] = (i + 1) as u32;
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

fn path_name_similarity(want: &str, candidate: &str) -> u32 {
    let a = want.trim().to_ascii_lowercase();
    let b = candidate.trim().to_ascii_lowercase();
    if a.is_empty() {
        return u32::MAX;
    }
    if a == b {
        return 0;
    }
    if b.contains(&a) || a.contains(&b) {
        return 1;
    }
    let dist = levenshtein_ascii(&a, &b);
    if dist <= 3 {
        2 + dist
    } else {
        u32::MAX
    }
}

// 宿主访问例外：未绑定会话环境时的宿主兜底（路径规范化与存在性判定）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
/// Parent directory to list when `user_path` does not exist, plus the missing final name.
fn listing_base_for_missing_path(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
) -> Option<(PathBuf, String)> {
    let user_path = normalize_user_fspath(user_path);
    let path = Path::new(user_path);
    let want = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(user_path)
        .to_string();

    if path.is_absolute() {
        let mut probe = path.to_path_buf();
        loop {
            if env_exists(ctx, &probe) && env_is_dir(ctx, &probe) {
                let base = env_canonicalize(ctx, &probe);
                return Some((base, want));
            }
            if !probe.pop() {
                break;
            }
        }
        let ws = env_canonicalize(ctx, workspace_root);
        let probe_str = user_path.replace('\\', "/");
        let ws_str = ws.to_string_lossy().replace('\\', "/");
        if probe_str.starts_with(&ws_str) {
            return Some((ws, want));
        }
        None
    } else {
        let root = env_canonicalize(ctx, workspace_root);
        let base = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .and_then(|parent| {
                resolve_within_workspace_root(ctx, &root, parent.to_str()?).ok()
            })
            .filter(|p| env_exists(ctx, p) && env_is_dir(ctx, p))
            .map(|p| env_canonicalize(ctx, &p))
            .unwrap_or(root);
        Some((base, want))
    }
}

fn collect_path_hints(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
) -> Vec<String> {
    let Some((list_base, want)) = listing_base_for_missing_path(ctx, workspace_root, user_path)
    else {
        return Vec::new();
    };
    // 提示只需要一个能列目录的句柄，就是分发点给出的那一个。不能用
    // `effective_env()`——沙箱部署下那是 `DeniedEnv`，连提示都列不出来，
    // 用户只看到一句干巴巴的「路径不存在」。
    let env = ctx.io_arc();
    if env.path_map().is_host_passthrough() {
        log::warn!("file tool: path hints skipped, no user environment");
        return Vec::new();
    }
    let Ok(entries) = env.list_dir(&list_base) else {
        return Vec::new();
    };
    let is_dir_of = |entry: &crate::env::DirEntry| -> Option<bool> {
        if entry.is_symlink {
            env.metadata(&entry.path).ok().map(|m| m.is_dir)
        } else {
            Some(entry.is_dir)
        }
    };

    let mut scored: Vec<(u32, String)> = Vec::new();
    for entry in &entries {
        let name = entry.name.clone();
        if name.starts_with('.') {
            continue;
        }
        let Some(is_dir) = is_dir_of(entry) else {
            continue;
        };
        let score = if is_dir {
            path_name_similarity(&want, &name)
        } else {
            path_name_similarity(&want, &name).saturating_add(10)
        };
        if score < u32::MAX {
            scored.push((score, path_display_abs(ctx, &entry.path)));
        }
    }
    scored.sort_by_key(|(s, p)| (*s, p.clone()));
    scored.dedup_by(|a, b| a.1 == b.1);
    if scored.is_empty() {
        for entry in &entries {
            if scored.len() >= MAX_PATH_HINTS {
                break;
            }
            if entry.name.starts_with('.') {
                continue;
            }
            if is_dir_of(entry) == Some(true) {
                scored.push((u32::MAX, path_display_abs(ctx, &entry.path)));
            }
        }
    } else {
        scored.truncate(MAX_PATH_HINTS);
    }
    scored.into_iter().map(|(_, p)| p).collect()
}

/// 路径提示只需要一个能列目录的环境句柄（见 [`collect_path_hints`]）。
pub(crate) fn path_error_with_hints(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
    message: impl std::fmt::Display,
) -> anyhow::Error {
    let hints = collect_path_hints(ctx, workspace_root, user_path);
    if hints.is_empty() {
        anyhow!("{message}")
    } else {
        anyhow!("{message}\n可能的路径: {}", hints.join(", "))
    }
}

/// Resolve a path for read-only tools that require an existing file or directory.
pub(crate) fn resolve_existing_read_path(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
    purpose: &str,
) -> Result<PathBuf> {
    let p = resolve_accessible_path(ctx, workspace_root, user_path).map_err(|e| {
        path_error_with_hints(
            ctx,
            workspace_root,
            user_path,
            format!("{purpose} 路径无效: {e}"),
        )
    })?;
    if env_exists(ctx, &p) {
        Ok(p)
    } else {
        Err(path_error_with_hints(
            ctx,
            workspace_root,
            user_path,
            format!("{purpose} 路径不存在: {}", user_path.trim()),
        ))
    }
}

/// Best-effort absolute display for a user-supplied path in read errors (batch budget skips, etc.).
pub(crate) fn path_display_for_read_request(
    ctx: &SessionCtx,
    workspace_root: &Path,
    path_str: &str,
) -> String {
    resolve_accessible_path(ctx, workspace_root, path_str)
        .map(|p| path_display_abs(ctx, &p))
        .unwrap_or_else(|_| path_str.to_string())
}

/// Resolve paths for **read-only** `file` methods. Relative paths must stay under `workspace_root`.
/// **Absolute** paths are canonicalized as-is so other projects can be read when the user provides them.
///
/// 绑定非 Host 读权限的环境时，绝对路径必须落在允许范围内（工作区 / 用户目录）。
pub fn resolve_accessible_path(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
) -> Result<PathBuf> {
    let workspace_root = env_canonicalize(ctx, workspace_root);
    let user_path = expand_user_path_for_file(ctx, user_path)?;
    if user_path.is_empty() {
        return Err(anyhow!("路径不能为空"));
    }
    if user_path.contains('\0') {
        return Err(anyhow!("路径含非法字符"));
    }
    let path = Path::new(user_path.as_str());
    if path.is_absolute() {
        // 存在性按分发点给出的环境判断。
        if !env_exists(ctx, path) {
            return Err(anyhow!("路径无效或不存在: {}", path.display()));
        }
        let resolved = env_canonicalize(ctx, path);
        if !read_allowed(ctx, &resolved, &workspace_root) {
            return Err(anyhow!("路径不在当前环境允许读取的范围内"));
        }
        return Ok(resolved);
    }
    resolve_within_workspace_root(ctx, &workspace_root, user_path.as_str())
}

/// Same as [`resolve_accessible_path`], with an explicit home for `~`.
// 同上：测试用的显式 home 版本。
// 宿主访问例外：未绑定会话环境时的宿主兜底（路径规范化与存在性判定）（阶段 1 只加门禁，不改行为；阶段 3 迁移时删除）。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
#[cfg_attr(not(test), allow(dead_code))]
pub fn resolve_accessible_path_at(
    ctx: &SessionCtx,
    workspace_root: &Path,
    user_path: &str,
    home: Option<&Path>,
) -> Result<PathBuf> {
    let workspace_root = env_canonicalize(ctx, workspace_root);
    let user_path = expand_user_path_for_file_at(user_path, home)?;
    if user_path.is_empty() {
        return Err(anyhow!("路径不能为空"));
    }
    if user_path.contains('\0') {
        return Err(anyhow!("路径含非法字符"));
    }
    let path = Path::new(user_path.as_str());
    if path.is_absolute() {
        if !env_exists(ctx, path) {
            return Err(anyhow!("路径无效或不存在: {}", path.display()));
        }
        let resolved = env_canonicalize(ctx, path);
        if !read_allowed(ctx, &resolved, &workspace_root) {
            return Err(anyhow!("路径不在当前环境允许读取的范围内"));
        }
        return Ok(resolved);
    }
    resolve_within_workspace_root(ctx, &workspace_root, user_path.as_str())
}

fn read_allowed(ctx: &SessionCtx, resolved: &Path, workspace_root: &Path) -> bool {
    match effective_read_scope(ctx) {
        ReadScope::Host => true,
        ReadScope::None => false,
        ReadScope::Workspace => resolved.starts_with(workspace_root),
        ReadScope::User => {
            let env = ctx.io_arc();
            if env.path_map().is_host_passthrough() {
                log::warn!("file tool: user read scope refused a passthrough environment");
                return false;
            }
            env.path_map().contains_guest(resolved) || env.path_map().to_agent(resolved).is_ok()
        }
    }
}

#[cfg(test)]
mod resolve_root_tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use crate::env::{Capabilities, SessionEnv};

    /// 显式上下文：工具入口一律要求 `&SessionCtx`，测试按同一契约构造，
    /// 不再依赖线程局部的隐式绑定。
    fn ctx_for(dir: &std::path::Path) -> SessionCtx {
        let session = SessionEnv::open_roots("test", dir, dir, dir).expect("session");
        SessionCtx::new(session.environment(), "test", "", dir)
    }

    fn ctx_with_caps(dir: &std::path::Path, caps: Capabilities) -> SessionCtx {
        let session =
            SessionEnv::open_with("test", dir, dir, dir, Some(caps)).expect("session");
        SessionCtx::new(session.environment(), "test", "", dir)
    }

    #[test]
    fn resolve_tool_workspace_root_rejects_unix_filesystem_root() {
        if !cfg!(unix) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let session = SessionEnv::open_roots("test", dir.path(), dir.path(), dir.path())
            .expect("session");
        // 工作区只来自 `ctx`：显式把它设成文件系统根，解析必须拒绝。
        let ctx = SessionCtx::new(session.environment(), "test", "", "/");
        let err = resolve_tool_workspace_root(&ctx).unwrap_err().to_string();
        assert!(err.contains("文件系统根"), "{err}");
    }

    #[test]
    fn resolve_tool_workspace_root_uses_ctx_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_for(dir.path());
        let got = resolve_tool_workspace_root(&ctx).unwrap();
        assert_eq!(got, dir.path().canonicalize().unwrap());
    }

    #[test]
    fn workspace_read_scope_rejects_absolute_paths_outside_workspace() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, b"x").unwrap();
        let inside_file = ws.path().join("inside.txt");
        std::fs::write(&inside_file, b"y").unwrap();

        let ctx = ctx_with_caps(
            ws.path(),
            Capabilities {
                read_scope: ReadScope::Workspace,
                ..Capabilities::local()
            },
        );

        assert!(resolve_accessible_path(&ctx, ws.path(), inside_file.to_str().unwrap()).is_ok());
        let err = resolve_accessible_path(&ctx, ws.path(), outside_file.to_str().unwrap())
            .unwrap_err()
            .to_string();
        // 会话环境看不见用户树外的宿主文件，读请求在存在性检查就被拒绝。
        assert!(
            err.contains("路径无效或不存在") || err.contains("允许读取"),
            "{err}"
        );
    }

    #[test]
    fn workspace_write_scope_narrows_writable_roots_to_workspace() {
        let ws = tempfile::tempdir().unwrap();
        let ctx = ctx_with_caps(
            ws.path(),
            Capabilities {
                write_scope: WriteScope::Workspace,
                ..Capabilities::local()
            },
        );
        let roots = writable_path_roots(&ctx, ws.path()).unwrap();
        assert_eq!(roots, vec![ws.path().canonicalize().unwrap()]);
        // 工作区外的绝对路径不再可写。
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("x.txt");
        assert!(resolve_writable_path(&ctx, ws.path(), outside_file.to_str().unwrap()).is_err());
    }

    #[test]
    fn write_scope_none_rejects_all_writes() {
        let ws = tempfile::tempdir().unwrap();
        let ctx = ctx_with_caps(
            ws.path(),
            Capabilities {
                write_scope: WriteScope::None,
                ..Capabilities::local()
            },
        );
        let err = writable_path_roots(&ctx, ws.path()).unwrap_err().to_string();
        assert!(err.contains("不允许写"), "{err}");
    }

    /// Host 写权限档位仍然列出宿主写入根（工作区固定在首位）。
    #[test]
    fn host_write_scope_keeps_host_write_roots() {
        let ws = tempfile::tempdir().unwrap();
        let ctx = ctx_with_caps(
            ws.path(),
            Capabilities {
                write_scope: WriteScope::Host,
                ..Capabilities::local()
            },
        );
        let roots = writable_path_roots(&ctx, ws.path()).unwrap();
        assert!(roots.len() > 1, "Host 档位应保留宿主写入根: {roots:?}");
        assert_eq!(roots[0], ws.path().canonicalize().unwrap());
    }

    /// `~` 与 `~/Desktop` 是**宿主概念**：按宿主主目录展开，不跟会话环境走。
    ///
    /// 这是明确保留项（`HOST_ACCESS_EXEMPTIONS` 里 `tools/file/path.rs` 那条）：
    /// 用户的真实主目录 / 桌面只有宿主知道，容器里没有这两个目录。用例把行为钉住，
    /// 免得下次重构顺手把它们改成「会话 home」。
    #[test]
    fn tilde_and_desktop_expand_on_the_host_home() {
        let host_home = tempfile::tempdir().unwrap();
        let home = host_home.path();

        let desktop = expand_user_path_for_file_at("~/Desktop/notes.md", Some(home)).unwrap();
        assert_eq!(
            PathBuf::from(&desktop),
            home.join("Desktop").join("notes.md"),
            "`~/Desktop` 必须按宿主主目录展开"
        );

        let bare = expand_user_path_for_file_at("~", Some(home)).unwrap();
        assert_eq!(PathBuf::from(&bare), home.to_path_buf());
    }

    /// 工作区相对路径按**会话环境**回答：相对路径落在 `ctx` 的工作区下，
    /// 规范化也问环境，不看进程 cwd。
    #[test]
    fn workspace_relative_paths_resolve_through_session_environment() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("ws");
        std::fs::create_dir_all(workspace.join("src")).unwrap();
        let ctx = ctx_for(&workspace);

        let got = resolve_accessible_path(&ctx, &workspace, "src/main.rs").unwrap();
        assert_eq!(
            got,
            workspace.canonicalize().unwrap().join("src").join("main.rs")
        );
        // 越出工作区一律拒绝（相对路径的边界按 env 规范化后的根判）。
        let err = resolve_accessible_path(&ctx, &workspace, "../outside.txt")
            .unwrap_err()
            .to_string();
        assert!(err.contains("工作区"), "{err}");
    }
}

#[cfg(test)]
mod workspace_context_tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;

    /// `ctx` 没有工作区时，不回落用户设置，也不读线程局部，而是报出可操作的错。
    #[test]
    fn workspace_root_errors_without_context() {
        let dir = tempfile::tempdir().unwrap();
        let session = crate::env::SessionEnv::open_roots("test", dir.path(), dir.path(), dir.path())
            .expect("session");
        let ctx = SessionCtx::new(session.environment(), "test", "", "");
        let err = resolve_tool_workspace_root(&ctx).expect_err("must fail without context");
        let msg = format!("{err:#}");
        assert!(msg.contains("未设置工作区"), "unexpected message: {msg}");
        assert!(
            !msg.contains("settings.workspaceRoot"),
            "不应再提示用户设置字段"
        );
    }

    fn snapshot_for(
        uid: &str,
        dir: &std::path::Path,
    ) -> crate::env::session_snapshot::SessionSnapshot {
        let scope = crate::env::SessionScope::id_for(uid, "").expect("scope");
        let session = crate::env::SessionEnv::open_roots(&scope, dir, dir, dir).expect("session");
        crate::env::session_snapshot::SessionSnapshot::from_session("conv-ws", uid, session)
    }

    /// 子 agent 的工作区由**嵌套回合快照**（task-local）承载：作用域内读到子工作区，
    /// 出栈后恢复父工作区。这条路径替代了原来跨 `await` 持有的 thread-local。
    #[tokio::test]
    async fn nested_snapshot_scopes_and_restores_the_workspace() {
        let parent = tempfile::tempdir().unwrap();
        let child = tempfile::tempdir().unwrap();
        let parent_want = parent.path().canonicalize().unwrap();
        let child_want = child.path().canonicalize().unwrap();
        let parent_dir = parent.path().to_path_buf();
        let child_dir = child.path().to_path_buf();

        fn read_workspace() -> std::path::PathBuf {
            let ctx =
                crate::session_ctx::ctx_for_entry(std::path::Path::new("")).expect("entry ctx");
            resolve_tool_workspace_root(&ctx).expect("workspace")
        }

        crate::env::session_snapshot::run_scoped(snapshot_for("alice", &parent_dir), async {
            assert_eq!(read_workspace(), parent_want, "父作用域");
            crate::env::session_snapshot::run_scoped(snapshot_for("alice", &child_dir), async {
                for _ in 0..8 {
                    tokio::task::yield_now().await;
                }
                assert_eq!(read_workspace(), child_want, "子作用域（跨 await）");
            })
            .await;
            assert_eq!(read_workspace(), parent_want, "出栈后恢复父工作区");
        })
        .await;
    }
}
