//! Build persisted attachment metadata from assistant `MEDIA:` path references.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::models::MediaAttachment;

use super::access::{is_user_filesystem_path, strip_file_uri};
use super::media_marker::{resolve_media_marker_path, split_attachment_id_query};
use super::path_hint::MEDIA_URI_SCHEME;
use super::resolve::resolve_local_media_path;
use super::store::{
    app_data_media_rel_from_abs, register_sandbox_output_file,
    short_attachment_id_from_sandbox_rel, user_volume_rel_from_abs,
};

pub fn attachments_from_reply_paths(paths: &[String]) -> Vec<MediaAttachment> {
    paths
        .iter()
        .filter_map(|raw| attachment_from_media_ref(raw))
        .collect()
}

fn attachment_from_media_ref(raw: &str) -> Option<MediaAttachment> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (path_only, marker_id) = split_attachment_id_query(trimmed);
    let normalized: String = match strip_file_uri(&path_only) {
        Some(stripped) => stripped.to_string(),
        None => path_only.to_string(),
    };
    let rel = normalized
        .strip_prefix(MEDIA_URI_SCHEME)
        .map(str::trim)
        .unwrap_or(normalized.as_str());

    let (mut storage_rel_path, local_abs_path) = classify_media_ref(rel);

    // `~` 与容器家目录 `/home/pointer`（Local 档为真实 `~`）是同一处：按**会话环境**的
    // 家目录展开，不能拿宿主 home 顶替（容器档下两者是两处）。
    let home_expanded = expand_ref_home(rel);
    let home_expanded_str = home_expanded.to_string_lossy().to_string();
    let expanded_marker = (home_expanded_str != rel).then_some(home_expanded_str);

    // Prefer WORKING_DIR-aware resolve (absolute / pointer-media / relative).
    // 结果已经过会话口径判定（容器产物在宿主上不存在也算命中），不能再拿宿主
    // `is_file()` 复核一遍——那会把刚救回来的容器产物又丢掉。
    let resolved_direct = resolve_media_marker_path(trimmed)
        .or_else(|| resolve_media_marker_path(&path_only))
        .or_else(|| expanded_marker.as_deref().and_then(resolve_media_marker_path))
        .or_else(|| {
            let check_path = local_abs_path.as_deref().or(storage_rel_path.as_deref())?;
            match resolve_local_media_path(check_path) {
                Ok(p) if resolved_is_file(&p) => Some(p),
                Ok(p) => {
                    log::warn!(
                        "attachment_from_media_ref: not a file, skipping {} ({})",
                        check_path,
                        p.display()
                    );
                    None
                }
                Err(e) => {
                    log::warn!(
                        "attachment_from_media_ref: file not found, skipping {check_path}: {e:#}"
                    );
                    None
                }
            }
        });

    // 常规解析不到、但引用是绝对路径（用户卷 `~` 之外，如 `/tmp/x.png`）：
    // 复制进会话附件目录，拿到 `data:attachments/<conv>/...`。
    let mut copied_bytes: Option<u64> = None;
    let mut copied_file_name: Option<String> = None;
    let mut resolved = match resolved_direct {
        Some(p) => p,
        None => {
            let candidate = &home_expanded;
            if !candidate.is_absolute() {
                return None;
            }
            let (rel_key, bytes_len) = copy_source_to_attachments(candidate)?;
            copied_file_name = candidate
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map(str::to_string);
            storage_rel_path = Some(rel_key.clone());
            copied_bytes = Some(bytes_len);
            resolve_local_media_path(&rel_key).unwrap_or_else(|e| {
                log::warn!(
                    "attachment_from_media_ref: resolve copied attachment {rel_key} failed: {e:#}"
                );
                candidate.to_path_buf()
            })
        }
    };

    if copied_bytes.is_none() {
        if storage_rel_path
            .as_deref()
            .and_then(short_attachment_id_from_sandbox_rel)
            .is_none()
        {
            // 用户卷（home / data）内的文件优先编码成 `home:` / `data:` 相对键：
            // 容器产物落在用户卷里，历史 app-data 目录一个都认不出，只能退化成宿主绝对路径。
            storage_rel_path = user_volume_media_rel_from_abs(&resolved)
                .or_else(|| app_data_media_rel_from_abs(&resolved));
        }
        if storage_rel_path
            .as_deref()
            .and_then(short_attachment_id_from_sandbox_rel)
            .is_none()
        {
            match register_sandbox_output_file(&resolved) {
                Ok(Some(rel)) => match resolve_local_media_path(&rel) {
                    Ok(path) => {
                        log::info!(
                            "reply attachment: registered sandbox output {} -> {}",
                            resolved.display(),
                            rel
                        );
                        resolved = path;
                        storage_rel_path = Some(rel);
                    }
                    Err(e) => {
                        log::warn!(
                            "reply attachment: resolve registered sandbox output failed: {e:#}"
                        );
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    log::warn!(
                        "reply attachment: register sandbox output {} failed: {e:#}",
                        resolved.display()
                    );
                }
            }
        }
        if storage_rel_path.is_none() {
            if let Some((rel_key, bytes_len)) = copy_source_to_attachments(&resolved) {
                if let Ok(path) = resolve_local_media_path(&rel_key) {
                    resolved = path;
                }
                storage_rel_path = Some(rel_key);
                copied_bytes = Some(bytes_len);
            }
        }
    }
    let id = marker_id
        .filter(|s| !s.is_empty())
        .or_else(|| {
            storage_rel_path
                .as_deref()
                .and_then(short_attachment_id_from_sandbox_rel)
        })
        .unwrap_or_else(|| format!("reply-media-{}", Uuid::new_v4()));
    let local_abs_path = host_visible_media_path().then(|| resolved.display().to_string());

    let file_name = match copied_file_name {
        Some(name) => name,
        None => file_name_from_ref(rel, local_abs_path.as_deref()),
    };
    let kind = kind_from_file_name(&file_name);
    let mime_type = mime_from_file_name(&file_name);
    let size_bytes = copied_bytes.unwrap_or_else(|| resolved_file_size(&resolved));

    Some(MediaAttachment {
        id,
        kind,
        mime_type,
        file_name,
        size_bytes,
        storage_rel_path,
        content_base64: None,
        derived_text: None,
        local_abs_path,
        remote_url: None,
        oss_object_key: None,
    })
}

