//! Workspace-scoped file tools: single registry tool `file` with `method` (like Computer `mouse:method`).
//! Root from session/settings `workspaceRoot` (never process `cwd`).
mod edit;
mod glob;
mod grep;
mod list;
mod path;
mod read;
mod write;

use super::{ToolEntry, ToolHandler, ToolRegistry};
use crate::agents::{current_file_tool_lead_profile, AgentProfile};
use anyhow::{anyhow, Result};
use log::warn;
use std::sync::Arc;

pub use path::{
    resolve_accessible_path, resolve_tool_workspace_root, resolve_within_workspace_root,
    resolve_writable_path, workspace_root_from_ctx,
};

use edit::execute_file_edit_payload;
use glob::execute_file_glob_payload;
use grep::execute_file_grep_payload_with;
use list::execute_file_list_payload;
use read::execute_file_read_with;
use write::execute_file_write_payload;

/// 文件工具执行路径用的执行环境。`ctx` 是分发点给出的唯一答案。
///
/// 宿主的「直通」环境（整机恒等映射）在这里仍然被拒：工具拿到的必须是会话环境，
/// 否则 `~/` 展开与写入根都会落到整机文件视图上。
pub(super) fn tool_env(
    ctx: &crate::session_ctx::SessionCtx,
    root: &std::path::Path,
) -> Result<Arc<dyn crate::env::Environment>> {
    let env = ctx.io_arc();
    if !env.path_map().is_host_passthrough() {
        return Ok(env);
    }
    log::warn!(
        "file tool: ignoring host passthrough for {}",
        root.display()
    );
    anyhow::bail!("文件工具缺少当前用户的执行环境")
}

/// Doc for registry tool `file`; keep in sync with `prompts/file.md`.
const FILE_MD: &str = include_str!("../prompts/file.md");
/// Stable dedup key for system tool appendix (under `crates/pointer-core/src/`).
const FILE_DOC_SOURCE: &str = "tools/prompts/file.md";
/// Standalone schemas for flat file tools (no `method` enum).
const FILE_SCHEMA_YAML: &str = include_str!("../prompts/file.schema.yaml");

pub(crate) const MAX_GREP_FILE_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const DEFAULT_GLOB_RESULTS: usize = 100;
pub(crate) const MAX_GLOB_RESULTS: usize = 500;
pub(crate) const DEFAULT_LIST_ENTRIES: usize = 100;
pub(crate) const MAX_LIST_ENTRIES: usize = 2000;
pub(crate) const MAX_WALK_DEPTH: usize = 64;
pub(crate) const CONTEXT_LINES: usize = 2;

/// Runtime caps for `file_read` / `file_grep`. Tool arguments may only lower
/// byte / grep-hit ceilings. `file_read` `limit` defaults to 500 and cannot
/// exceed `read_max_lines`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FileToolLimits {
    pub read_max_bytes: usize,
    pub line_max_bytes: usize,
    pub grep_max_results: usize,
    pub read_max_lines: usize,
}

impl Default for FileToolLimits {
    fn default() -> Self {
        Self {
            read_max_bytes: crate::models::DEFAULT_FILE_READ_MAX_BYTES as usize,
            line_max_bytes: crate::models::DEFAULT_FILE_LINE_MAX_BYTES as usize,
            grep_max_results: crate::models::DEFAULT_FILE_GREP_MAX_RESULTS as usize,
            read_max_lines: crate::models::CEILING_FILE_READ_LIMIT as usize,
        }
    }
}

impl FileToolLimits {
    pub(crate) fn from_user(user: &crate::models::UserSettings) -> Self {
        Self {
            read_max_bytes: crate::models::clamp_file_read_max_bytes(user.file_read_max_bytes)
                as usize,
            line_max_bytes: crate::models::clamp_file_line_max_bytes(user.file_line_max_bytes)
                as usize,
            grep_max_results: crate::models::clamp_file_grep_max_results(user.file_grep_max_results)
                as usize,
            read_max_lines: crate::models::CEILING_FILE_READ_LIMIT as usize,
        }
    }

    pub(crate) fn from_saved_user() -> Self {
        crate::storage::load_user_settings()
            .map(|u| Self::from_user(&u))
            .unwrap_or_default()
    }
}

pub fn register_all(reg: &ToolRegistry) {
    let doc = super::tool_doc::doc_markdown_without_schema_fence(FILE_MD);
    let schemas = super::tool_doc::load_tools_from_schema_yaml(FILE_SCHEMA_YAML)
        .expect("file.schema.yaml must be valid");
    let prompt = doc.trim().to_string();

    let explore_guard = |_args: &serde_json::Value, tool_name: &str| -> Result<()> {
        if matches!(
            current_file_tool_lead_profile(),
            Some(AgentProfile::Explore)
        ) {
            warn!("file tool: rejecting mutating tool `{tool_name}` for explore lead profile");
            return Err(anyhow!(
                "Explore worker is read-only: {tool_name} is not allowed."
            ));
        }
        Ok(())
    };

    for (name, schema) in schemas {
        let is_write = name == "file_write" || name == "file_edit";
        let risk = if is_write { "high" } else { "low" };
        let prompt = prompt.clone();

        let handler: ToolHandler = match name.as_str() {
            "file_read" => Arc::new(move |ctx, args| {
                let root = resolve_tool_workspace_root(ctx)?;
                execute_file_read_with(ctx, &args, &root, &FileToolLimits::from_saved_user())
            }),
            "file_write" => Arc::new(move |ctx, args| {
                let root = resolve_tool_workspace_root(ctx)?;
                explore_guard(&args, "file_write")?;
                execute_file_write_payload(ctx, &args, &root)
            }),
            "file_edit" => Arc::new(move |ctx, args| {
                let root = resolve_tool_workspace_root(ctx)?;
                explore_guard(&args, "file_edit")?;
                execute_file_edit_payload(ctx, &args, &root)
            }),
            "file_glob" => Arc::new(move |ctx, args| {
                let root = resolve_tool_workspace_root(ctx)?;
                execute_file_glob_payload(ctx, &args, &root)
            }),
            "file_grep" => Arc::new(move |ctx, args| {
                let root = resolve_tool_workspace_root(ctx)?;
                execute_file_grep_payload_with(
                    ctx,
                    &args,
                    &root,
                    &FileToolLimits::from_saved_user(),
                )
            }),
            "file_list" => Arc::new(move |ctx, args| {
                let root = resolve_tool_workspace_root(ctx)?;
                execute_file_list_payload(ctx, &args, &root)
            }),
            _ => panic!("Unknown file tool: {name}"),
        };

        reg.register(
            ToolEntry::new(
                name.clone(),
                FILE_DOC_SOURCE,
                risk,
                is_write,
                prompt.clone(),
                handler,
            )
            .with_schema(schema),
        );
    }
}
/// Tool JSON often uses camelCase in schema; models trained on other agents may emit snake_case.
pub(crate) fn json_str<'a>(
    args: &'a serde_json::Value,
    camel: &str,
    snake: &str,
) -> Option<&'a str> {
    args.get(camel)
        .and_then(|v| v.as_str())
        .or_else(|| args.get(snake).and_then(|v| v.as_str()))
}

