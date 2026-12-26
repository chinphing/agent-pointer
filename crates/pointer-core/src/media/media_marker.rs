//! `MEDIA:<path>[?attachmentId=<id>]` — wire format for chat history and model I/O.

use crate::models::MediaAttachment;
use std::path::{Path, PathBuf};

pub const ATTACHMENT_ID_QUERY_KEY: &str = "attachmentId";
const MEDIA_PREFIX: &str = "MEDIA:";

/// If `trimmed` begins with `MEDIA:` (ASCII, case-insensitive), return the suffix after it.
///
/// Uses [`str::get`] so Chinese / markdown table lines never panic on a byte slice
/// (e.g. `| 生成…` where byte 6 sits inside `成`).
fn media_marker_suffix(trimmed: &str) -> Option<&str> {
    let prefix = trimmed.get(..MEDIA_PREFIX.len())?;
    if prefix.eq_ignore_ascii_case(MEDIA_PREFIX) {
        Some(&trimmed[MEDIA_PREFIX.len()..])
    } else {
        None
    }
}

/// Split `path?attachmentId=…` (query only recognized for this key).
pub fn split_attachment_id_query(raw: &str) -> (String, Option<String>) {
    let s = raw.trim();
    let key = format!("?{ATTACHMENT_ID_QUERY_KEY}=");
    let Some(i) = s.rfind(&key) else {
        return (s.to_string(), None);
    };
    let path = s[..i].trim_end();
    if path.is_empty() {
        return (s.to_string(), None);
    }
    let id_raw = s[i + key.len()..].trim();
    let id = id_raw
        .split(|c: char| c.is_whitespace() || c == '&')
        .next()
        .unwrap_or("")
        .trim();
    if id.is_empty() {
        return (path.to_string(), None);
    }
    (path.to_string(), Some(id.to_string()))
}

pub fn format_media_marker(path: &str, attachment_id: &str) -> String {
    let path = path.trim();
    let id = attachment_id.trim();
    if id.is_empty() {
        format!("MEDIA:{path}")
    } else {
        format!("MEDIA:{path}?{ATTACHMENT_ID_QUERY_KEY}={id}")
    }
}

/// Prefer a WORKING_DIR-relative path when `abs` is under the workspace root.
pub fn media_marker_path_for_file(abs: &Path, workspace_root: Option<&Path>) -> String {
    if let Some(root) = workspace_root {
        if let Ok(rel) = abs.strip_prefix(root) {
            let s = rel.to_string_lossy().replace('\\', "/");
            if !s.is_empty() {
                return s;
            }
        }
    }
    abs.display().to_string()
}

/// 交付链（`MEDIA:` 标记解析）没有 `&SessionCtx`：按构造点显式解析一次。
///
/// 拿不到就放弃——**不回落宿主**：沙箱里的产物在宿主上不存在，回落只会把
/// 「没绑定环境」伪装成「文件不存在」。
fn media_entry_ctx() -> Option<crate::session_ctx::SessionCtx> {
    crate::session_ctx::ctx_for_entry(Path::new("")).ok()
}

/// MEDIA 交付链的显式环境：有工具上下文就用它；否则用线程上绑定的会话环境
/// （`current_session()` 是**会话绑定**，不是宿主回落）；再否则按**部署档位**决定
/// （[`crate::env::session_io`]）——Local 部署里这条路径本来就是宿主路径，沙箱部署
/// 没有绑定时直接放弃，**不拿宿主上的同名文件顶替**。
fn media_entry_env(path: &Path) -> Option<std::sync::Arc<dyn crate::env::Environment>> {
    if let Some(ctx) = media_entry_ctx() {
        return Some(ctx.io_arc());
    }
    if let Some(session) = crate::env::current_session() {
        return Some(session.environment());
    }
    match crate::env::session_io(path, "MEDIA 交付路径") {
        Ok(crate::env::SessionIo::Bound(env)) => Some(env),
        Ok(crate::env::SessionIo::Host) => Some(crate::env::host_env()),
        Err(_) => None,
    }
}