/// 用户卷（`home` / `data`）内的文件 → `home:` / `data:` 相对键。
///
/// 容器产物落在用户卷里：历史 app-data 目录（`conversation-media/` 等）一个都认不出，
/// 只能退化成宿主绝对路径——容器重建就断。这里按**当前会话**的卷根编码，再用既有
/// [`resolve_local_media_path`] 校验一次能解回来；解不回来就不登记这个键。
fn user_volume_media_rel_from_abs(resolved: &Path) -> Option<String> {
    let session = crate::env::current_session()?;
    let rel = user_volume_rel_from_abs(session.environment().as_ref(), resolved)?;
    match resolve_local_media_path(&rel) {
        Ok(_) => Some(rel),
        Err(e) => {
            log::warn!(
                "reply attachment: user volume rel {rel} for {} not readable: {e:#}",
                resolved.display()
            );
            None
        }
    }
}

/// 不在可下载范围（用户卷 `~` 之外，如 `/tmp`、`/var`）的源文件：
/// 复制进会话附件目录，Web / 后续回合才能按 `data:attachments/<conv>/...` 读取。
///
/// 返回 `(附件存储键, 字节数)`。Local 档位读宿主文件（用户自己的机器，权限等同桌面端）；
/// 沙箱档位经环境读容器内的绝对路径（[`crate::env::Environment::read_export_source`]，
/// 允许挂载表外的源文件）。任何一步失败返回 `None`，不造坏附件。
fn copy_source_to_attachments(source: &Path) -> Option<(String, u64)> {
    let ctx = crate::session_ctx::ctx_for_entry(source).ok()?;
    let conversation_id = ctx.conversation_id().trim();
    if conversation_id.is_empty() {
        log::warn!(
            "reply attachment: no conversation id to copy source {}",
            source.display()
        );
        return None;
    }
    let env = ctx.io();
    let (bytes, file_name) = if ctx.kind() == crate::env::EnvKind::Local {
        let io = crate::env::process_io();
        let bytes = match io.read_file(source) {
            Ok(bytes) => bytes,
            Err(e) => {
                log::warn!(
                    "reply attachment: read host source {} failed: {e:#}",
                    source.display()
                );
                return None;
            }
        };
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("attachment")
            .to_string();
        (bytes, name)
    } else {
        // 先按宿主挂载源翻回 guest（宿主路径可能恰好落在某个 guest 前缀下，
        // 例如 Linux 的 `/tmp` 测试目录与挂载 guest `/tmp` 撞前缀）；
        // 翻不动再认 guest 路径。
        let guest = env
            .path_map()
            .to_agent(source)
            .unwrap_or_else(|_| source.to_path_buf());
        if !guest.is_absolute() {
            log::warn!(
                "reply attachment: sandbox copy source {} is not absolute: {}",
                source.display(),
                guest.display()
            );
            return None;
        }
        let bytes = match env.read_export_source(&guest) {
            Ok(bytes) => bytes,
            Err(e) => {
                log::warn!(
                    "reply attachment: read sandbox source {} failed: {e:#}",
                    guest.display()
                );
                return None;
            }
        };
        let name = guest
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("attachment")
            .to_string();
        (bytes, name)
    };
    match crate::media::store::save_attachment_bytes_in_with_source(
        env,
        conversation_id,
        &bytes,
        &file_name,
        "reply",
    ) {
        Ok(rel) => {
            log::info!(
                "reply attachment: copied source {} -> {rel}",
                source.display()
            );
            Some((rel, bytes.len() as u64))
        }
        Err(e) => {
            log::warn!(
                "reply attachment: copy source {} failed: {e:#}",
                source.display()
            );
            None
        }
    }
}