/// Parse a JSON number or numeric string as `u64`.
/// Models often emit `"2030"` (string) or `2030.0` instead of an integer.
pub(crate) fn json_value_as_u64(v: &serde_json::Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(n) = v.as_i64() {
        return u64::try_from(n).ok();
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= u64::MAX as f64 {
            return Some(f as u64);
        }
        return None;
    }
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse().ok())
}

/// First present key among `keys` that parses as a non-negative integer.
pub(crate) fn json_u64_opt_keys<'a>(
    args: &serde_json::Value,
    keys: &[&'a str],
) -> Option<(u64, &'a str)> {
    for key in keys {
        let Some(v) = args.get(*key) else {
            continue;
        };
        if v.is_null() {
            continue;
        }
        match json_value_as_u64(v) {
            Some(n) => return Some((n, *key)),
            None => {
                warn!("file tool: {key} present but not a non-negative integer: {v}");
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::edit::try_unique_text_replace;
    use super::grep::execute_file_grep_payload;
    use super::path::writable_path_roots;
    use super::read::execute_file_read;
    use super::{
        execute_file_edit_payload, execute_file_glob_payload, execute_file_grep_payload_with,
        execute_file_list_payload, execute_file_write_payload, resolve_accessible_path,
        resolve_within_workspace_root, resolve_writable_path, FileToolLimits,
    };
    use serde_json::json;
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    /// 绑定一个**有归属**的用户会话：环境 + 身份一起进，scope id 与 uid 一致
    /// （`SessionScope::id_for`）。只绑环境不绑身份等于「残留环境」，写入路径解析
    /// 会按设计拒绝。
    fn bind_user_tree(
        root: &Path,
    ) -> (
        crate::env::EnvironmentGuard,
        crate::session_user_env::SessionUserIdGuard,
    ) {
        let scope = crate::env::SessionScope::id_for("test-file", "").expect("scope id");
        let env = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots(&scope, root, root, root).expect("test session"),
        );
        let user = crate::session_user_env::SessionUserIdGuard::enter("test-file".to_string());
        (env, user)
    }

    /// 测试用显式上下文：环境来自 `bind_user_tree` 绑好的会话。
    ///
    /// 工具入口现在要求 `&SessionCtx`（分发点构造一次），测试按同一契约显式构造，
    /// 不再依赖线程局部的隐式查找。
    ///
    /// 没绑定会话的用例（参数校验 / 「无会话不得读宿主文件」）拿到的是
    /// `test_denied_env()`——与生产里「拿不到会话环境」同一形态：拒绝一切 IO，
    /// 不碰宿主。
    fn test_ctx() -> crate::session_ctx::SessionCtx {
        match crate::env::require_session() {
            Ok(session) => crate::session_ctx::SessionCtx::new(
                session.environment(),
                "test-file",
                "",
                session.workspace_root(),
            ),
            Err(_) => crate::session_ctx::SessionCtx::new(
                crate::env::test_denied_env(),
                "test-file",
                "",
                Path::new("/"),
            ),
        }
    }

    /// 没有会话环境时的上下文：`test_denied_env()` 拒绝一切 IO。
    #[allow(dead_code)] // 显式保留：需要「拒绝执行」形态的用例用它
    fn denied_ctx(root: &Path) -> crate::session_ctx::SessionCtx {
        crate::session_ctx::SessionCtx::new(crate::env::test_denied_env(), "test-file", "", root)
    }

    /// 宿主档位上下文（读/写范围都是 Host、路径表恒等映射）：原本「没有绑定环境
    /// = 宿主」的用例现在必须显式说出这一档，不能再靠隐式回落。
    fn host_ctx(root: &Path) -> crate::session_ctx::SessionCtx {
        let env: std::sync::Arc<dyn crate::env::Environment> = std::sync::Arc::new(
            crate::env::LocalEnv::with_roots(root, root, root),
        );
        crate::session_ctx::SessionCtx::new(env, "test-file", "", root)
    }

    #[test]
    fn file_read_without_session_does_not_return_host_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        fs::write(tmp.path().join("secret.txt"), "host-secret\n").unwrap();
        let err = execute_file_read(&test_ctx(), &json!({ "path": "secret.txt" }), tmp.path()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("文件工具缺少当前用户的执行环境"), "{msg}");
        assert!(!msg.contains("host-secret"), "{msg}");
    }

    #[test]
    fn file_read_single_path_returns_content_object() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("solo.txt"), "only\n").unwrap();
        let out = execute_file_read(&test_ctx(), &json!({ "path": "solo.txt" }), root).expect("read");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["content"].as_str().unwrap().contains("only"));
        assert_eq!(v["offset"], 1);
        assert_eq!(v["limit"], crate::models::DEFAULT_FILE_READ_LIMIT);
        assert_eq!(v["truncated"], false);
        assert!(v.get("files").is_none());
    }

    #[test]
    fn file_read_accepts_file_alias_and_line_range() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("x.txt"), "p1\np2\np3\np4\n").unwrap();
        let out = execute_file_read(&test_ctx(), &json!({ "file": "x.txt", "offset": 2, "limit": 2 }), root)
            .expect("read");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["content"].as_str().unwrap(), "p2\np3");
        assert_eq!(v["offset"], 2);
        assert_eq!(v["limit"], 2);
    }

    #[test]
    fn file_read_defaults_limit_and_stops_before_eof() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let default_limit = crate::models::DEFAULT_FILE_READ_LIMIT as usize;
        let mut body = String::new();
        for i in 1..=default_limit + 50 {
            body.push_str(&format!("L{i}\n"));
        }
        fs::write(root.join("long.txt"), &body).unwrap();
        let out = execute_file_read(&test_ctx(), &json!({ "path": "long.txt" }), root).expect("read");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let content = v["content"].as_str().unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), default_limit);
        assert_eq!(lines[0], "L1");
        assert_eq!(lines[default_limit - 1], format!("L{default_limit}"));
        assert_eq!(v["offset"], 1);
        assert_eq!(v["limit"], default_limit as u64);
        assert_eq!(v["truncated"], true);
        assert_eq!(v["readLines"], default_limit as u64);
        let warning = v["warning"].as_str().unwrap();
        assert!(warning.contains("more follows"), "{warning}");
        assert!(
            warning.contains(&format!("\"offset\": {}", default_limit + 1)),
            "{warning}"
        );
    }

    #[test]
    fn file_read_warning_points_at_next_offset() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("x.txt"), "p1\np2\np3\np4\n").unwrap();
        let out = execute_file_read(
            &test_ctx(),
            &json!({ "path": "x.txt", "offset": 2, "limit": 2 }),
            root,
        )
        .expect("read");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["content"].as_str().unwrap(), "p2\np3");
        assert_eq!(v["truncated"], true);
        assert_eq!(v["readLines"], 2);
        assert!(v.get("totalLines").is_none(), "{v}");
        let warning = v["warning"].as_str().unwrap();
        assert!(warning.contains("returned lines 2-3 (2 lines)"), "{warning}");
        assert!(warning.contains("\"offset\": 4"), "{warning}");
        assert!(warning.contains("\"path\": \"x.txt\""), "{warning}");
    }

    #[test]
    fn file_read_ignores_legacy_line_start_end_keys() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("x.txt"), "p1\np2\np3\np4\n").unwrap();
        let out = execute_file_read(&test_ctx(), 
            &json!({ "path": "x.txt", "lineStart": 2, "lineEnd": 4 }),
            root,
        )
        .expect("read");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        // additionalProperties: false at schema, runtime ignores unknown keys.
        assert_eq!(v["content"].as_str().unwrap(), "p1\np2\np3\np4");
        assert_eq!(v["offset"], 1);
        assert_eq!(v["limit"], crate::models::DEFAULT_FILE_READ_LIMIT);
    }

    #[test]
    fn file_read_clamps_limit_above_ceiling() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let ceiling = crate::models::CEILING_FILE_READ_LIMIT as usize;
        let mut body = String::new();
        for i in 1..=ceiling + 20 {
            body.push_str(&format!("L{i}\n"));
        }
        fs::write(root.join("huge.txt"), &body).unwrap();
        let out = execute_file_read(&test_ctx(), &json!({ "path": "huge.txt", "limit": 99_999 }), root)
            .expect("clamped limit");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let lines: Vec<&str> = v["content"].as_str().unwrap().lines().collect();
        assert_eq!(lines.len(), ceiling);
        assert_eq!(v["limit"], ceiling as u64);
        assert_eq!(v["truncated"], true);
    }

    #[test]
    fn file_read_line_window_ignores_whole_file_max_bytes_gate() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        // Whole file > maxBytes, but the requested line window is tiny.
        let mut body = String::from("head\n");
        body.push_str(&"x".repeat(20_000));
        body.push_str("\ntail-a\ntail-b\n");
        fs::write(root.join("big.txt"), &body).unwrap();
        let out = execute_file_read(&test_ctx(), 
            &json!({
                "path": "big.txt",
                "offset": 1,
                "limit": 1,
                "maxBytes": 1000
            }),
            root,
        )
        .expect("line window should not reject on whole-file size");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["content"].as_str().unwrap(), "head");
        assert_eq!(v["limit"], 1);
        // Window is complete, but the file continues — caller should page with offset.
        assert_eq!(v["truncated"], true);
    }

    #[test]
    fn file_read_hard_caps_overlong_line_without_loading_it() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let mut body = "x".repeat(20_000);
        body.push_str("\ntail\n");
        fs::write(root.join("wide.txt"), &body).unwrap();
        let out = execute_file_read(&test_ctx(), &json!({ "path": "wide.txt" }), root).expect("read");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["truncated"], true);
        let content = v["content"].as_str().unwrap();
        assert!(content.len() < 20_000, "must not return the full line");
        assert!(
            content.len() <= FileToolLimits::default().line_max_bytes + 16,
            "line cap exceeded: {}",
            content.len()
        );
        let warning = v["warning"].as_str().unwrap();
        assert!(warning.contains("per-line cap"), "{warning}");
        assert!(!warning.contains("more follows"), "{warning}");
    }

    #[test]
    fn file_read_clamps_max_bytes_above_ceiling() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("ok.txt"), "hello\n").unwrap();
        let out = execute_file_read(&test_ctx(), &json!({ "path": "ok.txt", "maxBytes": 99_000_000 }), root)
            .expect("clamped maxBytes must still read small files");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["content"].as_str().unwrap().contains("hello"));
    }

    #[test]
    fn file_read_rejects_paths_array() {
        let tmp = tempfile::tempdir().expect("tmp");
        let err =
            execute_file_read(&test_ctx(), &json!({ "paths": [{ "path": "a.txt" }] }), tmp.path()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("path") && msg.contains("paths"), "{msg}");
    }

    #[test]
    fn file_read_missing_path_errors() {
        let tmp = tempfile::tempdir().expect("tmp");
        let err = execute_file_read(&test_ctx(), &json!({}), tmp.path()).unwrap_err();
        assert!(err.to_string().contains("path"));
    }

    #[test]
    fn repro_file_read_windows_unescaped_backslash_args_invalid_json_message() {
        use crate::tools::parse_tool_call_arguments;

        let raw = r#"{"path":"C:\project\pointer-app\src\tools\file\path.rs"}"#;
        assert!(serde_json::from_str::<serde_json::Value>(raw).is_err());
        let args = parse_tool_call_arguments(raw);
        assert!(args.is_null());
        let err = execute_file_read(&test_ctx(), &args, tempfile::tempdir().unwrap().path()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("不是合法 JSON") || msg.contains("正斜杠"),
            "{msg}"
        );
    }

    #[test]
    fn file_edit_flat_args_ok() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("z.txt"), "foo\n").unwrap();
        let out = execute_file_edit_payload(&test_ctx(), 
            &json!({
                "path": "z.txt",
                "oldString": "foo",
                "newString": "bar"
            }),
            root,
        )
        .expect("edit");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["success"], true);
        assert_eq!(v["replaced"], 1);
        assert!(v["path"].as_str().unwrap().contains("z.txt"));
        assert_eq!(
            fs::read_to_string(root.join("z.txt")).unwrap().trim(),
            "bar"
        );
    }

    /// Relative write/edit paths must stay under the conversation workspace even when that
    /// workspace is a nested tempfile (broader `temp_dir` is also a writable root).
    #[test]
    fn writable_relative_path_stays_under_workspace_not_home() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let got = resolve_writable_path(&test_ctx(), root, "z.txt").expect("relative");
        let want = root.canonicalize().expect("canon ws").join("z.txt");
        assert_eq!(got, want);
        let home = dirs::home_dir().expect("home");
        assert!(
            !got.starts_with(&home) || want.starts_with(&home),
            "must not redirect relative path to home: got={}",
            got.display()
        );
    }

    #[test]
    fn writable_path_roots_keeps_nested_temp_workspace_first() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ws = tmp.path().canonicalize().expect("canon");
        let roots = writable_path_roots(&host_ctx(tmp.path()), tmp.path()).expect("roots");
        assert_eq!(roots.first(), Some(&ws));
        let temp_root = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        assert!(
            roots.iter().any(|r| r == &temp_root),
            "broader temp_dir should still be listed"
        );
    }

    #[test]
    fn file_edit_accepts_trailing_slash_on_existing_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("z.txt"), "foo\n").unwrap();
        let mut abs = root
            .join("z.txt")
            .canonicalize()
            .expect("canonicalize")
            .to_str()
            .expect("utf8")
            .to_string();
        abs.push('/');
        let out = execute_file_edit_payload(&test_ctx(), 
            &json!({
                "path": abs,
                "oldString": "foo",
                "newString": "bar"
            }),
            root,
        )
        .expect("edit");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["success"], true);
        assert_eq!(
            fs::read_to_string(root.join("z.txt")).unwrap().trim(),
            "bar"
        );
    }

    #[test]
    fn file_edit_rejects_edits_array() {
        let tmp = tempfile::tempdir().expect("tmp");
        let err = execute_file_edit_payload(&test_ctx(), 
            &json!({
                "edits": [
                    { "path": "z.txt", "oldString": "foo", "newString": "bar" }
                ]
            }),
            tmp.path(),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("path") && msg.contains("edits"), "{msg}");
    }

    #[test]
    fn file_grep_path_searches_only_that_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("one.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
        fs::write(root.join("two.rs"), "fn alpha_dup() {}\n").unwrap();
        let args = json!({
            "pattern": "alpha",
            "path": "one.rs",
            "limit": 20,
        });
        let out = execute_file_grep_payload(&test_ctx(), &args, root).expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["singleFile"], true);
        let results = v["results"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        let p0 = results[0]["path"].as_str().unwrap();
        assert!(p0.ends_with("one.rs"), "expected absolute path, got {p0}");
    }

    #[test]
    fn file_grep_path_nested_file_single_file_scope() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(root.join("pkg").join("a.java"), "class A { void m() {} }\n").unwrap();
        fs::write(root.join("pkg").join("b.java"), "class A { void n() {} }\n").unwrap();
        let args = json!({
            "pattern": "class A",
            "path": "pkg/a.java",
            "limit": 20,
        });
        let out = execute_file_grep_payload(&test_ctx(), &args, root).expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["singleFile"], true);
        let results = v["results"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        let p0 = results[0]["path"].as_str().unwrap();
        assert!(
            p0.ends_with("a.java") && p0.contains("pkg"),
            "expected absolute path under pkg, got {p0}"
        );
    }

    #[test]
    fn file_grep_path_directory_scans_all_files_under() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(root.join("pkg").join("a.java"), "class A {}\n").unwrap();
        fs::write(root.join("pkg").join("b.java"), "class B {}\n").unwrap();
        let args = json!({
            "pattern": "class",
            "path": "pkg",
            "limit": 20,
        });
        let out = execute_file_grep_payload(&test_ctx(), &args, root).expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v.get("singleFile").is_none() || v["singleFile"] == false);
        let results = v["results"].as_array().unwrap();
        assert_eq!(results.len(), 2);
    }

    #[test]
    fn file_grep_missing_absolute_path_includes_sibling_hints() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("src-tauri")).unwrap();
        fs::write(root.join("src").join("main.rs"), "read_lints\n").unwrap();
        let _session = bind_user_tree(root);

        let abs_ui = root.join("ui");
        let args = json!({
            "pattern": "read_lints",
            "path": abs_ui.to_str().unwrap(),
            "limit": 20,
        });
        let err = execute_file_grep_payload(&test_ctx(), &args, root).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("可能的路径"),
            "expected path hints, got: {msg}"
        );
        assert!(msg.contains("src"), "expected src hint, got: {msg}");
    }

    #[test]
    fn file_grep_relative_missing_path_includes_hints() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::create_dir_all(root.join("src")).unwrap();
        let _session = bind_user_tree(root);
        let args = json!({"pattern": "foo", "path": "ui", "limit": 20});
        let err = execute_file_grep_payload(&test_ctx(), &args, root).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("可能的路径"), "{msg}");
        assert!(msg.contains("src"), "{msg}");
    }

    #[test]
    fn file_grep_subdir_parameter_rejected() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("x.txt"), "a\n").unwrap();
        let args = json!({
            "pattern": "a",
            "subdir": "x.txt",
        });
        let err = execute_file_grep_payload(&test_ctx(), &args, root).unwrap_err();
        assert!(err.to_string().contains("subdir"));
        let args_ok = json!({
            "pattern": "a",
            "path": "x.txt",
            "limit": 20,
        });
        execute_file_grep_payload(&test_ctx(), &args_ok, root).expect("grep with path");
    }

    #[test]
    fn file_grep_missing_path_rejected() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("x.txt"), "a\n").unwrap();
        let args = json!({"pattern": "a", "limit": 20});
        let err = execute_file_grep_payload(&test_ctx(), &args, root).unwrap_err();
        assert!(err.to_string().contains("缺少 path"), "{}", err);
    }

    #[test]
    fn file_grep_include_hidden() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        // create hidden file
        fs::create_dir(root.join(".hidden_dir")).unwrap();
        fs::write(root.join(".hidden_dir").join("file.txt"), "secret\n").unwrap();
        // by default, hidden files are skipped
        let args_default = json!({"pattern": "secret", "path": ".", "limit": 20});
        let out = execute_file_grep_payload(&test_ctx(), &args_default, root).expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 0, "hidden should be skipped by default");
        // includeHidden: true should find
        let args_include = json!({
            "pattern": "secret",
            "path": ".",
            "includeHidden": true,
            "limit": 20
        });
        let out2 = execute_file_grep_payload(&test_ctx(), &args_include, root).expect("grep");
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(v2["count"], 1, "includeHidden should include hidden");
    }

    #[test]
    fn file_grep_fixed_string() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("f.txt"), "x.y)\n").unwrap();
        // regex would treat '.' as any char and ')' as literal (needs escape). But with fixedString it's literal.
        let args = json!({"pattern": "x.y)", "path": "f.txt", "fixedString": true, "limit": 20});
        let out = execute_file_grep_payload(&test_ctx(), &args, root).expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 1, "fixedString should match literal");
    }

    #[test]
    fn file_grep_ignore_case() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("case.txt"), "Hello World\n").unwrap();
        // default case sensitive should not match lowercase
        let args_sensitive = json!({"pattern": "hello", "path": "case.txt", "limit": 20});
        let out1 = execute_file_grep_payload(&test_ctx(), &args_sensitive, root).expect("grep");
        let v1: serde_json::Value = serde_json::from_str(&out1).unwrap();
        assert_eq!(
            v1["count"], 0,
            "case sensitive should not match lowercase pattern if text is uppercase"
        );
        // ignoreCase: true should match
        let args_ignore =
            json!({"pattern": "hello", "path": "case.txt", "ignoreCase": true, "limit": 20});
        let out2 = execute_file_grep_payload(&test_ctx(), &args_ignore, root).expect("grep");
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(v2["count"], 1, "ignoreCase should match");
    }

    #[test]
    fn file_grep_file_types() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("a.rs"), "rust\n").unwrap();
        fs::write(root.join("a.py"), "python\n").unwrap();
        // fileTypes ["rust"] should only scan .rs files and not .py
        let args =
            json!({"pattern": "rust|python", "path": ".", "fileTypes": ["rust"], "limit": 20});
        let out = execute_file_grep_payload(&test_ctx(), &args, root).expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let results = v["results"].as_array().unwrap();
        // should only have one result from a.rs
        assert_eq!(results.len(), 1, "fileTypes should restrict to .rs");
        let path = results[0]["path"].as_str().unwrap();
        assert!(path.ends_with("a.rs"), "expected a.rs, got {}", path);
    }

    #[test]
    fn file_grep_file_types_rs_alias() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("a.rs"), "rust\n").unwrap();
        fs::write(root.join("a.py"), "python\n").unwrap();
        let args = json!({"pattern": "rust|python", "path": ".", "fileTypes": ["rs"], "limit": 20});
        let out = execute_file_grep_payload(&test_ctx(), &args, root).expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let results = v["results"].as_array().unwrap();
        assert_eq!(
            results.len(),
            1,
            "fileTypes rs alias should restrict to .rs"
        );
        assert!(results[0]["path"].as_str().unwrap().ends_with("a.rs"));
    }

    #[test]
    fn file_grep_file_types_yaml_and_cpp_aliases() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("cfg.yml"), "key: val\n").unwrap();
        fs::write(root.join("main.cpp"), "int main() {}\n").unwrap();
        fs::write(root.join("readme.md"), "key: val\n").unwrap();

        let args_yaml = json!({"pattern": "key:", "path": ".", "fileTypes": ["yml"], "limit": 20});
        let out_yaml = execute_file_grep_payload(&test_ctx(), &args_yaml, root).expect("grep yaml");
        let v_yaml: serde_json::Value = serde_json::from_str(&out_yaml).unwrap();
        assert_eq!(v_yaml["count"], 1);
        assert!(v_yaml["results"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("cfg.yml"));

        let args_cpp = json!({"pattern": "main", "path": ".", "fileTypes": ["c++"], "limit": 20});
        let out_cpp = execute_file_grep_payload(&test_ctx(), &args_cpp, root).expect("grep cpp");
        let v_cpp: serde_json::Value = serde_json::from_str(&out_cpp).unwrap();
        assert_eq!(v_cpp["count"], 1);
        assert!(v_cpp["results"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("main.cpp"));
    }

    #[test]
    fn file_grep_include_exclude_globs() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("test")).unwrap();
        fs::write(root.join("src").join("lib.rs"), "code\n").unwrap();
        fs::write(root.join("test").join("test.rs"), "code\n").unwrap();
        // include glob: src/**/*
        let args_inc = json!({
            "pattern": "code",
            "path": ".",
            "includeGlobs": ["src/**/*"],
            "limit": 20
        });
        let out1 = execute_file_grep_payload(&test_ctx(), &args_inc, root).expect("grep");
        let v1: serde_json::Value = serde_json::from_str(&out1).unwrap();
        assert_eq!(v1["count"], 1, "includeGlobs should filter");
        // exclude glob: test/**/*
        let args_exc = json!({
            "pattern": "code",
            "path": ".",
            "excludeGlobs": ["test/**/*"],
            "limit": 20
        });
        let out2 = execute_file_grep_payload(&test_ctx(), &args_exc, root).expect("grep");
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(v2["count"], 1, "excludeGlobs should filter");
    }

    #[test]
    fn file_grep_clips_overlong_match_line() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let mut line = String::from("NEEDLE");
        line.push_str(&"x".repeat(8_000));
        line.push('\n');
        fs::write(root.join("wide.txt"), &line).unwrap();
        let out = execute_file_grep_payload(&test_ctx(), 
            &json!({
                "pattern": "NEEDLE",
                "path": "wide.txt",
                "contextLines": 0,
                "limit": 20
            }),
            root,
        )
        .expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let hit = &v["results"].as_array().unwrap()[0];
        let match_line = hit["matchLine"].as_str().unwrap();
        assert!(
            match_line.len() <= FileToolLimits::default().line_max_bytes + 8,
            "matchLine too long: {}",
            match_line.len()
        );
        assert!(match_line.contains("NEEDLE"));
    }

    #[test]
    fn file_grep_stops_at_hard_output_byte_cap() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let mut body = String::new();
        for i in 0..120 {
            body.push_str(&format!("HIT{i} {}\n", "y".repeat(2_000)));
        }
        fs::write(root.join("many.txt"), &body).unwrap();
        let out = execute_file_grep_payload_with(&test_ctx(), 
            &json!({
                "pattern": "HIT",
                "path": "many.txt",
                "contextLines": 0,
                "limit": 200
            }),
            root,
            &FileToolLimits {
                read_max_bytes: 64 * 1024,
                line_max_bytes: 1024,
                grep_max_results: 200,
                read_max_lines: crate::models::CEILING_FILE_READ_LIMIT as usize,
            },
        )
        .expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["truncatedByOutputBytes"], true);
        let count = v["count"].as_u64().unwrap();
        assert!(count < 120, "expected output-byte cap, got {count} hits");
        assert!(count > 0, "should still return some hits");
    }

    #[test]
    fn file_grep_reports_skipped_oversized_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let mut huge = String::from("UNIQUE_TOKEN ");
        huge.push_str(&"z".repeat(super::MAX_GREP_FILE_BYTES + 64));
        fs::write(root.join("huge.txt"), &huge).unwrap();
        let out = execute_file_grep_payload(&test_ctx(), 
            &json!({
                "pattern": "UNIQUE_TOKEN",
                "path": "huge.txt",
                "limit": 20
            }),
            root,
        )
        .expect("grep");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 0);
        assert_eq!(v["skippedLargeFileCount"], 1);
        assert!(v["warning"].as_str().unwrap().contains("skipped"));
    }

    #[test]
    fn resolve_rejects_parent_escape() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let err = resolve_within_workspace_root(&test_ctx(), root, "../outside").unwrap_err();
        assert!(err.to_string().contains("工作区") || err.to_string().contains("越出"));
    }

    #[test]
    fn resolve_accepts_absolute_path_under_workspace_for_new_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let abs = root.join("nested").join("new.txt");
        let got = resolve_within_workspace_root(&test_ctx(), root, abs.to_str().unwrap()).unwrap();
        let root_c = root.canonicalize().unwrap();
        assert!(got.starts_with(&root_c));
        assert!(got.ends_with("new.txt"));
    }

    #[test]
    fn resolve_accepts_absolute_path_under_workspace_existing_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let p = root.join("z.txt");
        fs::write(&p, "z").unwrap();
        let abs = p.canonicalize().unwrap();
        let got = resolve_within_workspace_root(&test_ctx(), root, abs.to_str().unwrap()).unwrap();
        assert_eq!(got, abs);
    }

    #[test]
    fn resolve_rejects_absolute_path_outside_workspace() {
        let ws = tempfile::tempdir().expect("tmp");
        let other = tempfile::tempdir().expect("tmp");
        let f = other.path().join("x.txt");
        fs::write(&f, "x").unwrap();
        let abs = f.canonicalize().unwrap();
        let err = resolve_within_workspace_root(&host_ctx(ws.path()), ws.path(), abs.to_str().unwrap()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("工作区") || msg.contains("不在"),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn writable_path_accepts_absolute_under_temp() {
        let ws = tempfile::tempdir().expect("tmp");
        let temp = std::env::temp_dir();
        let dir = temp.join(format!("pointer-writable-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.txt");
        fs::write(&target, "").unwrap();
        let got = resolve_writable_path(&host_ctx(ws.path()), ws.path(), target.to_str().unwrap()).expect("temp write");
        assert_eq!(got.canonicalize().unwrap(), target.canonicalize().unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writable_path_accepts_tilde_home_file() {
        // Injected home: `~` and the allowed home root both come from the
        // argument, so no process env (and no shared lock) is involved.
        let ws = tempfile::tempdir().expect("tmp");
        let home = tempfile::tempdir().expect("home");
        let dir = home.path().join(".pointer-writable-test");
        fs::create_dir_all(&dir).unwrap();
        // `note.txt` does not exist yet, so canonicalize the dir it lives in.
        let target = dir
            .canonicalize()
            .unwrap_or_else(|_| dir.clone())
            .join("note.txt");
        let got = super::path::resolve_writable_path_at(
            &host_ctx(ws.path()),
            ws.path(),
            "~/.pointer-writable-test/note.txt",
            Some(home.path()),
        )
        .expect("home tilde write");
        assert_eq!(got, target);
    }

    #[test]
    fn writable_path_rejects_system_path_outside_roots() {
        let ws = tempfile::tempdir().expect("tmp");
        #[cfg(unix)]
        let outside = "/etc/hosts";
        #[cfg(windows)]
        let outside = "C:\\Windows\\System32\\drivers\\etc\\hosts";
        let err = resolve_writable_path(&host_ctx(ws.path()), ws.path(), outside).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("写入") || msg.contains("允许"),
            "unexpected message: {msg}"
        );
    }

    #[test]
    fn accessible_path_expands_tilde_home() {
        // Injected home (see `writable_path_accepts_tilde_home_file`).
        let ws = tempfile::tempdir().expect("tmp");
        let home = tempfile::tempdir().expect("home");
        let got = super::path::resolve_accessible_path_at(&host_ctx(ws.path()), ws.path(), "~", Some(home.path()))
            .expect("tilde");
        let want = home
            .path()
            .canonicalize()
            .unwrap_or_else(|_| home.path().to_path_buf());
        assert_eq!(got, want);
    }

    #[test]
    fn accessible_path_absolute_outside_workspace() {
        let ws = tempfile::tempdir().expect("tmp");
        let other = tempfile::tempdir().expect("tmp");
        let f = other.path().join("out.txt");
        fs::write(&f, "x").unwrap();
        let abs = f.canonicalize().unwrap();
        let got = resolve_accessible_path(&host_ctx(ws.path()), ws.path(), abs.to_str().unwrap()).unwrap();
        assert_eq!(got, abs);
    }

    #[test]
    fn file_list_non_recursive() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("sub").join("a.txt"), "1").unwrap();
        fs::write(root.join("b.txt"), "2").unwrap();
        let args = json!({"path": ".", "recursive": false, "entryType": "all"});
        let out = execute_file_list_payload(&test_ctx(), &args, root).expect("list");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let paths: Vec<&str> = v["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap())
            .collect();
        assert!(paths.iter().any(|p| p.ends_with("b.txt")));
        assert!(paths
            .iter()
            .any(|p| p.ends_with("sub") && !p.ends_with("sub\\a.txt")));
    }

    #[test]
    fn resolve_allows_nested_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let sub = root.join("a").join("b");
        fs::create_dir_all(&sub).unwrap();
        let f = sub.join("x.txt");
        let mut file = fs::File::create(&f).unwrap();
        writeln!(file, "hi").unwrap();

        let got = resolve_within_workspace_root(&test_ctx(), root, "a/b/x.txt").unwrap();
        assert_eq!(got, f.canonicalize().unwrap());
    }

    #[test]
    fn text_replace_lf_snippet_matches_crlf_file() {
        let text = "line1\r\nline2\r\n";
        let out = try_unique_text_replace(text, "line1\nline2", "A\nB").unwrap();
        assert_eq!(out, "A\r\nB\r\n");
    }

    #[test]
    fn text_replace_exact_lf_file() {
        let text = "line1\nline2\n";
        let out = try_unique_text_replace(text, "line1\nline2", "X\nY").unwrap();
        assert_eq!(out, "X\nY\n");
    }

    #[test]
    fn text_replace_crlf_snippet_matches_lf_file() {
        let text = "line1\nline2\n";
        let out = try_unique_text_replace(text, "line1\r\nline2", "P\r\nQ").unwrap();
        assert_eq!(out, "P\nQ\n");
    }

    #[test]
    fn text_replace_lf_snippet_matches_cr_only_file() {
        let text = "line1\rline2\r";
        let out = try_unique_text_replace(text, "line1\nline2", "A\nB").unwrap();
        assert_eq!(out, "A\nB\n");
    }

    #[test]
    fn file_glob_default_entry_type_matches_only_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("only.txt"), "x").unwrap();
        fs::create_dir_all(root.join("empty_dir")).unwrap();
        let args = json!({
            "pattern": "**/*",
            "limit": 50
        });
        let out = execute_file_glob_payload(&test_ctx(), &args, root).expect("glob");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["entryType"], "file");
        let matches: Vec<&str> = v["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap())
            .collect();
        assert_eq!(matches.len(), 1);
        assert!(matches[0].ends_with("only.txt"));
    }

    #[test]
    fn file_glob_entry_type_dir_finds_dot_git_with_include_hidden() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let git_dir = root.join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let args = json!({
            "pattern": "**/.git",
            "entryType": "dir",
            "includeHidden": true,
            "limit": 20
        });
        let out = execute_file_glob_payload(&test_ctx(), &args, root).expect("glob");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["entryType"], "dir");
        assert_eq!(v["includeHidden"], true);
        let matches: Vec<&str> = v["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap())
            .collect();
        assert!(
            matches
                .iter()
                .any(|p| p.replace('\\', "/").ends_with("/.git")),
            "expected a .git directory in matches: {matches:?}"
        );
    }

    #[test]
    fn file_glob_skips_under_hidden_dir_without_include_hidden() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let nested = root.join(".hidden").join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("leaf.txt"), "y").unwrap();
        let args = json!({
            "pattern": "**/leaf.txt",
            "limit": 20
        });
        let out = execute_file_glob_payload(&test_ctx(), &args, root).expect("glob");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 0);

        let args_inc = json!({
            "pattern": "**/leaf.txt",
            "includeHidden": true,
            "limit": 20
        });
        let out2 = execute_file_glob_payload(&test_ctx(), &args_inc, root).expect("glob");
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(v2["count"], 1);
    }

    #[test]
    fn file_glob_dot_pointer_from_parent_needs_include_hidden() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let skill = root.join(".pointer").join("skills").join("demo");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "body").unwrap();
        let args = json!({
            "pattern": ".pointer/skills/demo/**/*.md",
            "limit": 20
        });
        let out = execute_file_glob_payload(&test_ctx(), &args, root).expect("glob");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 0);

        let args_inc = json!({
            "pattern": ".pointer/skills/demo/**/*.md",
            "includeHidden": true,
            "limit": 20
        });
        let out2 = execute_file_glob_payload(&test_ctx(), &args_inc, root).expect("glob");
        let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(v2["count"], 1, "matches={}", v2["matches"]);
    }

    #[test]
    fn file_glob_absolute_pattern_ignores_wrong_base_and_finds_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let skill = root
            .join(".pointer")
            .join("skills")
            .join("demo-reimburse-submit");
        fs::create_dir_all(&skill).unwrap();
        fs::write(skill.join("SKILL.md"), "body").unwrap();
        let abs_pattern = format!("{}/**/*.md", skill.display()).replace('\\', "/");
        let args = json!({
            "pattern": abs_pattern,
            "base": root.display().to_string(),
            "limit": 20
        });
        let out = execute_file_glob_payload(&test_ctx(), &args, root).expect("glob");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 1, "matches={}", v["matches"]);
        assert_eq!(v["pattern"], "**/*.md");
    }

    #[test]
    fn file_glob_rejects_invalid_entry_type() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        fs::write(root.join("z.txt"), "z").unwrap();
        let args = json!({
            "pattern": "*.txt",
            "entryType": "bogus",
            "limit": 10
        });
        let err = execute_file_glob_payload(&test_ctx(), &args, root).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("entryType") || msg.contains("无效"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn file_write_accepts_string_content() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let args = json!({
            "path": "out.txt",
            "content": "hello\n"
        });
        execute_file_write_payload(&test_ctx(), &args, root).expect("write");
        assert_eq!(fs::read_to_string(root.join("out.txt")).unwrap(), "hello\n");
    }

    /// 工具结果必须带工作区相对路径：会话里存的 `workspaceRoot` 是契约形态
    /// （`~/...`），浏览器没法把它和工具结果的绝对路径对齐，UI 只能靠后端给。
    #[test]
    fn write_result_reports_workspace_relative_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let args = json!({
            "path": "cases/1/plan.json",
            "content": "{}"
        });
        let out = execute_file_write_payload(&test_ctx(), &args, root).expect("write");
        let parsed: serde_json::Value = serde_json::from_str(&out).expect("json");
        assert_eq!(
            parsed.get("relPath").and_then(|v| v.as_str()),
            Some("cases/1/plan.json")
        );
        // 绝对路径仍然保留（模型要用）。
        assert!(parsed.get("path").and_then(|v| v.as_str()).is_some());
    }

    /// 工作区外的路径没有相对形态，`relPath` 必须是 null（UI 回退到原路径）。
    #[test]
    fn write_result_omits_rel_path_outside_workspace() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let outside_file = outside.path().join("escape.txt");
        let args = json!({
            "path": outside_file.to_string_lossy(),
            "content": "x"
        });
        let out = execute_file_write_payload(&test_ctx(), &args, root);
        if let Ok(text) = out {
            let parsed: serde_json::Value = serde_json::from_str(&text).expect("json");
            assert!(
                parsed.get("relPath").map(|v| v.is_null()).unwrap_or(true),
                "relPath must be null outside the workspace: {parsed}"
            );
        }
    }

    #[test]
    fn file_write_reports_line_stats_for_new_file() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let args = json!({
            "path": "out.txt",
            "content": "hello\nworld\n"
        });
        let raw = execute_file_write_payload(&test_ctx(), &args, root).expect("write");
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("json");
        assert_eq!(parsed["success"], true);
        assert_eq!(parsed["created"], true);
        assert_eq!(parsed["stats"]["adds"], 2);
        assert_eq!(parsed["stats"]["dels"], 0);
    }

    #[test]
    fn file_write_accepts_object_content_as_pretty_json() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path();
        let _session = bind_user_tree(root);
        let args = json!({
            "path": "package.json",
            "content": {
                "name": "llm-chat",
                "private": true,
                "version": "0.1.0"
            }
        });
        execute_file_write_payload(&test_ctx(), &args, root).expect("write");
        let written: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("package.json")).unwrap()).unwrap();
        assert_eq!(written["name"], "llm-chat");
        assert_eq!(written["private"], true);
    }
}