fn workspace_root_for_media() -> Option<PathBuf> {
    let ctx = media_entry_ctx()?;
    crate::tools::file::resolve_tool_workspace_root(&ctx).ok()
}

/// Resolve a MEDIA path (absolute, `pointer-media://`, or WORKING_DIR-relative).
///
/// 容器产物（`MEDIA:out/x.png`）在宿主上不存在：宿主判定为 false 后必须再问会话
/// 环境，并翻成宿主可读的挂载路径，否则容器里的文件会被一律判成「不存在」。
pub fn resolve_media_marker_path(path: &str) -> Option<PathBuf> {
    let (path, _) = split_attachment_id_query(path);
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(p) = crate::media::media_ref::resolve_media_ref(trimmed) {
        let io = media_entry_env(&p);
        if let Some(file) = super::resolve::resolve_session_file(io.as_deref(), &p) {
            return Some(file);
        }
    }
    let ctx = media_entry_ctx()?;
    let root = crate::tools::file::resolve_tool_workspace_root(&ctx).ok()?;
    match crate::tools::file::resolve_within_workspace_root(&ctx, &root, trimmed) {
        Ok(p) => super::resolve::resolve_session_file(Some(ctx.io()), &p),
        _ => None,
    }
}

/// 附件本体 / 标记路径的「是不是文件」：调用方给了环境就问环境，没给就按会话口径问
/// （Local 未绑定问宿主；沙箱未绑定直接报错，这里按「不存在」处理，不回落宿主）。
fn marker_is_file(env: Option<&dyn crate::env::Environment>, path: &Path) -> bool {
    if let Some(env) = env {
        return env.metadata(path).map(|m| m.is_file).unwrap_or(false);
    }
    crate::env::session_io(path, "MEDIA 标记路径判定")
        .map(|io| io.is_file(path))
        .unwrap_or(false)
}

/// 同上，规范化：翻不成 realpath 就保留原路径（这里只用它做附件键匹配）。
fn marker_canonical(env: Option<&dyn crate::env::Environment>, path: &Path) -> PathBuf {
    if let Some(env) = env {
        return env
            .canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf());
    }
    crate::env::session_io(path, "MEDIA 标记路径规范化")
        .map(|io| io.canonicalize(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn attachment_abs_path(
    att: &MediaAttachment,
    env: Option<&dyn crate::env::Environment>,
) -> Option<PathBuf> {
    if let Some(local) = att
        .local_abs_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(local);
        if marker_is_file(env, &p) {
            return Some(p);
        }
    }
    if let Some(rel) = att
        .storage_rel_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // 附件记录自带会话段：不读线程身份，后台/换线程结果一致。
        if let Ok(p) = crate::media::store::media_abs_path_unscoped(rel) {
            if marker_is_file(env, &p) {
                return Some(p);
            }
        }
    }
    None
}

/// Path written into `MEDIA:` for the model.
///
/// A stored attachment is the current session root plus the relative segment.
/// The host file location stays on `local_abs_path` for server IO and is not
/// copied into the message. Without a session, the marker is omitted.
///
/// `env` 是**这一次调用**的会话环境（回合边界显式给出）；为 `None` 时按存储相对
/// 路径里的会话 id 查一次。没有会话就不写 marker，不拿宿主路径冒充会话路径。
pub fn media_marker_path_for_attachment(
    att: &MediaAttachment,
    env: Option<&dyn crate::env::Environment>,
) -> Option<String> {
    if let Some(rel) = att
        .storage_rel_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match crate::media::store::session_display_path_in(env, rel) {
            Ok(path) => {
                log::info!(
                    "media marker: session path attachment={} path={path}",
                    att.id
                );
                return Some(path);
            }
            Err(error) => {
                log::warn!(
                    "media marker: session path unavailable attachment={} rel={rel}: {error:#}",
                    att.id
                );
                return None;
            }
        }
    }
    let abs = attachment_abs_path(att, env)?;
    match crate::media::store::model_visible_path_in(env, "", &abs.display().to_string()) {
        Ok(path) => {
            log::info!(
                "media marker: session path attachment={} path={path}",
                att.id
            );
            Some(path)
        }
        Err(error) => {
            log::warn!(
                "media marker: local file not in session attachment={}: {error:#}",
                att.id
            );
            None
        }
    }
}