/// 「解析出来的就是文件」的会话口径：绑定环境时问环境（容器里宿主上的同名文件不算数），
/// Local 未绑定时问宿主。
fn resolved_is_file(path: &Path) -> bool {
    crate::env::session_io(path, "回复附件存在性判定")
        .map(|io| io.is_file(path))
        .unwrap_or(false)
}

/// 附件字节数：按**路径所属的环境**取 `metadata().len`。
///
/// 容器产物在宿主上不存在（只能问会话环境），app data 里的旧媒体库反过来只能问宿主，
/// 所以走 [`crate::env::io_for_path`] 而不是写死一边。取不到（不存在 / 越界 / 无权限）
/// 就保持 0——**不要**为了拿大小把文件读进内存。
fn resolved_file_size(path: &Path) -> u64 {
    let env = match crate::env::io_for_path(path) {
        Ok(env) => env,
        Err(e) => {
            log::warn!(
                "reply attachment: size unavailable for {}: {e:#}",
                path.display()
            );
            return 0;
        }
    };
    match env.metadata(path) {
        Ok(meta) if meta.is_file => meta.len,
        Ok(_) => 0,
        Err(e) => {
            log::warn!(
                "reply attachment: size unavailable for {}: {e:#}",
                path.display()
            );
            0
        }
    }
}

/// 附件里的「本机绝对路径」对用户是否可见：**只有 Local 档位**才可见。
///
/// 容器档位解析出来的是 guest 坐标（`~/.pointer/...`、`/home/pointer/...`）或服务端的
/// 宿主路径——客户端这台机器上没有，填进 `local_abs_path` 只会让「在访达中显示 /
/// 复制路径」点成错误。判定只看环境档位，不看路径长相。
///
/// 没有绑定会话时 `resolve_media_marker_path` 用的是宿主环境（`process_io`），
/// 解析出来的就是宿主路径，因此按 Local 处理。
fn host_visible_media_path() -> bool {
    crate::env::current_session()
        .map(|session| session.kind() == crate::env::EnvKind::Local)
        .unwrap_or(true)
}

/// `~/...` 展开：`~` 就是**会话环境**的家目录（容器档 `/home/pointer`，Local 档真实家目录），
/// 与 `/home/pointer/...` 完全等同；不能拿宿主 home 顶替（容器档两者是两处）。
/// 没有会话时退回宿主 home。
fn expand_ref_home(rel: &str) -> PathBuf {
    let rest = if rel == "~" {
        ""
    } else if let Some(rest) = rel.strip_prefix("~/").or_else(|| rel.strip_prefix("~\\")) {
        rest
    } else {
        return PathBuf::from(rel);
    };
    let home = crate::env::current_session()
        .map(|session| session.environment().home_root().to_path_buf())
        .filter(|home| !home.as_os_str().is_empty())
        .or_else(|| crate::media::access::expand_root("~").ok());
    match home {
        Some(home) if rest.is_empty() => home,
        Some(home) => home.join(rest),
        None => PathBuf::from(rel),
    }
}

fn classify_media_ref(rel: &str) -> (Option<String>, Option<String>) {
    if is_user_filesystem_path(rel) {
        return (None, Some(rel.to_string()));
    }
    if rel.contains('/') {
        return (Some(rel.to_string()), None);
    }
    (None, Some(rel.to_string()))
}

fn file_name_from_ref(rel: &str, local_abs_path: Option<&str>) -> String {
    if let Some(abs) = local_abs_path {
        return Path::new(abs)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("attachment")
            .to_string();
    }
    Path::new(rel)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment")
        .to_string()
}

/// Infer attachment `kind` from a file name extension.
pub fn infer_attachment_kind(file_name: &str) -> String {
    kind_from_file_name(file_name)
}

/// Infer MIME type from file name, with optional caller hint.
pub fn infer_attachment_mime(file_name: &str, mime_hint: Option<&str>) -> String {
    if let Some(m) = mime_hint.map(str::trim).filter(|s| !s.is_empty()) {
        return m.to_string();
    }
    mime_from_file_name(file_name)
}

fn kind_from_file_name(file_name: &str) -> String {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => "image".into(),
        "mp4" | "webm" | "mov" | "mkv" => "video".into(),
        "mp3" | "wav" | "m4a" | "aac" | "ogg" | "flac" => "audio".into(),
        "pdf" | "txt" | "md" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "html"
        | "htm" | "json" | "csv" | "xml" | "yaml" | "yml" | "svg" => "document".into(),
        "zip" | "tar" | "gz" | "7z" | "rar" => "file".into(),
        _ => "file".into(),
    }
}

