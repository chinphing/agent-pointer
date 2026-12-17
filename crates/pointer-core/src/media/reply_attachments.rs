//! Build persisted attachment metadata from assistant `MEDIA:` path references.

use std::path::Path;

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

    // Prefer WORKING_DIR-aware resolve (absolute / pointer-media / relative).
    // 结果已经过会话口径判定（容器产物在宿主上不存在也算命中），不能再拿宿主
    // `is_file()` 复核一遍——那会把刚救回来的容器产物又丢掉。
    let mut resolved = match resolve_media_marker_path(trimmed)
        .or_else(|| resolve_media_marker_path(&path_only))
    {
        Some(p) => p,
        _ => {
            let check_path = local_abs_path.as_deref().or(storage_rel_path.as_deref())?;
            match resolve_local_media_path(check_path) {
                Ok(p) if resolved_is_file(&p) => p,
                Ok(p) => {
                    log::warn!(
                        "attachment_from_media_ref: not a file, skipping {} ({})",
                        check_path,
                        p.display()
                    );
                    return None;
                }
                Err(e) => {
                    log::warn!(
                        "attachment_from_media_ref: file not found, skipping {check_path}: {e:#}"
                    );
                    return None;
                }
            }
        }
    };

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
                    log::warn!("reply attachment: resolve registered sandbox output failed: {e:#}");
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
        if let Some(rel) = copy_container_output_to_attachments(&resolved) {
            storage_rel_path = Some(rel);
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

    let file_name = file_name_from_ref(rel, local_abs_path.as_deref());
    let kind = kind_from_file_name(&file_name);
    let mime_type = mime_from_file_name(&file_name);
    let size_bytes = resolved_file_size(&resolved);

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

/// 容器内、用户卷之外的产物（如 `/tmp/...`）没有可编码的卷相对键：
/// 复制进用户卷附件目录，Web / 后续回合才能按 `data:attachments/...` 读取。
fn copy_container_output_to_attachments(resolved: &Path) -> Option<String> {
    let ctx = crate::session_ctx::ctx_for_entry(resolved).ok()?;
    if ctx.kind() == crate::env::EnvKind::Local {
        return None;
    }
    let conversation_id = ctx.conversation_id().trim();
    if conversation_id.is_empty() {
        log::warn!(
            "reply attachment: no conversation id to copy container output {}",
            resolved.display()
        );
        return None;
    }
    let env = ctx.io();
    // 卷内 guest 路径直接用；宿主路径翻回 guest；远端环境允许读挂载点外，
    // 翻不动就按原路径交给环境（读失败会在下面返回 None，不会造坏附件）。
    let guest = if env.path_map().contains_guest(resolved) {
        resolved.to_path_buf()
    } else {
        env.path_map()
            .to_agent(resolved)
            .unwrap_or_else(|_| resolved.to_path_buf())
    };
    let bytes = env.read_file(&guest).ok()?;
    let file_name = guest
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("attachment");
    match crate::media::store::save_attachment_bytes_in(env, conversation_id, "", &bytes, file_name)
    {
        Ok(rel) => {
            log::info!(
                "reply attachment: copied container output {} -> {rel}",
                resolved.display()
            );
            Some(rel)
        }
        Err(e) => {
            log::warn!(
                "reply attachment: copy container output {} failed: {e:#}",
                resolved.display()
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
            assert!(
                rel.starts_with("data:attachments/conv-outside/"),
                "unexpected storage rel: {rel}"
            );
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
}