/// Build `MEDIA:…?attachmentId=` lines for user-upload attachments.
pub fn format_media_markers_for_attachments(
    attachments: &[MediaAttachment],
    env: Option<&dyn crate::env::Environment>,
) -> String {
    let mut lines = Vec::new();
    for att in attachments {
        let id = att.id.trim();
        if id.is_empty() {
            continue;
        }
        let Some(path) = media_marker_path_for_attachment(att, env) else {
            continue;
        };
        lines.push(format_media_marker(&path, id));
    }
    lines.join("\n")
}

/// Ensure user `content` includes MEDIA markers for each attachment (idempotent by id).
pub fn ensure_user_content_media_markers(
    content: &str,
    attachments: &[MediaAttachment],
    env: Option<&dyn crate::env::Environment>,
) -> String {
    if attachments.is_empty() {
        return content.to_string();
    }
    let existing_ids: std::collections::HashSet<String> = content
        .lines()
        .filter_map(|line| {
            let rest = media_marker_suffix(line.trim())?;
            split_attachment_id_query(rest.trim()).1
        })
        .collect();
    let mut extra = Vec::new();
    for att in attachments {
        let id = att.id.trim();
        if id.is_empty() || existing_ids.contains(id) {
            continue;
        }
        let Some(path) = media_marker_path_for_attachment(att, env) else {
            continue;
        };
        extra.push(format_media_marker(&path, id));
    }
    if extra.is_empty() {
        return content.to_string();
    }
    let base = content.trim_end();
    if base.is_empty() {
        extra.join("\n")
    } else {
        format!("{base}\n\n{}", extra.join("\n"))
    }
}