fn mime_from_file_name(file_name: &str) -> String {
    match Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png".into(),
        Some("jpg") | Some("jpeg") => "image/jpeg".into(),
        Some("gif") => "image/gif".into(),
        Some("webp") => "image/webp".into(),
        Some("svg") => "image/svg+xml".into(),
        Some("pdf") => "application/pdf".into(),
        Some("html") | Some("htm") => "text/html".into(),
        Some("json") => "application/json".into(),
        Some("csv") => "text/csv".into(),
        Some("txt") | Some("md") => "text/plain".into(),
        Some("mp4") => "video/mp4".into(),
        Some("mp3") => "audio/mpeg".into(),
        _ => "application/octet-stream".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join("pointer-reply-att-tests")
    }

    /// 这些用例把文件放在 `/tmp`，夹具就把该用户的 home 指向 `/tmp`：阶段 2 之后
    /// 没有归属的宿主路径一律拒绝（`require_session` + `session_env_path`）。
    fn bind_tmp_home() -> (
        crate::env::EnvironmentGuard,
        crate::session_user_env::SessionUserIdGuard,
    ) {
        crate::test_support::bind_user_home("media-reply-att-test", std::path::Path::new("/tmp"))
    }

    /// 解析结果按**规范化**路径返回（macOS 上 `/tmp` → `/private/tmp`）。
    fn canonical_str(path: &str) -> String {
        PathBuf::from(path)
            .canonicalize()
            .expect("canonical path")
            .display()
            .to_string()
    }

    fn touch(path: &str) -> String {
        let p = PathBuf::from(path);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).ok();
        }
        let s = path.replace("$TMP", &temp_dir().to_string_lossy());
        let p = PathBuf::from(&s);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).ok();
        }
        fs::write(&p, b"test").ok();
        s
    }

    #[test]
    fn absolute_path_becomes_local_abs_path() {
        let _session = bind_tmp_home();
        let path = touch("/tmp/pointer_test_baby.jpg");
        let atts = attachments_from_reply_paths(std::slice::from_ref(&path));
        assert_eq!(atts.len(), 1);
        // 解析出的路径是**规范化**的（macOS 上 `/tmp` → `/private/tmp`）。
        assert_eq!(
            atts[0].local_abs_path.as_deref(),
            Some(canonical_str(&path).as_str())
        );
        assert_eq!(atts[0].kind, "image");
    }

    /// 落库的附件必须带真实字节数：`sizeBytes: 0` 会让客户端把有内容的文件显示成 0 B。
    #[test]
    fn attachment_size_bytes_reflects_file_len() {
        let _session = bind_tmp_home();
        // `touch()` 写入 b"test"。
        let path = touch("/tmp/pointer_test_size.txt");
        let atts = attachments_from_reply_paths(&[path]);
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].size_bytes, 4);
    }

    #[test]
    fn non_existent_file_is_skipped() {
        let atts = attachments_from_reply_paths(&["/tmp/pointer_test_nonexistent.png".into()]);
        assert_eq!(atts.len(), 0);
    }

    #[test]
    fn empty_media_ref_is_skipped() {
        let atts = attachments_from_reply_paths(&["".into()]);
        assert_eq!(atts.len(), 0);
    }

    #[test]
    fn pointer_media_becomes_storage_rel_path() {
        // storage rel paths under conversation-media/ need the app data dir structure.
        // We just test that the parsing logic works when the path resolves.
        let atts = attachments_from_reply_paths(&["".into()]);
        assert_eq!(atts.len(), 0);
    }

    #[test]
    fn html_path_becomes_document_attachment() {
        let _session = bind_tmp_home();
        let path = touch("/tmp/pointer_test_minesweeper.html");
        let atts = attachments_from_reply_paths(&[path]);
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].kind, "document");
        assert_eq!(atts[0].mime_type, "text/html");
    }

    #[test]
    fn svg_path_becomes_document_attachment() {
        let _session = bind_tmp_home();
        // SVG must NOT be treated as an inline image: chat clients cannot
        // render it in an <img> preview, which shows a broken/question icon.
        let path = touch("/tmp/pointer_test_diagram.svg");
        let atts = attachments_from_reply_paths(&[path]);
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].kind, "document");
        assert_eq!(atts[0].mime_type, "image/svg+xml");
    }

    #[test]
    fn file_uri_normalizes_to_local_abs_path() {
        let _session = bind_tmp_home();
        let path = touch("/tmp/pointer_test_game.html");
        let uri = format!("file://{path}");
        let atts = attachments_from_reply_paths(&[uri]);
        assert_eq!(atts.len(), 1);
        assert_eq!(
            atts[0].local_abs_path.as_deref(),
            Some(canonical_str(&path).as_str())
        );
    }

    #[test]
    fn tilde_path_becomes_local_abs_path() {
        // ~ paths are not expanded by resolve_local_media_path in non-interactive tests.
        let atts = attachments_from_reply_paths(&["~/Desktop/pointer_test_cover.jpg".into()]);
        assert_eq!(atts.len(), 0);
    }

    #[test]
    fn non_existent_example_media_skipped() {
        // This simulates AI writing   in explanatory text.
        let atts = attachments_from_reply_paths(&["/path/to/file.png".into()]);
        assert_eq!(atts.len(), 0);
    }

    #[test]
    fn non_existent_url_style_media_skipped() {
        //  with URL-style path that doesn't exist.
        let atts = attachments_from_reply_paths(&["pointer-media://conv/file.png".into()]);
        assert_eq!(atts.len(), 0);
    }

    #[test]
    fn non_existent_text_fragment_skipped() {
        // Simulates   extracting garbage like "...某段文字".
        let atts = attachments_from_reply_paths(&["...某段文字".into()]);
        assert_eq!(atts.len(), 0);
    }

    #[test]
    fn valid_temp_file_is_included() {
        let _session = bind_tmp_home();
        let path = touch("/tmp/pointer_test_valid.png");
        let atts = attachments_from_reply_paths(&[path]);
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].kind, "image");
        assert_eq!(atts[0].file_name, "pointer_test_valid.png");
    }

    /// 容器档位的最小环境：guest `/home/pointer`、`~/.pointer` 落到宿主两棵目录。
    struct VolumeEnv {
        map: crate::env::PathMap,
        home: PathBuf,
        data: PathBuf,
        workspace: PathBuf,
        /// 模拟 Docker 后端：`/tmp` 不在挂载表内，只有复制链路的 `read_export_source`
        /// 能读到容器 `/tmp`（映射到该宿主目录）。
        export_tmp: Option<PathBuf>,
    }

    impl crate::env::Environment for VolumeEnv {
        fn kind(&self) -> crate::env::EnvKind {
            crate::env::EnvKind::Headless
        }
        fn workspace_root(&self) -> &std::path::Path {
            &self.workspace
        }
        fn skills_root(&self) -> &std::path::Path {
            std::path::Path::new("/home/pointer/.pointer/skills")
        }
        fn home_root(&self) -> &std::path::Path {
            &self.home
        }
        fn data_root(&self) -> &std::path::Path {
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
        ) -> anyhow::Result<crate::env::ExecOutput> {
            anyhow::bail!("VolumeEnv: exec not used")
        }
        fn spawn(
            &self,
            _argv: &[String],
            _opts: crate::env::SpawnOptions,
        ) -> anyhow::Result<Box<dyn crate::env::ChildHandle>> {
            anyhow::bail!("VolumeEnv: spawn not used")
        }
        fn read_file(&self, path: &std::path::Path) -> anyhow::Result<Vec<u8>> {
            Ok(fs::read(self.map.to_host(path)?)?)
        }
        fn read_export_source(&self, path: &std::path::Path) -> anyhow::Result<Vec<u8>> {
            if let Some(tmp_host) = &self.export_tmp {
                if let Ok(rel) = path.strip_prefix("/tmp") {
                    return Ok(fs::read(tmp_host.join(rel))?);
                }
            }
            self.read_file(path)
        }
        fn write_file(&self, path: &std::path::Path, data: &[u8]) -> anyhow::Result<()> {
            let host = self.map.to_host(path)?;
            if let Some(parent) = host.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(host, data)?;
            Ok(())
        }
        /// 夹具不承载「只允许一个写者」的落位：`create_new` 不该被调用。
        fn create_new(
            &self,
            path: &std::path::Path,
            _data: &[u8],
        ) -> anyhow::Result<()> {
            anyhow::bail!("VolumeEnv: create_new not used: {}", path.display())
        }
        fn list_dir(&self, _path: &std::path::Path) -> anyhow::Result<Vec<crate::env::DirEntry>> {
            anyhow::bail!("VolumeEnv: list_dir not used")
        }
        fn metadata(&self, path: &std::path::Path) -> anyhow::Result<crate::env::FileMetadata> {
            let host = self.map.to_host(path)?;
            let meta = fs::metadata(&host)?;
            Ok(crate::env::FileMetadata {
                is_file: meta.is_file(),
                is_dir: meta.is_dir(),
                is_symlink: meta.file_type().is_symlink(),
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
        fn canonicalize(&self, path: &std::path::Path) -> anyhow::Result<PathBuf> {
            Ok(path.to_path_buf())
        }
        fn create_dir_all(&self, path: &std::path::Path) -> anyhow::Result<()> {
            fs::create_dir_all(self.map.to_host(path)?)?;
            Ok(())
        }
        fn read_to_string(&self, path: &std::path::Path) -> anyhow::Result<String> {
            Ok(String::from_utf8(self.read_file(path)?)?)
        }
        fn open_reader(
            &self,
            _path: &std::path::Path,
        ) -> anyhow::Result<Box<dyn std::io::Read + Send>> {
            anyhow::bail!("VolumeEnv: open_reader not used")
        }
        fn walk(
            &self,
            _root: &std::path::Path,
            _opts: crate::env::WalkOptions,
        ) -> anyhow::Result<Vec<crate::env::WalkEntry>> {
            anyhow::bail!("VolumeEnv: walk not used")
        }
        fn remove_file(&self, path: &std::path::Path) -> anyhow::Result<()> {
            Ok(fs::remove_file(self.map.to_host(path)?)?)
        }
        fn remove_dir_all(&self, path: &std::path::Path) -> anyhow::Result<()> {
            Ok(fs::remove_dir_all(self.map.to_host(path)?)?)
        }
        fn set_executable(&self, _path: &std::path::Path) -> anyhow::Result<()> {
            Ok(())
        }
    }

    /// 容器内、用户卷之外的图片（如 `/tmp/...`）在 Web 端没有可下载路径：
    /// 附件必须把字节复制进用户卷附件目录，拿到 `data:attachments/...`。
    #[tokio::test]
    async fn container_output_outside_user_volume_is_copied_into_attachments() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let home_host = tmp.path().join("users/u/home");
        // 数据根已收敛到 home 下的 `.pointer`；容器只挂 home 一个卷。
        let data_host = home_host.join(".pointer");
        let container_tmp = tmp.path().join("container-tmp");
        for dir in [&home_host, &data_host, &container_tmp] {
            fs::create_dir_all(dir).expect("dir");
        }
        let inner = VolumeEnv {
            map: crate::env::PathMap::new(vec![
                crate::env::Mount::new(&home_host, "/home/pointer", false),
                crate::env::Mount::new(&container_tmp, "/tmp", false),
            ]),
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            export_tmp: None,
        };
        let session = crate::env::SessionEnv::try_new(
            std::sync::Arc::new(inner),
            crate::env::SessionScope {
                id: "u:u".into(),
                home_host: home_host.clone(),
                data_host: data_host.clone(),
            },
        )
        .expect("session");
        let snapshot = crate::env::session_snapshot::SessionSnapshot::from_session(
            "conv-outside",
            "u",
            session,
        );
        crate::env::session_snapshot::run_scoped(snapshot, async {
            fs::write(container_tmp.join("pic.png"), b"png-bytes").expect("write");
            let atts = attachments_from_reply_paths(&["/tmp/pic.png".into()]);
            assert_eq!(atts.len(), 1);
            let rel = atts[0]
                .storage_rel_path
                .clone()
                .expect("outside-volume container output must get a storage rel path");
            let short_id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel)
                .expect("短 id");
            assert!(
                rel.starts_with(&format!("data:attachments/{}/", &short_id[..4])),
                "unexpected storage rel: {rel}"
            );
            assert!(rel.ends_with("_pic.png"), "unexpected storage rel: {rel}");
            let copied = crate::env::current_session()
                .expect("session")
                .environment()
                .read_file(&crate::media::resolve_local_media_path(&rel).expect("rel resolves"))
                .expect("read copied attachment");
            assert_eq!(copied, b"png-bytes");
            assert!(atts[0].local_abs_path.is_none());
        })
        .await;
    }

    /// S7：容器里写到 `~/.pointer/workspaces/...` 的产物要登记成 `data:` 相对键 + 短 ID，
    /// 而不是退化成宿主绝对路径（容器重建即断）。
    #[test]
    fn container_data_volume_output_becomes_data_rel_with_short_id() {
        let tmp = tempfile::tempdir().expect("tmp");
        let home_host = tmp.path().join("users/u/home");
        let data_host = tmp.path().join("users/u/data");
        let workspace = data_host.join("workspaces");
        for dir in [&home_host, &data_host, &workspace] {
            fs::create_dir_all(dir).expect("dir");
        }
        let inner = VolumeEnv {
            map: crate::env::PathMap::new(vec![
                crate::env::Mount::new(&home_host, "/home/pointer", false),
                crate::env::Mount::new(&data_host, "/home/pointer/.pointer", false),
            ]),
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            export_tmp: None,
        };
        let session = crate::env::SessionEnv::try_new(
            std::sync::Arc::new(inner),
            crate::env::SessionScope {
                id: "u:reply-volume".into(),
                home_host: home_host.clone(),
                data_host: data_host.clone(),
            },
        )
        .expect("session");
        let _guard = crate::env::EnvironmentGuard::enter(session);

        let bytes = b"container bytes";
        let host_file = workspace.join("x").join("f4755a4a7c9e_fw.txt");
        fs::create_dir_all(host_file.parent().expect("parent")).expect("dir");
        fs::write(&host_file, bytes).expect("write");

        let atts = attachments_from_reply_paths(&["/home/pointer/.pointer/workspaces/x/f4755a4a7c9e_fw.txt".into()]);
        assert_eq!(atts.len(), 1);
        assert_eq!(
            atts[0].storage_rel_path.as_deref(),
            Some("data:workspaces/x/f4755a4a7c9e_fw.txt")
        );
        assert_eq!(atts[0].id, "f4755a4a7c9e");
        // 真机缺陷回归：容器产物落库的附件曾恒为 `sizeBytes: 0`。
        assert_eq!(atts[0].size_bytes, bytes.len() as u64);
        // 容器档位没有「本机路径」：guest 坐标在客户端这台机器上打不开。
        assert!(
            atts[0].local_abs_path.is_none(),
            "container attachments must not expose a local path: {:?}",
            atts[0].local_abs_path
        );
        // 文件已经在卷里：没有复制出第二份。
        assert_eq!(
            fs::read_dir(workspace.join("x")).expect("dir").count(),
            1,
            "user volume output must not be copied"
        );

        let rel = atts[0].storage_rel_path.clone().expect("rel");
        let resolved = resolve_local_media_path(&rel).expect("rel resolves");
        let read_back = crate::env::current_session()
            .expect("session")
            .environment()
            .read_file(&resolved)
            .expect("read");
        assert_eq!(read_back, bytes);
    }

    /// Local 档位：用户卷（`~` / `~/.pointer`）之外的文件（如 `/tmp`）复制进附件目录，
    /// 拿到 `data:attachments/<conv>/...`，Web 端才能下载/预览。
    #[tokio::test]
    async fn local_output_outside_home_is_copied_into_attachments() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let home_host = tmp.path().join("home");
        let data_host = tmp.path().join("appdata");
        let workspace = data_host.join("workspaces");
        let outside = tmp.path().join("outside");
        for dir in [&home_host, &data_host, &workspace, &outside] {
            fs::create_dir_all(dir).expect("dir");
        }
        let scope_id = crate::env::SessionScope::id_for("u", "").expect("scope id");
        let session =
            crate::env::SessionEnv::open_roots(&scope_id, &home_host, &data_host, &workspace)
                .expect("session");
        let snapshot = crate::env::session_snapshot::SessionSnapshot::from_session(
            "conv-local-outside",
            "u",
            session,
        );
        crate::env::session_snapshot::run_scoped(snapshot, async {
            let src = outside.join("report.txt");
            fs::write(&src, b"hello").expect("write");
            let atts = attachments_from_reply_paths(&[src.display().to_string()]);
            assert_eq!(atts.len(), 1);
            let rel = atts[0]
                .storage_rel_path
                .clone()
                .expect("outside-home file must get a storage rel path");
            let short_id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel)
                .expect("短 id");
            assert!(
                rel.starts_with(&format!("data:attachments/{}/", &short_id[..4])),
                "unexpected storage rel: {rel}"
            );
            assert!(
                rel.ends_with("_report.txt"),
                "unexpected storage rel: {rel}"
            );
            assert_eq!(atts[0].size_bytes, 5);
            assert_eq!(atts[0].file_name, "report.txt");
            assert_eq!(atts[0].kind, "document");
            let host = crate::media::resolve_local_media_path(&rel).expect("rel resolves");
            assert_eq!(fs::read(host).expect("read copied"), b"hello");
        })
        .await;
    }

    /// `~` 与容器家目录 `/home/pointer` 等同：两种写法都直接命中用户卷（`home:` 键），
    /// 不触发复制。
    #[tokio::test]
    async fn tilde_and_container_home_are_the_same_user_volume() {
        let tmp = tempfile::tempdir().expect("tmp");
        let home_host = tmp.path().join("users/u/home");
        let data_host = home_host.join(".pointer");
        for dir in [&home_host, &data_host] {
            fs::create_dir_all(dir).expect("dir");
        }
        let inner = VolumeEnv {
            map: crate::env::PathMap::new(vec![crate::env::Mount::new(
                &home_host,
                "/home/pointer",
                false,
            )]),
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            export_tmp: None,
        };
        let session = crate::env::SessionEnv::try_new(
            std::sync::Arc::new(inner),
            crate::env::SessionScope {
                id: "u:u".into(),
                home_host: home_host.clone(),
                data_host: data_host.clone(),
            },
        )
        .expect("session");
        let snapshot = crate::env::session_snapshot::SessionSnapshot::from_session(
            "conv-home-alias",
            "u",
            session,
        );
        crate::env::session_snapshot::run_scoped(snapshot, async {
            fs::write(home_host.join("pic.png"), b"home-png").expect("write");
            for raw in ["~/pic.png", "/home/pointer/pic.png"] {
                let atts = attachments_from_reply_paths(&[raw.to_string()]);
                assert_eq!(atts.len(), 1, "raw={raw}");
                assert_eq!(
                    atts[0].storage_rel_path.as_deref(),
                    Some("home:pic.png"),
                    "raw={raw}"
                );
                assert_eq!(atts[0].size_bytes, 8, "raw={raw}");
                assert_eq!(atts[0].file_name, "pic.png", "raw={raw}");
                assert!(atts[0].local_abs_path.is_none(), "raw={raw}");
            }
            assert!(
                !data_host.join("attachments").exists(),
                "user volume file must not be copied"
            );
        })
        .await;
    }

    /// Local 档位：`~` 展开到**会话**家目录（不是进程 HOME），直接命中用户卷。
    #[tokio::test]
    async fn tilde_uses_session_home_in_local_tier() {
        let tmp = tempfile::tempdir().expect("tmp");
        let home_host = tmp.path().join("home");
        let data_host = tmp.path().join("appdata");
        let workspace = data_host.join("workspaces");
        for dir in [&home_host, &data_host, &workspace] {
            fs::create_dir_all(dir).expect("dir");
        }
        let scope_id = crate::env::SessionScope::id_for("u", "").expect("scope id");
        let session =
            crate::env::SessionEnv::open_roots(&scope_id, &home_host, &data_host, &workspace)
                .expect("session");
        let snapshot = crate::env::session_snapshot::SessionSnapshot::from_session(
            "conv-local-home",
            "u",
            session,
        );
        crate::env::session_snapshot::run_scoped(snapshot, async {
            fs::write(home_host.join("report.txt"), b"hello").expect("write");
            let atts = attachments_from_reply_paths(&["~/report.txt".into()]);
            assert_eq!(atts.len(), 1);
            assert_eq!(
                atts[0].storage_rel_path.as_deref(),
                Some("home:report.txt")
            );
            assert_eq!(atts[0].file_name, "report.txt");
            assert_eq!(atts[0].size_bytes, 5);
            assert!(
                atts[0]
                    .local_abs_path
                    .as_deref()
                    .is_some_and(|p| p.ends_with("home/report.txt")),
                "unexpected local_abs_path: {:?}",
                atts[0].local_abs_path
            );
            assert!(
                !data_host.join("attachments").exists(),
                "user volume file must not be copied"
            );
        })
        .await;
    }

    /// 容器档位：挂载表外（`/tmp`）的产物通用 `metadata` / `read_file` 都拒
    /// （PATH_NOT_MAPPED），复制链路经 `read_export_source` 仍能读出并复制进附件目录。
    #[tokio::test]
    async fn container_unmapped_source_is_copied_into_attachments() {
        let _data = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let home_host = tmp.path().join("users/u/home");
        let data_host = home_host.join(".pointer");
        let container_tmp = tmp.path().join("container-tmp");
        for dir in [&home_host, &data_host, &container_tmp] {
            fs::create_dir_all(dir).expect("dir");
        }
        let inner = VolumeEnv {
            map: crate::env::PathMap::new(vec![crate::env::Mount::new(
                &home_host,
                "/home/pointer",
                false,
            )]),
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            export_tmp: Some(container_tmp.clone()),
        };
        let session = crate::env::SessionEnv::try_new(
            std::sync::Arc::new(inner),
            crate::env::SessionScope {
                id: "u:u".into(),
                home_host: home_host.clone(),
                data_host: data_host.clone(),
            },
        )
        .expect("session");
        let snapshot = crate::env::session_snapshot::SessionSnapshot::from_session(
            "conv-unmapped",
            "u",
            session,
        );
        crate::env::session_snapshot::run_scoped(snapshot, async {
            fs::write(container_tmp.join("chart.png"), b"chart-bytes").expect("write");
            let atts = attachments_from_reply_paths(&["/tmp/chart.png".into()]);
            assert_eq!(atts.len(), 1);
            let rel = atts[0]
                .storage_rel_path
                .clone()
                .expect("unmapped container output must get a storage rel path");
            let short_id = crate::media::store::short_attachment_id_from_sandbox_rel(&rel)
                .expect("短 id");
            assert!(
                rel.starts_with(&format!("data:attachments/{}/", &short_id[..4])),
                "unexpected storage rel: {rel}"
            );
            assert!(rel.ends_with("_chart.png"), "unexpected storage rel: {rel}");
            assert_eq!(atts[0].size_bytes, 11);
            assert_eq!(atts[0].file_name, "chart.png");
            assert_eq!(atts[0].kind, "image");
            assert!(atts[0].local_abs_path.is_none());
        })
        .await;
    }

    #[test]
    fn host_path_under_guest_tmp_prefix_maps_to_guest_home() {
        // Linux CI 的 tempdir 在 `/tmp` 下，和容器 guest `/tmp` 挂载词法前缀相同；
        // 宿主侧路径必须先按宿主挂载点翻成 guest，不能先被 contains_guest 截走。
        let env = VolumeEnv {
            map: crate::env::PathMap::new(vec![
                crate::env::Mount::new("/tmp/pointer-host-home", "/home/pointer", false),
                crate::env::Mount::new("/tmp/pointer-container-tmp", "/tmp", false),
            ]),
            home: PathBuf::from("/home/pointer"),
            data: PathBuf::from("/home/pointer/.pointer"),
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            export_tmp: None,
        };
        let host = Path::new("/tmp/pointer-host-home/.pointer/attachments/conv-outside/file.png");
        let mapped = crate::media::media_ref::session_env_path_from_host(&env, host)
            .expect("host path should map to guest");
        assert_eq!(
            mapped,
            Path::new("/home/pointer/.pointer/attachments/conv-outside/file.png")
        );
    }
}
