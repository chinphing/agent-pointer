//! Parse `.env` files and apply variables to **terminal child processes**.
//!
//! Non-`PATH` keys from `.env` override inherited values for the child only (host unchanged).
//! `PATH` is **prepended** ahead of the inherited process `PATH` (Windows `;`, Unix `:`).

use anyhow::{anyhow, Result};
use log::{info, warn};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Parse a dotenv file into key/value pairs. Later duplicate keys in the same file win.
pub fn parse_dotenv_bytes(content: &[u8]) -> HashMap<String, String> {
    let content = strip_utf8_bom(content);
    let text = String::from_utf8_lossy(content);
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some((key, value)) = parse_dotenv_line(line) else {
            continue;
        };
        out.insert(key, value);
    }
    out
}

/// 读一个 `.env` 文件。
///
/// `env` 由调用方显式给出：终端子进程的 `.env` 可能落在会话（guest）侧，宿主
/// `std::fs` 看不到。没有环境（启动早期 / 单测）才按宿主读。
fn read_env_file(env: Option<&dyn crate::env::Environment>, path: &Path) -> Result<Vec<u8>> {
    match env {
        Some(env) => env.read_file(path),
        None => std::fs::read(path).map_err(|e| anyhow!("读取失败: {}: {e}", path.display())),
    }
}

/// Load one or more `.env` files (in order) into a merged map for child processes.
pub fn merged_env_from_files(
    env: Option<&dyn crate::env::Environment>,
    env_files: &[PathBuf],
) -> HashMap<String, String> {
    let mut merged: HashMap<String, String> = HashMap::new();
    for path in env_files {
        match read_env_file(env, path) {
            Ok(bytes) => {
                for (k, v) in parse_dotenv_bytes(&bytes) {
                    let applied = env_value_for_child(&k, &v);
                    merged.insert(k, applied);
                }
            }
            Err(e) => {
                warn!("dotenv: failed to read {}: {e}", path.display());
            }
        }
    }
    merged
}

/// Full child environment for the `terminal` tool: Pointer process env + `.env` overlays
/// + session vars + settings `terminalEnvOverrides` (overrides win last).
///
/// Platform API keys and other sensitive variables are stripped so Skill scripts cannot
/// read them via `printenv`.
///
/// `uid = None` 与旧行为一致；调用方拿到会话用户时应改用
/// [`build_terminal_child_environment_for`]。
pub fn build_terminal_child_environment(
    env: Option<&dyn crate::env::Environment>,
    env_files: &[PathBuf],
) -> HashMap<String, String> {
    build_terminal_child_environment_for(env, env_files, None)
}

/// [`build_terminal_child_environment`] 加上指定用户的运行时覆盖。
///
/// 终端工具可能跑在阻塞线程池里（thread-local 会话用户为空），所以 uid 由分发点
/// 显式传入，这里不再解析身份。
pub fn build_terminal_child_environment_for(
    session: Option<&dyn crate::env::Environment>,
    env_files: &[PathBuf],
    uid: Option<&str>,
) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars()
        .filter(|(k, _)| !is_sensitive_env_key(k))
        .collect();
    for path in env_files {
        match read_env_file(session, path) {
            Ok(bytes) => {
                info!("dotenv: loaded {}", path.display());
                for (k, v) in parse_dotenv_bytes(&bytes) {
                    if is_sensitive_env_key(&k) {
                        warn!(
                            "dotenv: skipping sensitive key from {}: {k}",
                            path.display()
                        );
                        continue;
                    }
                    let applied = env_value_for_child(&k, &v);
                    env.insert(k, applied);
                }
            }
            Err(e) => {
                warn!("dotenv: failed to read {}: {e}", path.display());
            }
        }
    }
    #[cfg(windows)]
    crate::windows_shell_encoding::apply_windows_utf8_child_env(&mut env);
    crate::session_user_env::apply_session_user_id(&mut env);
    crate::session_work_dir_env::apply_session_work_dir(&mut env);
    crate::access_host_env::apply_access_host(&mut env);
    match session {
        Some(io) => {
            crate::storage::apply_data_dir_env(Some(io), &mut env);
            crate::skills::external::apply_skill_dir_env(&mut env, io);
            crate::skills::external::apply_python_cache_env(&mut env, io);
        }
        None => {
            // 没有会话环境（启动早期 / 单测）：这些 overlay 按宿主口径算。
            let io = crate::env::process_io();
            crate::storage::apply_data_dir_env(None, &mut env);
            crate::skills::external::apply_skill_dir_env(&mut env, io.as_ref());
            crate::skills::external::apply_python_cache_env(&mut env, io.as_ref());
        }
    }
    apply_terminal_env_overrides(&mut env, uid);
    // After overrides: Dock-launched hosts often have LANG=C; PTY `ls` then prints `?`.
    #[cfg(unix)]
    crate::unix_locale::apply_unix_utf8_child_env(&mut env);
    env
}