/// Rewrite `MEDIA:` lines to include `?attachmentId=` matched from registered attachments.
pub fn rewrite_media_markers_with_attachment_ids(
    content: &str,
    attachments: &[MediaAttachment],
    env: Option<&dyn crate::env::Environment>,
) -> String {
    if attachments.is_empty() {
        return content.to_string();
    }
    let root = workspace_root_for_media();
    let mut by_id: std::collections::HashMap<&str, &MediaAttachment> =
        std::collections::HashMap::new();
    let mut by_abs: std::collections::HashMap<String, &MediaAttachment> =
        std::collections::HashMap::new();
    let mut by_rel: std::collections::HashMap<&str, &MediaAttachment> =
        std::collections::HashMap::new();
    for att in attachments {
        let id = att.id.trim();
        if !id.is_empty() {
            by_id.insert(id, att);
        }
        if let Some(rel) = att
            .storage_rel_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            by_rel.insert(rel, att);
        }
        if let Some(abs) = attachment_abs_path(att, env) {
            by_abs.insert(abs.to_string_lossy().to_string(), att);
            let canon = marker_canonical(env, &abs);
            if canon != abs {
                by_abs.insert(canon.to_string_lossy().to_string(), att);
            }
        }
    }

    let mut out_lines = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        let Some(rest) = media_marker_suffix(trimmed) else {
            out_lines.push(line.to_string());
            continue;
        };
        let (path_part, id_opt) = split_attachment_id_query(rest.trim());
        let marker_path = path_part.trim();
        // 已经是 `home:` / `data:` 存储相对键的 marker：保留原相对路径，只补附件 id。
        let relative_key = crate::user_data_paths::UserRelPath::decode(marker_path).is_ok();
        let att = id_opt
            .as_deref()
            .and_then(|id| by_id.get(id).copied())
            .or_else(|| {
                relative_key
                    .then(|| by_rel.get(marker_path).copied())
                    .flatten()
            })
            .or_else(|| by_abs.get(marker_path).copied())
            .or_else(|| {
                let resolved = resolve_media_marker_path(&path_part)?;
                let key = resolved.to_string_lossy().to_string();
                by_abs.get(&key).copied().or_else(|| {
                    let canon = marker_canonical(env, &resolved);
                    if canon == resolved {
                        return None;
                    }
                    by_abs.get(&canon.to_string_lossy().to_string()).copied()
                })
            });
        let Some(att) = att else {
            out_lines.push(line.to_string());
            continue;
        };
        let path = if relative_key {
            marker_path.to_string()
        } else {
            media_marker_path_for_attachment(att, env).unwrap_or_else(|| {
                media_marker_path_for_file(Path::new(&path_part), root.as_deref())
            })
        };
        out_lines.push(format_media_marker(&path, att.id.trim()));
    }
    out_lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_query_roundtrip() {
        let (p, id) = split_attachment_id_query("/tmp/a.xlsx?attachmentId=9f2f0b9a8b7c");
        assert_eq!(p, "/tmp/a.xlsx");
        assert_eq!(id.as_deref(), Some("9f2f0b9a8b7c"));
        assert_eq!(
            format_media_marker(&p, id.as_deref().unwrap()),
            "MEDIA:/tmp/a.xlsx?attachmentId=9f2f0b9a8b7c"
        );
    }

    #[test]
    fn ensure_user_markers_appends() {
        let att = MediaAttachment {
            id: "abc123abc123".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: "a.txt".into(),
            size_bytes: 1,
            storage_rel_path: None,
            content_base64: None,
            derived_text: None,
            local_abs_path: None,
            remote_url: None,
            oss_object_key: None,
        };
        // No resolvable file → no marker appended.
        let out = ensure_user_content_media_markers("hello", &[att], None);
        assert_eq!(out, "hello");
    }

    /// Repro: Chinese markdown table (`| 生成…`) must not panic when rewriting ids.
    #[test]
    fn rewrite_chinese_table_lines_does_not_panic() {
        use std::io::Write;
        let dir =
            std::env::temp_dir().join(format!("pointer-media-marker-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.xlsx");
        {
            let mut f = std::fs::File::create(&file).unwrap();
            f.write_all(b"x").unwrap();
        }
        let path = file.display().to_string();
        let att = MediaAttachment {
            id: "9f2f0b9a8b7c".into(),
            kind: "document".into(),
            mime_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".into(),
            file_name: "out.xlsx".into(),
            size_bytes: 1,
            storage_rel_path: None,
            content_base64: None,
            derived_text: None,
            local_abs_path: Some(path.clone()),
            remote_url: None,
            oss_object_key: None,
        };
        let content = format!(
            "| 生成时间 | 交付时间 |\n| --- | --- |\n最终版就是下面这份 ——\n\nMEDIA:{path}"
        );
        let out = rewrite_media_markers_with_attachment_ids(&content, &[att], None);
        assert!(out.contains("attachmentId=9f2f0b9a8b7c"));
        assert!(out.contains("| 生成时间 |"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn attachment(rel: Option<&str>, local: Option<&str>) -> MediaAttachment {
        MediaAttachment {
            id: "b172aa7ed528".into(),
            kind: "document".into(),
            mime_type: "text/plain".into(),
            file_name: "note.txt".into(),
            size_bytes: 4,
            storage_rel_path: rel.map(str::to_string),
            content_base64: None,
            derived_text: None,
            local_abs_path: local.map(str::to_string),
            remote_url: None,
            oss_object_key: None,
        }
    }

    #[test]
    fn stored_attachment_marker_uses_session_root_not_host_path() {
        let tmp = tempfile::tempdir().expect("tmp");
        // 会话环境按路径里自带的会话 id 查（阶段 3E 起不再问线程绑定）。
        crate::env::session_env::remember_local_for_test("conv-marker-local", tmp.path());
        let att = attachment(
            Some("data:attachments/conv-marker-local/b172aa7ed528_note.txt"),
            Some("/etc/passwd"),
        );
        let out = ensure_user_content_media_markers("请看附件", &[att], None);
        let want = tmp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| tmp.path().to_path_buf())
            .join("attachments/conv-marker-local/b172aa7ed528_note.txt");
        assert!(
            out.contains(&want.display().to_string()),
            "{out} missing {}",
            want.display()
        );
        assert!(!out.contains("/etc/passwd"), "{out}");
        crate::env::session_env::release("conv-marker-local");
    }

    #[test]
    fn stored_attachment_marker_uses_container_data_root() {
        let inner = std::sync::Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
            "marker-docker",
        ));
        crate::env::session_env::remember_env_for_test(
            "conv-marker-docker",
            inner.clone() as std::sync::Arc<dyn crate::env::Environment>,
        );
        let att = attachment(
            Some("data:attachments/conv-marker-docker/b172aa7ed528_note.txt"),
            Some("/private/tmp/pointer-chat-verify/docker-data/users/u/data/note.txt"),
        );
        let out = ensure_user_content_media_markers("请看附件", &[att], None);
        assert!(
            out.contains(
                "MEDIA:/home/pointer/.pointer/attachments/conv-marker-docker/b172aa7ed528_note.txt?attachmentId=b172aa7ed528"
            ),
            "{out}"
        );
        assert!(!out.contains("pointer-chat-verify"), "{out}");
        crate::env::session_env::release("conv-marker-docker");
    }

    #[test]
    fn stored_attachment_without_session_omits_host_path() {
        let att = attachment(
            Some("data:attachments/conv/b172aa7ed528_note.txt"),
            Some("/etc/passwd"),
        );
        let out = ensure_user_content_media_markers("请看附件", &[att], None);
        assert_eq!(out, "请看附件");
    }

    #[test]
    fn unmapped_local_file_omits_host_path() {
        let tmp = tempfile::tempdir().expect("tmp");
        let outside = tempfile::NamedTempFile::new().expect("outside");
        let _session = crate::env::EnvironmentGuard::enter(
            crate::env::SessionEnv::open_roots(
                "marker-unmapped",
                tmp.path(),
                tmp.path(),
                tmp.path(),
            )
            .expect("session"),
        );
        let att = attachment(None, Some(outside.path().to_str().expect("utf8")));
        let out = ensure_user_content_media_markers("请看附件", &[att], None);
        assert_eq!(out, "请看附件");
        assert!(
            !out.contains(outside.path().to_str().expect("utf8")),
            "{out}"
        );
    }

    /// 生成结果的 `MEDIA:data:...` 相对键：补 attachmentId 时保留相对路径，
    /// 本地 / 容器都不改写成绝对路径。
    #[test]
    fn rewrite_keeps_relative_storage_key_marker() {
        let rel = "data:attachments/conv-marker-rel/b172aa7ed528_note.txt";
        let att = attachment(Some(rel), Some("/etc/passwd"));
        let content = format!("图片已生成。\nMEDIA:{rel}");
        let want = format!("图片已生成。\nMEDIA:{rel}?attachmentId=b172aa7ed528");

        let out =
            rewrite_media_markers_with_attachment_ids(&content, std::slice::from_ref(&att), None);
        assert_eq!(out, want);

        let inner = std::sync::Arc::new(crate::env::docker::DockerEnv::fake_for_tests(
            "marker-rewrite-docker",
        ));
        crate::env::session_env::remember_env_for_test(
            "conv-marker-rel",
            inner.clone() as std::sync::Arc<dyn crate::env::Environment>,
        );
        let out = rewrite_media_markers_with_attachment_ids(
            &content,
            &[att],
            Some(inner.as_ref() as &dyn crate::env::Environment),
        );
        assert_eq!(out, want);
        assert!(!out.contains("/home/pointer"), "{out}");
        assert!(!out.contains("/etc/passwd"), "{out}");
        crate::env::session_env::release("conv-marker-rel");
    }
}