/// Pointer-owned env overlays for **non-Local** `terminal` / console (`docker exec -e`).
///
/// Unlike [`build_terminal_child_environment_for`] (full child env for host spawn),
/// sandbox exec merges `-e` into the container — copying the host process env would
/// overwrite guest `PATH` / `HOME`. Only session keys + `terminalEnvOverrides` (+
/// non-`PATH` keys from optional `.env` files) are returned.
///
/// `PATH` from `.env` / host-merged override values is never copied. An explicit
/// `terminalEnvOverrides.PATH` is re-applied as a **literal** guest value (no host
/// `PATH` merge), matching Local override intent without polluting the container.
///
/// `uid` selects the per-user runtime overlay (same as
/// [`build_terminal_child_environment_for`]). When thread-local `SESSION_USER_ID`
/// is empty but `uid` is set, `uid` is filled in so overrides still have a base.
///
/// Callers must bind the session environment (`EnvironmentGuard`) and
/// `SESSION_USER_ID` / `WORKING_DIR` thread-locals first — same as Local — so
/// `DATA_DIR` / `SKILL_*` resolve to guest paths instead of host fallbacks.
pub fn sandbox_terminal_env_overlays(
    env: Option<&dyn crate::env::Environment>,
    env_files: &[PathBuf],
    uid: Option<&str>,
) -> std::collections::BTreeMap<String, String> {
    let full = build_terminal_child_environment_for(env, env_files, uid);
    let mut keep: HashSet<String> = [
        "SESSION_USER_ID",
        "WORKING_DIR",
        "POINTER_ACCESS_HOST",
        "DATA_DIR",
        "SKILL_DIR",
        "SKILL_USER_DIR",
        "PYTHONPYCACHEPREFIX",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let settings = crate::platform_config::effective_settings_global_for(uid);
    for key in settings.terminal_env_overrides.keys() {
        // Host-merged PATH must not enter docker `-e`; literal PATH is applied below.
        if !key.eq_ignore_ascii_case("PATH") {
            keep.insert(key.clone());
        }
    }
    for path in env_files {
        if let Ok(bytes) = read_env_file(env, path) {
            for (k, _) in parse_dotenv_bytes(&bytes) {
                if !k.eq_ignore_ascii_case("PATH") {
                    keep.insert(k);
                }
            }
        }
    }
    let mut out: std::collections::BTreeMap<String, String> = full
        .into_iter()
        .filter(|(k, _)| keep.contains(k) && !k.eq_ignore_ascii_case("PATH"))
        .collect();
    if let Some((key, value)) = settings
        .terminal_env_overrides
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
    {
        let key = key.trim();
        let value = value.trim();
        if !key.is_empty() && is_valid_env_key(key) && !value.is_empty() {
            out.insert(key.to_string(), value.to_string());
        }
    }
    if let Some(uid) = uid.map(str::trim).filter(|s| !s.is_empty()) {
        out.entry("SESSION_USER_ID".into())
            .or_insert_with(|| uid.to_string());
    }
    if !out.is_empty() {
        info!(
            "sandbox_terminal_env_overlays: {} key(s) for non-Local terminal",
            out.len()
        );
    }
    out
}

/// 读取并校验某个用户设置里的 `terminalEnvOverrides`。
///
/// `terminal` 子进程与 server 插件 hook 共用同一套键校验 / 敏感键过滤规则；
/// 调用方决定这些覆盖在最终环境里的顺序（hook 里 `POINTER_*` 仍由宿主强制写入）。
pub fn terminal_env_overrides_for(uid: Option<&str>) -> Vec<(String, String)> {
    let settings = crate::platform_config::effective_settings_global_for(uid);
    let overrides = settings.terminal_env_overrides;
    if overrides.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(overrides.len());
    for (k, v) in overrides {
        let key = k.trim();
        if key.is_empty() || !is_valid_env_key(key) {
            warn!("terminalEnvOverrides: skipping invalid key {k:?}");
            continue;
        }
        if is_sensitive_env_key(key) {
            warn!("terminalEnvOverrides: skipping sensitive key {key}");
            continue;
        }
        let applied_value = env_value_for_child(key, v.trim());
        out.push((key.to_string(), applied_value));
    }
    out
}

/// Apply settings `terminalEnvOverrides` last (after process, `.env`, and session vars).
/// Independent of debug menus: closing debug keeps injection; values stay session-memory only.
fn apply_terminal_env_overrides(env: &mut HashMap<String, String>, uid: Option<&str>) {
    let overrides = terminal_env_overrides_for(uid);
    let applied = overrides.len();
    for (key, value) in overrides {
        env.insert(key, value);
    }
    if applied > 0 {
        info!("terminalEnvOverrides: applied {applied} key(s) to terminal child env");
    }
}

/// Keys withheld from terminal child processes (substring match, case-insensitive).
pub fn is_sensitive_env_key(key: &str) -> bool {
    const MARKERS: &[&str] = &[
        "API_KEY",
        "APIKEY",
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PRIVATE_KEY",
        "ACCESS_KEY",
        "DASHSCOPE",
        "OPENAI",
        "ANTHROPIC",
    ];
    let upper = key.trim().to_ascii_uppercase();
    MARKERS.iter().any(|m| upper.contains(m))
}

/// Load one or more `.env` files (in order) and apply them to a child `Command`.
pub fn apply_supplemental_env_files(
    env: Option<&dyn crate::env::Environment>,
    cmd: &mut Command,
    env_files: &[PathBuf],
) -> Vec<String> {
    apply_supplemental_env_files_for(env, cmd, env_files, None)
}

/// [`apply_supplemental_env_files`] 加上指定用户的运行时覆盖（uid 由调用方显式传入）。
pub fn apply_supplemental_env_files_for(
    env: Option<&dyn crate::env::Environment>,
    cmd: &mut Command,
    env_files: &[PathBuf],
    uid: Option<&str>,
) -> Vec<String> {
    let child_env = build_terminal_child_environment_for(env, env_files, uid);
    let loaded: Vec<String> = env_files
        .iter()
        .filter(|p| p.is_file())
        .map(|p| p.display().to_string())
        .collect();
    cmd.env_clear();
    cmd.envs(child_env);
    loaded
}

/// Resolve the value to set on a child process for one `.env` entry.
pub fn env_value_for_child(key: &str, value: &str) -> String {
    if key.eq_ignore_ascii_case("PATH") {
        return env_value_for_child_with(key, value, &inherited_process_path());
    }
    value.to_string()
}

/// Pure core of [`env_value_for_child`].
///
/// `inherited` stands in for the process `PATH`, so tests can cover PATH
/// expansion/merging without mutating the global environment.
fn env_value_for_child_with(key: &str, value: &str, inherited: &str) -> String {
    if key.eq_ignore_ascii_case("PATH") {
        let expanded = expand_path_value_placeholders(value, inherited);
        let merged = crate::shell_env::merge_path_entries(inherited, &expanded);
        return crate::shell_env::demote_windows_app_execution_aliases(&merged);
    }
    value.to_string()
}

fn inherited_process_path() -> String {
    std::env::var("PATH")
        .or_else(|_| std::env::var("Path"))
        .unwrap_or_default()
}

fn expand_path_value_placeholders(value: &str, inherited_path: &str) -> String {
    let mut out = value.replace("$PATH", inherited_path);
    for pattern in ["%PATH%", "%Path%", "%path%", "%PATH", "%Path", "%path"] {
        if out.contains(pattern) {
            out = out.replace(pattern, inherited_path);
        }
    }
    out
}

fn strip_utf8_bom(content: &[u8]) -> &[u8] {
    content.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(content)
}

/// 调用方是否已经带着一个会话环境。
///
/// 显式收环境参数：`default_user_env_file` 的调用方（终端工具）已经拿到 `ctx.io()`，
/// 不再回头读线程绑定。`env` 为空时才按工具上下文所属会话查已建好的环境。
fn session_env_present(env: Option<&dyn crate::env::Environment>) -> bool {
    if env.is_some() {
        return true;
    }
    crate::tools::context::current_tool_context()
        .and_then(|ctx| crate::env::session_env::env_for_conversation(ctx.conversation_id()))
        .is_some()
}

fn session_pointer_env_file(
    env: Option<&dyn crate::env::Environment>,
) -> Option<PathBuf> {
    let env = env?;
    if env.path_map().is_host_passthrough() {
        log::warn!("dotenv: session env refused for .env");
        return None;
    }
    let guest = env.home_root().join(".pointer").join(".env");
    if guest.as_os_str().is_empty() {
        return None;
    }
    if env.metadata(&guest).map(|m| m.is_file).unwrap_or(false) {
        log::info!("dotenv: using session .pointer/.env");
        Some(guest)
    } else {
        None
    }
}

/// Default user env file.
///
/// A bound session uses `~/.pointer/.env` inside that session.
/// Without a session, the process-level app data `.env` remains.
pub fn default_user_env_file(env: Option<&dyn crate::env::Environment>) -> Option<PathBuf> {
    if let Some(path) = session_pointer_env_file(env) {
        return Some(path);
    }
    if session_env_present(env) {
        log::info!("dotenv: session .pointer/.env not present");
        return None;
    }
    match crate::storage::user_env_file_path() {
        Ok(path) if path.is_file() => Some(path),
        Ok(_) => None,
        Err(e) => {
            warn!("dotenv: app data dir unavailable for default .env: {e}");
            None
        }
    }
}

/// Resolve env file paths from tool args (`envFiles` string or array of strings).
pub fn parse_env_file_args(args: &serde_json::Value) -> Vec<String> {
    let Some(value) = args.get("envFiles") else {
        return vec![];
    };
    match value {
        serde_json::Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                vec![]
            } else {
                vec![s.to_string()]
            }
        }
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|item| item.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => vec![],
    }
}

/// Resolve a user-supplied env file path against `cwd` (or workspace root fallback).
pub fn resolve_env_file_path(
    raw: &str,
    cwd: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(anyhow!("env file path is empty"));
    }
    let path = Path::new(raw);
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        let base = cwd
            .or(workspace_root)
            .ok_or_else(|| anyhow!("cannot resolve relative env file path (no cwd): {raw}"))?;
        base.join(path)
    };
    if !full.is_file() {
        return Err(anyhow!("env file not found: {raw}"));
    }
    Ok(full.canonicalize().unwrap_or(full))
}

fn parse_dotenv_line(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let line = line.strip_prefix("export ").unwrap_or(line).trim();
    let (key_part, value_part) = split_key_value(line)?;
    let key = key_part.trim();
    if key.is_empty() || !is_valid_env_key(key) {
        return None;
    }
    let value = parse_dotenv_value(value_part.trim());
    Some((key.to_string(), value))
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    for (i, ch) in line.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '=' if !in_single && !in_double => {
                return Some((&line[..i], &line[i + 1..]));
            }
            _ => {}
        }
    }
    None
}

fn parse_dotenv_value(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if (raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2)
        || (raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2)
    {
        return unescape_quoted(&raw[1..raw.len() - 1], raw.starts_with('"'));
    }
    raw.to_string()
}

fn unescape_quoted(inner: &str, double: bool) -> String {
    if !double {
        return inner.to_string();
    }
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::isolate_app_data_dir;
    use std::sync::{Mutex, MutexGuard};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Module env lock + shared PATH lock + process-global settings lock so
    /// `build_terminal_child_environment` tests (which mutate terminalEnvOverrides
    /// via `replace_global_user_settings_for_test` and mutate process env) cannot
    /// race with `token_lookup`, `terminal_elevated`, or other tests that read
    /// the same globals.
    /// Fields are never read: the guards exist only to hold the three locks
    /// (drop order = declaration order), so they are underscore-prefixed.
    struct EnvTestGuard {
        _path: MutexGuard<'static, ()>,
        _env: MutexGuard<'static, ()>,
        _settings: MutexGuard<'static, ()>,
    }

    fn env_test_guard() -> EnvTestGuard {
        EnvTestGuard {
            _path: crate::test_support::path_env_lock(),
            _env: ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()),
            _settings: crate::platform_config::settings_test_lock(),
        }
    }

    #[test]
    fn parse_basic_and_export() {
        let content = b"# comment\nFOO=bar\nexport BAZ=qux\nEMPTY=\n";
        let m = parse_dotenv_bytes(content);
        assert_eq!(m.get("FOO").map(|s| s.as_str()), Some("bar"));
        assert_eq!(m.get("BAZ").map(|s| s.as_str()), Some("qux"));
        assert_eq!(m.get("EMPTY").map(|s| s.as_str()), Some(""));
        assert!(!m.contains_key("# comment"));
    }

    #[test]
    fn parse_quoted_values() {
        let content = b"DOUBLE=\"hello world\"\nSINGLE='a=b'\nESC=\"line\\n2\"\n";
        let m = parse_dotenv_bytes(content);
        assert_eq!(m.get("DOUBLE").map(|s| s.as_str()), Some("hello world"));
        assert_eq!(m.get("SINGLE").map(|s| s.as_str()), Some("a=b"));
        assert_eq!(m.get("ESC").map(|s| s.as_str()), Some("line\n2"));
    }

    #[test]
    fn dotenv_overrides_non_path_for_child() {
        let _guard = env_test_guard();
        let key = "POINTER_DOTENV_TEST_ONLY";
        std::env::set_var(key, "from_process");
        assert_eq!(
            env_value_for_child(key, "from_file"),
            "from_file",
            "child should use .env value even when host defines the key"
        );
        std::env::remove_var(key);
    }

    /// PATH from `.env` is prepended ahead of the inherited process PATH.
    /// Pure: the inherited PATH is injected, so no global env mutation (and no
    /// race with concurrent tests that spawn `sh` / `git`).
    #[test]
    fn dotenv_path_prepends_before_inherited() {
        #[cfg(windows)]
        {
            assert_eq!(
                env_value_for_child_with("PATH", r"C:\Python314", r"C:\Windows\System32"),
                r"C:\Python314;C:\Windows\System32"
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(
                env_value_for_child_with("PATH", "/opt/python/bin", "/usr/bin"),
                "/opt/python/bin:/usr/bin"
            );
        }
    }

    /// `%PATH%` / `$PATH` placeholders expand against the inherited PATH.
    #[test]
    fn dotenv_path_expands_percent_path_placeholder() {
        assert_eq!(
            env_value_for_child_with("PATH", "/opt/python:%PATH%", "/usr/bin"),
            "/opt/python:/usr/bin"
        );
        assert_eq!(
            env_value_for_child_with("PATH", "/opt/python:%PATH", "/usr/bin"),
            "/opt/python:/usr/bin"
        );
        assert_eq!(
            env_value_for_child_with("PATH", "/opt/python:$PATH", "/usr/bin"),
            "/opt/python:/usr/bin"
        );
    }

    #[test]
    fn parse_strips_utf8_bom() {
        let content = b"\xEF\xBB\xBFFOO=bar\n";
        let m = parse_dotenv_bytes(content);
        assert_eq!(m.get("FOO").map(|s| s.as_str()), Some("bar"));
    }

    #[test]
    fn parse_env_file_args_accepts_array() {
        let args = serde_json::json!({
            "envFiles": [".env", ".env.local", "secrets.env"]
        });
        let paths = parse_env_file_args(&args);
        assert_eq!(paths, vec![".env", ".env.local", "secrets.env"]);
    }

    #[test]
    fn parse_env_file_args_accepts_single_string() {
        let args = serde_json::json!({ "envFiles": ".env" });
        assert_eq!(parse_env_file_args(&args), vec![".env"]);
    }

    #[test]
    fn build_terminal_child_environment_injects_session_user_id() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let _user_guard = crate::session_user_env::SessionUserIdGuard::enter("user-42".into());
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert_eq!(
            map.get("SESSION_USER_ID").map(String::as_str),
            Some("user-42")
        );
    }

    #[test]
    fn build_terminal_child_environment_injects_data_dir() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        let data_dir = map.get("DATA_DIR").expect("DATA_DIR");
        assert!(!data_dir.trim().is_empty());
        let expected = crate::storage::app_data_dir()
            .expect("app_data_dir")
            .to_string_lossy()
            .into_owned();
        assert_eq!(data_dir, &expected);
    }

    #[test]
    fn build_terminal_child_environment_injects_skill_dir() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        // 宿主侧（桌面 / 测试）与有会话环境的一侧走同一个解析：指针家目录下的
        // `skills/{org,user}` 两桶，不再回落桶根。
        let _home = crate::storage::TestPointerHome::set(tempfile::tempdir().unwrap().path());
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        let base = crate::skills::external::pointer_skills_dir().expect("pointer_skills_dir");
        assert_eq!(
            map.get("SKILL_DIR").expect("SKILL_DIR"),
            &base.join("org").to_string_lossy().into_owned(),
            "SKILL_DIR 是 org 桶"
        );
        assert_eq!(
            map.get("SKILL_USER_DIR").expect("SKILL_USER_DIR"),
            &base.join("user").to_string_lossy().into_owned(),
            "SKILL_USER_DIR 是 user 桶"
        );
    }

    #[test]
    fn build_terminal_child_environment_skill_dirs_follow_session_home() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let home = tempfile::tempdir().expect("home");
        let data = tempfile::tempdir().expect("data");
        let ws = home.path().join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        let session = crate::env::SessionEnv::open_roots(
            "skill-dir-env-test",
            home.path(),
            data.path(),
            &ws,
        )
        .expect("session");
        let _bound = crate::env::EnvironmentGuard::enter(session);
        let map = build_terminal_child_environment(Some(crate::env::require_session().expect("bound session").environment().as_ref()), &[]);
        let skill_dir = map.get("SKILL_DIR").expect("SKILL_DIR");
        let user_dir = map.get("SKILL_USER_DIR").expect("SKILL_USER_DIR");
        assert!(
            skill_dir.ends_with(".pointer/skills/org")
                || skill_dir.ends_with(".pointer\\skills\\org"),
            "SKILL_DIR should be org bucket, got {skill_dir}"
        );
        assert!(
            user_dir.ends_with(".pointer/skills/user")
                || user_dir.ends_with(".pointer\\skills\\user"),
            "SKILL_USER_DIR should be user bucket, got {user_dir}"
        );
    }

    #[test]
    fn build_terminal_child_environment_injects_work_dir() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let _dir_guard =
            crate::session_work_dir_env::SessionWorkDirGuard::enter("/tmp/pointer-ws".into());
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert_eq!(
            map.get("WORKING_DIR").map(String::as_str),
            Some("/tmp/pointer-ws")
        );
    }

    #[test]
    fn build_terminal_child_environment_injects_session_context() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let _user_guard = crate::session_user_env::SessionUserIdGuard::enter("user-42".into());
        let _dir_guard =
            crate::session_work_dir_env::SessionWorkDirGuard::enter("/tmp/pointer-ws".into());
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert_eq!(
            map.get("SESSION_USER_ID").map(String::as_str),
            Some("user-42")
        );
        assert_eq!(
            map.get("WORKING_DIR").map(String::as_str),
            Some("/tmp/pointer-ws")
        );
    }

    #[test]
    fn build_terminal_child_environment_injects_access_host() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let _host_guard =
            crate::access_host_env::AccessHostGuard::enter("pointer.hospital.internal".into());
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert_eq!(
            map.get("POINTER_ACCESS_HOST").map(String::as_str),
            Some("pointer.hospital.internal")
        );
    }

    #[test]
    fn build_terminal_child_environment_omits_access_host_when_absent() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert!(
            !map.contains_key("POINTER_ACCESS_HOST"),
            "没有请求上下文时不应凭空产生域名"
        );
    }

    /// 端到端：请求作用域里的域名 → thread-local → 子进程环境变量。
    #[tokio::test]
    async fn access_host_scope_reaches_child_environment() {
        let _guard = env_test_guard();
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let map = crate::access_host_scope::run_scoped(Some("pointer.internal".into()), || async {
            let _host = crate::access_host_env::AccessHostGuard::enter(
                crate::access_host_scope::current().unwrap_or_default(),
            );
            build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[])
        })
        .await;
        assert_eq!(
            map.get("POINTER_ACCESS_HOST").map(String::as_str),
            Some("pointer.internal")
        );
    }

    #[test]
    fn build_terminal_child_environment_overlays_dotenv_on_process() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        let dir = tempfile::tempdir().unwrap();
        let env_path = dir.path().join(".env");
        std::fs::write(&env_path, "POINTER_DOTENV_TEST_ONLY=from_file\n").unwrap();
        std::env::set_var("POINTER_DOTENV_TEST_ONLY", "from_process");
        std::env::set_var("POINTER_DOTENV_PROCESS_ONLY", "keep");
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[env_path]);
        assert_eq!(
            map.get("POINTER_DOTENV_TEST_ONLY").map(|s| s.as_str()),
            Some("from_file")
        );
        assert_eq!(
            map.get("POINTER_DOTENV_PROCESS_ONLY").map(|s| s.as_str()),
            Some("keep")
        );
        std::env::remove_var("POINTER_DOTENV_TEST_ONLY");
        std::env::remove_var("POINTER_DOTENV_PROCESS_ONLY");
    }

    #[test]
    fn build_terminal_child_environment_applies_terminal_env_overrides() {
        let _guard = env_test_guard();
        std::env::set_var("POINTER_OVERRIDE_BASE", "from_process");
        let mut u = crate::models::UserSettings {
            debug_menus_enabled: false,
            ..Default::default()
        };
        u.terminal_env_overrides
            .insert("POINTER_OVERRIDE_BASE".into(), "from_settings".into());
        u.terminal_env_overrides
            .insert("POINTER_OVERRIDE_NEW".into(), "added".into());
        crate::platform_config::replace_global_user_settings_for_test(u);
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert_eq!(
            map.get("POINTER_OVERRIDE_BASE").map(String::as_str),
            Some("from_settings")
        );
        assert_eq!(
            map.get("POINTER_OVERRIDE_NEW").map(String::as_str),
            Some("added")
        );
        std::env::remove_var("POINTER_OVERRIDE_BASE");
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
    }

    #[test]
    fn sandbox_terminal_env_overlays_keeps_session_keys_and_overrides_not_host_path() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        // 覆盖文件按用户隔离是**容器档位**的口径（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let overlay = crate::models::UserRuntimeOverlay {
            terminal_env_overrides: Some(
                [("SESSION_USER_ID".to_string(), "fanwei1".to_string())]
                    .into_iter()
                    .collect(),
            ),
            max_parallel_tool_calls: None,
            max_parallel_sub_agents: None,
        };
        crate::storage::save_user_runtime_overlay("overlay-user", &overlay).expect("save overlay");
        let _uid = crate::session_user_env::SessionUserIdGuard::enter("local-admin".into());
        let _wd = crate::session_work_dir_env::SessionWorkDirGuard::enter("/home/pointer/.pointer/workspaces/default".into());

        let map = sandbox_terminal_env_overlays(Some(crate::env::process_io().as_ref()), &[], Some("overlay-user"));
        assert_eq!(
            map.get("SESSION_USER_ID").map(String::as_str),
            Some("fanwei1"),
            "terminalEnvOverrides must win over session id"
        );
        assert_eq!(
            map.get("WORKING_DIR").map(String::as_str),
            Some("/home/pointer/.pointer/workspaces/default")
        );
        // Must not dump host PATH into docker -e overlays.
        assert!(!map.contains_key("PATH"));
        assert!(!map.contains_key("HOME"));
    }

    #[test]
    fn sandbox_terminal_env_overlays_path_override_is_literal_not_host_merged() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        // 同上：per-user 覆盖是容器档位口径。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let overlay = crate::models::UserRuntimeOverlay {
            terminal_env_overrides: Some(
                [("PATH".to_string(), "/opt/guest-bin".to_string())]
                    .into_iter()
                    .collect(),
            ),
            max_parallel_tool_calls: None,
            max_parallel_sub_agents: None,
        };
        crate::storage::save_user_runtime_overlay("path-user", &overlay).expect("save overlay");
        // Host PATH is filtered out of sandbox overlays before the literal override is
        // applied, so the assertion below holds without touching the process env.

        let map = sandbox_terminal_env_overlays(Some(crate::env::process_io().as_ref()), &[], Some("path-user"));
        assert_eq!(
            map.get("PATH").map(String::as_str),
            Some("/opt/guest-bin"),
            "sandbox PATH override must not merge host PATH"
        );
        assert!(
            !map
                .get("PATH")
                .map(|v| v.contains("/host/bin"))
                .unwrap_or(false),
            "host PATH must not leak into sandbox overlay"
        );
    }

    #[test]
    fn sandbox_terminal_env_overlays_uses_bound_session_data_and_skill_dirs() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        let home = tempfile::tempdir().expect("home");
        let data = tempfile::tempdir().expect("data");
        let workspace = data.path().join("workspaces");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let session = crate::env::SessionEnv::open_roots(
            "u:sandbox-align",
            home.path(),
            data.path(),
            &workspace,
        )
        .expect("session");
        let _env = crate::env::EnvironmentGuard::enter(session);
        let _uid = crate::session_user_env::SessionUserIdGuard::enter("sandbox-align".into());
        let _wd = crate::session_work_dir_env::SessionWorkDirGuard::enter(
            workspace.to_string_lossy().into_owned(),
        );

        let map = sandbox_terminal_env_overlays(Some(crate::env::require_session().expect("bound session").environment().as_ref()), &[], Some("sandbox-align"));
        let data_dir = PathBuf::from(map.get("DATA_DIR").expect("DATA_DIR"));
        let expected_data = data.path().canonicalize().unwrap_or_else(|_| data.path().to_path_buf());
        let got_data = data_dir.canonicalize().unwrap_or(data_dir);
        assert_eq!(
            got_data, expected_data,
            "DATA_DIR must follow bound session data_root"
        );
        let skill_dir = map.get("SKILL_DIR").expect("SKILL_DIR");
        assert!(
            skill_dir.contains(".pointer/skills/org"),
            "SKILL_DIR should be session org skills, got {skill_dir}"
        );
        assert_eq!(
            map.get("SESSION_USER_ID").map(String::as_str),
            Some("sandbox-align")
        );
    }

    /// 终端环境注入按会话用户取覆盖：传 uid 时用该用户那份，不传时保持旧行为。
    #[test]
    fn build_terminal_child_environment_for_applies_user_overlay() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        // per-user 覆盖是容器档位口径（local 档位共用宿主目录）。
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Headless);
        crate::platform_config::replace_global_platform_config_for_test(
            crate::models::PlatformSettings::default(),
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
        let overlay = crate::models::UserRuntimeOverlay {
            terminal_env_overrides: Some(
                [("POINTER_UID_ONLY".to_string(), "from_user".to_string())]
                    .into_iter()
                    .collect(),
            ),
            max_parallel_tool_calls: None,
            max_parallel_sub_agents: None,
        };
        crate::storage::save_user_runtime_overlay("dotenv-user", &overlay).expect("save overlay");

        // 传了 uid：注入该用户的覆盖
        let with_uid = build_terminal_child_environment_for(Some(crate::env::process_io().as_ref()), &[], Some("dotenv-user"));
        assert_eq!(
            with_uid.get("POINTER_UID_ONLY").map(String::as_str),
            Some("from_user")
        );

        // 没传 uid：与今天一致，不注入别人的值
        let without_uid = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert!(!without_uid.contains_key("POINTER_UID_ONLY"));
    }

    #[test]
    fn build_terminal_child_environment_overrides_session_vars() {
        let _guard = env_test_guard();
        let _data = isolate_app_data_dir();
        let _uid = crate::session_user_env::SessionUserIdGuard::enter("session-uid".into());
        let _wd = crate::session_work_dir_env::SessionWorkDirGuard::enter("/session/work".into());
        let mut u = crate::models::UserSettings {
            debug_menus_enabled: false,
            ..Default::default()
        };
        u.terminal_env_overrides
            .insert("SESSION_USER_ID".into(), "override-uid".into());
        u.terminal_env_overrides
            .insert("WORKING_DIR".into(), "/override/work".into());
        crate::platform_config::replace_global_user_settings_for_test(u);
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert_eq!(
            map.get("SESSION_USER_ID").map(String::as_str),
            Some("override-uid")
        );
        assert_eq!(
            map.get("WORKING_DIR").map(String::as_str),
            Some("/override/work")
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
    }

    #[test]
    fn build_terminal_child_environment_applies_overrides_when_debug_off() {
        let _guard = env_test_guard();
        let mut u = crate::models::UserSettings {
            debug_menus_enabled: false,
            ..Default::default()
        };
        u.terminal_env_overrides
            .insert("POINTER_OVERRIDE_NEW".into(), "added".into());
        crate::platform_config::replace_global_user_settings_for_test(u);
        let map = build_terminal_child_environment(Some(crate::env::process_io().as_ref()), &[]);
        assert_eq!(
            map.get("POINTER_OVERRIDE_NEW").map(String::as_str),
            Some("added")
        );
        crate::platform_config::replace_global_user_settings_for_test(
            crate::models::UserSettings::default(),
        );
    }

    #[test]
    fn parse_env_file_args_empty_when_omitted() {
        let args = serde_json::json!({ "command": "echo hi" });
        assert!(parse_env_file_args(&args).is_empty());
    }

    #[test]
    fn sensitive_env_keys_filtered() {
        assert!(is_sensitive_env_key("OPENAI_API_KEY"));
        assert!(is_sensitive_env_key("DASHSCOPE_API_KEY"));
        assert!(!is_sensitive_env_key("PATH"));
        assert!(!is_sensitive_env_key("HOME"));
    }
}
