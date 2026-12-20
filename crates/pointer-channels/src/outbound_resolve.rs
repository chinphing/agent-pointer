//! 出站媒体路径引用 → 可读本地文件。

use anyhow::{Context, Result};
use pointer_core::env::{Environment, EnvKind};
use pointer_core::env::session_snapshot::SessionSnapshot;
use pointer_core::media::media_marker::split_attachment_id_query;
use pointer_core::media::path_hint::MEDIA_URI_SCHEME;
use pointer_core::media::public_download::{
    configured_ttl_secs, issue_download_token, PUBLIC_DOWNLOAD_MAX_BYTES,
};
use pointer_core::media::resolve::{is_storage_rel_path, resolve_local_media_path};
use pointer_core::media::store::{
    app_data_media_rel_from_abs, is_app_data_subtree_rel, path_is_under_app_data,
};
use pointer_core::media::is_user_filesystem_path;
use pointer_core::media::{is_video_file_name, video::remux_video_faststart};

use crate::config::resolve_im_public_base_url;

use crate::media::attachment::{
    channel_media_max_bytes, enforce_max_bytes_for_kind, guess_mime_from_bytes,
    CHANNEL_MEDIA_MAX_BYTES,
};
use crate::traits::OutboundMedia;

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Outbound kind hint for size limits (video uses Composer OSS ceiling).
fn outbound_media_kind(mime_type: &str, file_name: &str) -> &'static str {
    let mime = mime_type.trim().to_ascii_lowercase();
    if mime.starts_with("video/") || is_video_file_name(file_name) {
        "video"
    } else {
        "file"
    }
}

/// MP4/MOV containers benefit from `-movflags +faststart`; other video types are skipped.
fn should_remux_for_im_preview(mime_type: &str, file_name: &str) -> bool {
    let lower = file_name.to_ascii_lowercase();
    matches!(mime_type, "video/mp4" | "video/quicktime")
        || lower.ends_with(".mp4")
        || lower.ends_with(".mov")
}

/// WeCom (and most IM bots) reject ordinary file uploads above ~20 MB (`errcode=40006`).
/// Keep IM direct-send under this ceiling; larger files use a signed public download URL.
pub const IM_DIRECT_SEND_MAX_BYTES: usize = 20 * 1024 * 1024;

/// Max bytes for IM **direct** media upload (platform attachment). Larger files use a
/// signed public download URL instead. Capped at [`IM_DIRECT_SEND_MAX_BYTES`] so WeCom
/// does not accept a 21 MB file into upload_init and then fail with 40006.
fn im_direct_send_max_bytes(kind: &str, file_name: &str, mime_type: &str) -> usize {
    let full = channel_media_max_bytes(kind, file_name, mime_type);
    full.min(IM_DIRECT_SEND_MAX_BYTES)
        .min(CHANNEL_MEDIA_MAX_BYTES)
}

pub struct ResolvedOutboundMedia {
    pub media: OutboundMedia,
}

/// How to deliver one outbound media ref on IM channels.
#[derive(Debug)]
pub enum ImOutboundMediaDelivery {
    /// Upload bytes as a native IM attachment.
    Direct(OutboundMedia),
    /// File too large for IM upload; send a time-limited HTTPS download link instead.
    DownloadLink {
        url: String,
        file_name: String,
        size_bytes: u64,
    },
}

pub fn resolve_outbound_media(
    raw: &str,
    env: &Arc<dyn Environment>,
) -> Result<ResolvedOutboundMedia> {
    let prepared = prepare_outbound_file(raw, env)?;
    enforce_max_bytes_for_kind(
        &prepared.bytes,
        "outbound media",
        &prepared.kind,
        &prepared.file_name,
        &prepared.mime_type,
    )?;
    let bytes = maybe_remux(
        prepared.bytes,
        &prepared.mime_type,
        &prepared.file_name,
        env,
    );
    Ok(ResolvedOutboundMedia {
        media: OutboundMedia {
            file_name: prepared.file_name,
            mime_type: prepared.mime_type,
            bytes,
            local_path: Some(prepared.path),
        },
    })
}

/// Resolve media for IM: direct upload when small enough, else signed public download URL.
pub fn resolve_im_outbound_media(
    raw: &str,
    env: &Arc<dyn Environment>,
) -> Result<ImOutboundMediaDelivery> {
    let prepared = prepare_outbound_file(raw, env)?;
    let direct_max = im_direct_send_max_bytes(&prepared.kind, &prepared.file_name, &prepared.mime_type);
    if prepared.bytes.len() <= direct_max {
        let bytes = maybe_remux(
            prepared.bytes,
            &prepared.mime_type,
            &prepared.file_name,
            env,
        );
        return Ok(ImOutboundMediaDelivery::Direct(OutboundMedia {
            file_name: prepared.file_name,
            mime_type: prepared.mime_type,
            bytes,
            local_path: Some(prepared.path),
        }));
    }

    if prepared.bytes.len() as u64 > PUBLIC_DOWNLOAD_MAX_BYTES {
        anyhow::bail!(
            "outbound media exceeds public download limit ({} MB)",
            PUBLIC_DOWNLOAD_MAX_BYTES / (1024 * 1024)
        );
    }
    if resolve_im_public_base_url().is_none() {
        anyhow::bail!(
            "outbound media exceeds IM direct limit ({} MB) and no public URL is configured \
             (set POINTER_SERVER_PUBLIC_URL or channels publicBaseUrl); cannot issue download link",
            direct_max / (1024 * 1024)
        );
    }
    let path_for_token = token_path_for(&prepared, env.as_ref());
    let token = issue_download_token(
        &path_for_token,
        Some(&prepared.file_name),
        configured_ttl_secs(),
    )
    .with_context(|| format!("issue public download token for {}", prepared.file_name))?;
    let base = resolve_im_public_base_url().expect("checked above");
    let url = format!(
        "{base}/api/media/public-download?token={}",
        urlencoding::encode(&token)
    );
    log::info!(
        "im outbound media oversized path={} bytes={} -> public download link",
        prepared.path.display(),
        prepared.bytes.len()
    );
    Ok(ImOutboundMediaDelivery::DownloadLink {
        url,
        file_name: prepared.file_name,
        size_bytes: prepared.bytes.len() as u64,
    })
}

/// Force a public download link for an already-resolved path (upload failure fallback).
pub fn try_im_download_link_for_path(
    raw: &str,
    env: &Arc<dyn Environment>,
) -> Result<ImOutboundMediaDelivery> {
    let prepared = prepare_outbound_file(raw, env)?;
    if prepared.bytes.len() as u64 > PUBLIC_DOWNLOAD_MAX_BYTES {
        anyhow::bail!(
            "outbound media exceeds public download limit ({} MB)",
            PUBLIC_DOWNLOAD_MAX_BYTES / (1024 * 1024)
        );
    }
    let Some(base) = resolve_im_public_base_url() else {
        anyhow::bail!(
            "no public URL configured (set POINTER_SERVER_PUBLIC_URL or channels publicBaseUrl)"
        );
    };
    let path_for_token = token_path_for(&prepared, env.as_ref());
    let token = issue_download_token(
        &path_for_token,
        Some(&prepared.file_name),
        configured_ttl_secs(),
    )
    .with_context(|| format!("issue public download token for {}", prepared.file_name))?;
    let url = format!(
        "{base}/api/media/public-download?token={}",
        urlencoding::encode(&token)
    );
    log::info!(
        "im outbound media upload-fallback path={} bytes={} -> public download link",
        prepared.path.display(),
        prepared.bytes.len()
    );
    Ok(ImOutboundMediaDelivery::DownloadLink {
        url,
        file_name: prepared.file_name,
        size_bytes: prepared.bytes.len() as u64,
    })
}

struct PreparedOutboundFile {
    path: std::path::PathBuf,
    file_name: String,
    mime_type: String,
    kind: String,
    bytes: Vec<u8>,
}

/// 签发下载 token 时用的路径：必须是**宿主能打开**的形态。
///
/// 容器档位下 [`PreparedOutboundFile::path`] 是 guest 坐标（`~/.pointer/...`），宿主上
/// 根本不存在；签发端（`public_download::locate_for_issue`）只认宿主绝对路径或用户
/// 卷编码，拿 guest 坐标去签只会落到「文件不存在」。这里按档位选形态：
///
/// 1. 非 Local 档位：经环境路径表把 guest 路径翻回宿主路径（同一块数据卷，宿主可读）；
/// 2. Local 档位：口径不变——app data rel（`generated-media/…` 等）优先，退化为绝对路径。
///
/// 不用 `data:` / `home:` 会话相对路径签：签发端那条分支要求当前线程/任务绑定了
/// 会话环境，而 IM 出站跑在 dispatch 的 `collect` 循环里（回合快照作用域之外），
/// 走那条路只会把「文件不存在」换成「缺少当前用户的执行环境」。
///
/// 不在这里 canonicalize guest 路径，也不拿宿主上的同名文件顶替：翻不出映射就保留
/// 原样，让签发端如实报错。
fn token_path_for(prepared: &PreparedOutboundFile, env: &dyn Environment) -> String {
    if env.kind() != EnvKind::Local {
        if let Ok(host) = env.path_map().to_host(&prepared.path) {
            return host.display().to_string();
        }
    }
    app_data_media_rel_from_abs(&prepared.path)
        .unwrap_or_else(|| prepared.path.display().to_string())
}

/// 出站媒体的最小读取面：目录判定 + 读字节。
///
/// 抽成一层薄接口是为了让「容器档位读 guest 路径」能被单测覆盖：真实的
/// [`Environment`] 有二十多个方法，用例里不值得整套伪造。
trait OutboundMediaIo {
    fn is_dir(&self, path: &Path) -> bool;
    fn read(&self, path: &Path) -> Result<Vec<u8>>;
}

/// 出站媒体该用哪个环境：**调用方显式解析**，不在读取层按线程本地猜。
///
/// 有会话就按会话环境（沙箱档位下附件在容器里，宿主 `std::fs` 读不到）；没有会话
/// 优先使用显式会话快照（IM 出站 / cron 交付会 `run_scoped` 恢复）；没有快照时
/// 再按 conversation_id 找会话环境，最后回落到宿主环境。
pub fn outbound_media_env(conversation_id: Option<&str>) -> Arc<dyn Environment> {
    if let Some(session) = pointer_core::env::current_session() {
        return session.environment();
    }
    conversation_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .and_then(pointer_core::env::session_env::env_for_conversation)
        .unwrap_or_else(pointer_core::env::host_env)
}

/// 为 IM 出站恢复会话快照，让 `MEDIA:` 解析和媒体读取都能按会话环境执行。
///
/// IM 回合出站（`collect` / `finish`）和 cron 交付跑在回合快照之外；没有快照时
/// `split_reply_media` 会把 guest 路径判成不可解析，原样当文本发出去。
pub fn outbound_media_snapshot(
    conversation_id: &str,
    workspace_root: &Path,
) -> Option<SessionSnapshot> {
    let conversation_id = conversation_id.trim();
    if conversation_id.is_empty() {
        return None;
    }
    let session = pointer_core::env::session_env::session_env_for_conversation(conversation_id)?;
    let workspace_root = if workspace_root.as_os_str().is_empty() {
        session.workspace_root().to_path_buf()
    } else {
        workspace_root.to_path_buf()
    };
    Some(SessionSnapshot::new(
        conversation_id,
        "",
        session,
        workspace_root,
    ))
}

/// 用工具上下文构造快照，供 `block_in_place` 之后仍需要会话环境的出站调用使用。
pub fn outbound_media_snapshot_from_ctx(
    ctx: &pointer_core::session_ctx::SessionCtx,
) -> Option<SessionSnapshot> {
    let session = pointer_core::env::SessionEnv::wrap(
        ctx.user_id(),
        ctx.conversation_id(),
        ctx.io_arc(),
    )
    .ok()?;
    Some(SessionSnapshot::new(
        ctx.conversation_id(),
        ctx.user_id(),
        session,
        ctx.workspace(),
    ))
}

/// 生产实现：**按环境档位**选读取面，不按路径长相猜。
///
/// 容器档位下 [`resolve_local_media_path`] 交回的是**环境内**路径（`~/.pointer/...`），
/// 宿主 `std::fs` 读不到，只能走会话环境；Local 档位（宿主直跑 / 用户树）才是宿主读。
///
/// 两条路径**不互相回落**：沙箱里读不到就报错，绝不拿同一个路径去问宿主——
/// 那会把「容器里没有」伪装成「宿主上也没有」，或者更糟：读到宿主上一个同名文件。
struct OutboundIo {
    env: Arc<dyn Environment>,
}

impl OutboundIo {
    fn new(env: &Arc<dyn Environment>) -> Self {
        Self {
            env: Arc::clone(env),
        }
    }

    /// 需要经环境读写的那份（非 Local 档位）。
    fn sandbox(&self) -> Option<&dyn Environment> {
        (self.env.kind() != EnvKind::Local).then(|| self.env.as_ref())
    }
}

impl OutboundMediaIo for OutboundIo {
    fn is_dir(&self, path: &Path) -> bool {
        match self.sandbox() {
            Some(env) => env.metadata(path).map(|meta| meta.is_dir).unwrap_or(false),
            None => path.is_dir(),
        }
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>> {
        match self.sandbox() {
            Some(env) => env.read_file(path).with_context(|| {
                format!("read outbound media from environment {}", path.display())
            }),
            None => Ok(std::fs::read(path)?),
        }
    }
}

fn prepare_outbound_file(
    raw: &str,
    env: &Arc<dyn Environment>,
) -> Result<PreparedOutboundFile> {
    let (rel, path) = resolve_outbound_target(raw)?;
    let io = OutboundIo::new(env);
    read_outbound_target(&io, &rel, path)
}

/// 解析出站引用 →（原始 rel，解析后的路径）。
///
/// 容器档位下这里拿到的是**环境内**路径（`~/.pointer/...`、`/home/pointer/...`），
/// 所以字节读取必须交给会话环境，不能拿它去问宿主。
fn resolve_outbound_target(raw: &str) -> Result<(String, PathBuf)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty media path");
    }

    let rel = trimmed
        .strip_prefix(MEDIA_URI_SCHEME)
        .map(str::trim)
        .unwrap_or(trimmed);
    let (rel, _) = split_attachment_id_query(rel);

    let path = resolve_local_media_path(&rel)
        .with_context(|| format!("resolve outbound media {trimmed}"))?;
    Ok((rel, path))
}

/// 读取已解析的出站文件：目录检查、可投递性、字节、MIME。
///
/// 字节来源由 `io` 按**环境档位**决定（Local → 宿主 fs；沙箱 → 会话环境），
/// 两条路径互不回落——`path` 可能是 guest 坐标，直接 `std::fs::read` 在容器档位
/// 必然失败，而拿宿主上的同名文件顶上则是更严重的错误。
fn read_outbound_target(
    io: &dyn OutboundMediaIo,
    rel: &str,
    path: PathBuf,
) -> Result<PreparedOutboundFile> {
    if io.is_dir(&path) {
        anyhow::bail!("outbound media path is a directory: {}", path.display());
    }
    if !is_deliverable_outbound_media(rel, &path) {
        anyhow::bail!(
            "outbound media path outside app data (server cannot deliver): {}",
            path.display()
        );
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment.bin")
        .to_string();
    let bytes = io
        .read(&path)
        .with_context(|| format!("read outbound media {}", path.display()))?;

    let mut mime_type = mime_guess::from_path(&file_name)
        .first()
        .map(|m| m.essence_str().to_string())
        .unwrap_or_else(|| "application/octet-stream".into());
    if mime_type == "application/octet-stream" {
        if let Some(m) = guess_mime_from_bytes(&bytes) {
            mime_type = m.into();
        }
    }

    let kind = outbound_media_kind(&mime_type, &file_name).to_string();
    log::info!(
        "outbound media prepared path={} bytes={} mime={}",
        path.display(),
        bytes.len(),
        mime_type
    );
    Ok(PreparedOutboundFile {
        path,
        file_name,
        mime_type,
        kind,
        bytes,
    })
}

/// faststart 重封装：**用调用方解析好的环境**，不按部署档位或「哪边有 ffmpeg」猜。
///
/// 容器档位下字节在容器里（guest 路径宿主上没有），ffmpeg 也得由**同一个环境**
/// 提供（镜像默认不装，媒体类技能自己装）——拿宿主环境去 remux 一个 guest 路径
/// 必然失败，还会把宿主 ffmpeg 拖进来做一次无意义的转封装。宿主档位由调用方
/// 传入宿主环境。
///
/// 环境里没有 ffmpeg 或 remux 失败 → 返回原字节（best-effort，不让发送失败）。
fn maybe_remux(
    bytes: Vec<u8>,
    mime_type: &str,
    file_name: &str,
    env: &Arc<dyn Environment>,
) -> Vec<u8> {
    // AI-generated videos often have the moov atom at the end, causing IM platforms
    // (Feishu, etc.) to show "0s" duration in previews. Remux with +faststart to move
    // the moov atom to the beginning — a fast stream-copy, no re-encoding.
    if should_remux_for_im_preview(mime_type, file_name) {
        remux_video_faststart(env, &bytes, file_name)
    } else {
        bytes
    }
}

/// App-managed rel paths are deliverable once resolved; workspace paths need an app-data check.
fn is_deliverable_outbound_media(rel: &str, path: &std::path::Path) -> bool {
    if is_user_filesystem_path(rel) {
        return true;
    }
    if is_app_data_subtree_rel(rel) || is_storage_rel_path(rel) {
        return true;
    }
    path_is_under_app_data(path)
}

/// Escape characters that would break a Markdown inline link label `[text](url)`.
fn escape_markdown_link_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

pub fn format_im_download_link_message(file_name: &str, size_bytes: u64, url: &str) -> String {
    let size_label = if size_bytes >= 1024 * 1024 {
        format!("{:.1} MB", size_bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (size_bytes / 1024).max(1))
    };
    let label = escape_markdown_link_label(file_name);
    format!("📎 [{label}]({url}) ({size_label})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pointer_core::media::path_hint::MEDIA_URI_SCHEME;
    use pointer_core::media::store::{
        is_app_data_subtree_rel, path_is_under_app_data, path_under_app_data, GENERATED_MEDIA_PREFIX,
        SESSION_SANDBOXES_PREFIX,
    };
    use pointer_core::storage::app_data_dir;
    use pointer_core::env::{
        Capabilities, ChildHandle, DirEntry, ExecOptions, ExecOutput, FileMetadata, PathMap,
        SpawnOptions, WalkEntry, WalkOptions,
    };
    use std::fs;

    #[test]
    fn rejects_empty_path() {
        assert!(resolve_outbound_media("", &pointer_core::env::host_env()).is_err());
    }

    #[test]
    fn rejects_traversal() {
        assert!(resolve_outbound_media("../secret.pdf", &pointer_core::env::host_env()).is_err());
    }

    #[test]
    fn resolves_file_uri_as_local_path() {
        // 用户路径要经过会话映射才能交付：没有会话时 `accept_host_media_path`
        // 直接拒绝。以前用 `std::env::temp_dir()` 且不绑会话，靠「宿主机上文件
        // 存在」偶然通过，Linux 上必挂。
        let tmp = tempfile::tempdir().expect("tempdir");
        let _session = pointer_core::env::EnvironmentGuard::enter(
            pointer_core::env::SessionEnv::open_roots(
                "outbound-file-uri",
                tmp.path(),
                tmp.path(),
                tmp.path(),
            )
            .expect("session"),
        );
        let file = tmp.path().join("hello.txt");
        std::fs::write(&file, b"hello").unwrap();
        let uri = format!("file://{}", file.display());
        let resolved = resolve_outbound_media(&uri, &pointer_core::env::host_env())
            .expect("resolve file uri");
        assert_eq!(resolved.media.bytes, b"hello");
    }

    #[test]
    fn resolves_pointer_media_generated_media_uri() {
        let root = app_data_dir().expect("app data dir");
        let rel = format!("{GENERATED_MEDIA_PREFIX}_outbound_test/conv/img.png");
        let file = root.join(&rel);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&file, b"png-bytes").unwrap();

        let raw = format!("{MEDIA_URI_SCHEME}{rel}");
        let resolved = resolve_outbound_media(&raw, &pointer_core::env::host_env())
            .expect("resolve generated media");
        assert_eq!(resolved.media.bytes, b"png-bytes");
        assert_eq!(resolved.media.file_name, "img.png");

        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir_all(root.join("generated-media/_outbound_test"));
    }

    #[test]
    fn app_data_subtree_helpers_classify_generated_and_sandbox_paths() {
        assert!(is_app_data_subtree_rel("generated-media/u/c/a.png"));
        assert!(is_app_data_subtree_rel("session-sandboxes/u/c/a.png"));
        assert!(!is_app_data_subtree_rel("conv-id/att.png"));
        assert!(!is_user_filesystem_path("generated-media/u/c/a.png"));
    }

    #[test]
    fn deliverable_trusts_app_data_subtree_and_storage_rel() {
        assert!(is_deliverable_outbound_media(
            "generated-media/u/c/a.png",
            std::path::Path::new("/tmp/not-checked-for-subtree"),
        ));
        assert!(is_deliverable_outbound_media(
            "user/conv/a.png",
            std::path::Path::new("/tmp/not-checked-for-storage-rel"),
        ));
        assert!(!is_deliverable_outbound_media(
            "workspace-only.png",
            std::path::Path::new(std::env::temp_dir().as_path()),
        ));
    }

    #[test]
    fn path_under_app_data_accepts_generated_media_file() {
        let root = app_data_dir().expect("app data dir");
        let rel = format!("{GENERATED_MEDIA_PREFIX}_path_test/u/c/a.png");
        let file = root.join(&rel);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&file, b"x").unwrap();

        assert!(path_under_app_data(&file).expect("check"));
        assert!(path_is_under_app_data(&file));
        assert!(is_deliverable_outbound_media(&rel, &file));

        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir_all(root.join("generated-media/_path_test"));
    }

    #[test]
    fn path_under_app_data_rejects_outside_temp_file() {
        let file = std::env::temp_dir().join(format!(
            "pointer-outside-app-data-{}.bin",
            uuid::Uuid::new_v4()
        ));
        fs::write(&file, b"x").unwrap();
        let under = path_under_app_data(&file).expect("check");
        assert!(!under);
        assert!(!path_is_under_app_data(&file));
        assert!(!is_deliverable_outbound_media("outside.bin", &file));
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn session_sandbox_prefix_constant_matches_layout() {
        assert_eq!(SESSION_SANDBOXES_PREFIX, "session-sandboxes/");
    }

    #[test]
    fn download_link_message_includes_name_and_url() {
        let msg = format_im_download_link_message(
            "report.pdf",
            40 * 1024 * 1024,
            "https://example.com/api/media/public-download?token=abc",
        );
        assert_eq!(
            msg,
            "📎 [report.pdf](https://example.com/api/media/public-download?token=abc) (40.0 MB)"
        );
    }

    #[test]
    fn download_link_message_escapes_brackets_in_file_name() {
        let msg = format_im_download_link_message(
            "a[b].zip",
            2048,
            "https://example.com/api/media/public-download?token=x",
        );
        assert_eq!(
            msg,
            "📎 [a\\[b\\].zip](https://example.com/api/media/public-download?token=x) (2 KB)"
        );
    }

    /// 容器档位：出站路径是 guest 坐标（`~/.pointer/...`），字节必须从会话环境读，
    /// 不能落到宿主 `std::fs`（宿主上这个路径根本不存在，读必然失败）。
    #[test]
    fn guest_outbound_path_is_read_through_session_io() {
        struct FakeGuestIo {
            reads: std::cell::RefCell<Vec<PathBuf>>,
        }
        impl OutboundMediaIo for FakeGuestIo {
            fn is_dir(&self, _path: &Path) -> bool {
                false
            }
            fn read(&self, path: &Path) -> Result<Vec<u8>> {
                self.reads.borrow_mut().push(path.to_path_buf());
                Ok(b"guest-bytes".to_vec())
            }
        }

        let guest = PathBuf::from("/home/pointer/.pointer/media/chat/guest.png");
        assert!(
            !guest.exists(),
            "宿主上不该有 guest 路径，宿主读不可能拿到字节"
        );

        let io = FakeGuestIo {
            reads: std::cell::RefCell::new(Vec::new()),
        };
        let prepared = read_outbound_target(&io, "/home/pointer/.pointer/media/chat/guest.png", guest.clone())
            .expect("guest media resolves through the session environment");
        assert_eq!(prepared.bytes, b"guest-bytes");
        assert_eq!(prepared.file_name, "guest.png");
        assert_eq!(io.reads.borrow().len(), 1);
        assert_eq!(io.reads.borrow()[0], guest);
    }

    /// 目录判定同样走环境：guest 目录在宿主上不是目录，只有环境知道。
    #[test]
    fn guest_directory_is_rejected_through_session_io() {
        struct DirIo;
        impl OutboundMediaIo for DirIo {
            fn is_dir(&self, _path: &Path) -> bool {
                true
            }
            fn read(&self, _path: &Path) -> Result<Vec<u8>> {
                Ok(Vec::new())
            }
        }

        let err = read_outbound_target(&DirIo, "/home/pointer/.pointer/media/chat", PathBuf::from("/home/pointer/.pointer/media/chat"))
            .err()
            .expect("directory must be rejected");
        assert!(err.to_string().contains("is a directory"), "{err}");
    }

    /// 没有会话（发送侧没有上下文）时，调用方显式给宿主环境：读宿主文件系统。
    #[test]
    fn host_env_reads_local_file_without_session() {
        let io = OutboundIo::new(&pointer_core::env::host_env());
        assert!(
            io.sandbox().is_none(),
            "宿主环境是 Local 档位，读宿主文件系统"
        );

        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("report.pdf");
        fs::write(&file, b"host-bytes").unwrap();

        assert!(!io.is_dir(&file));
        assert_eq!(io.read(&file).expect("host read"), b"host-bytes");

        let prepared = read_outbound_target(&io, &file.display().to_string(), file.clone())
            .expect("host media prepares");
        assert_eq!(prepared.bytes, b"host-bytes");
        assert_eq!(prepared.file_name, "report.pdf");
    }

    /// 沙箱档位读不到就报错，**不回落宿主**：宿主上的同名文件不能顶替。
    #[test]
    fn sandbox_read_failure_does_not_fall_back_to_host() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let decoy = tmp.path().join("clip.mp4");
        fs::write(&decoy, b"host-decoy").unwrap();

        // 数据面读失败（容器里没有这个文件）：错误必须往上抛，不能拿宿主同名文件顶上。
        struct FailingSandbox;
        impl OutboundMediaIo for FailingSandbox {
            fn is_dir(&self, _path: &Path) -> bool {
                false
            }
            fn read(&self, path: &Path) -> Result<Vec<u8>> {
                anyhow::bail!("read outbound media from environment {}", path.display())
            }
        }
        let err = match read_outbound_target(
            &FailingSandbox,
            &decoy.display().to_string(),
            decoy.clone(),
        ) {
            Ok(_) => panic!("sandbox read must not hit host fs"),
            Err(err) => err,
        };
        let message = format!("{err:#}");
        assert!(
            message.contains("read outbound media from environment"),
            "unexpected error: {message}"
        );
    }

    /// Local 档位（用户树）仍然读宿主：路径就是本机路径。
    #[test]
    fn local_session_reads_host_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file = tmp.path().join("clip.mp4");
        fs::write(&file, b"host-bytes").unwrap();
        let session = pointer_core::env::SessionEnv::open_roots(
            "outbound-local",
            tmp.path(),
            tmp.path().join("data"),
            tmp.path(),
        )
        .expect("local session");
        let env = session.environment();
        let _guard = pointer_core::env::EnvironmentGuard::enter(session);

        let io = OutboundIo::new(&env);
        assert!(
            io.sandbox().is_none(),
            "Local 档位不该走环境读取面（宿主就是环境）"
        );
        assert!(!io.is_dir(&file));
        assert_eq!(io.read(&file).expect("host read"), b"host-bytes");
    }

    #[test]
    fn im_direct_send_cap_is_20mb() {
        assert_eq!(IM_DIRECT_SEND_MAX_BYTES, 20 * 1024 * 1024);
        assert_eq!(
            im_direct_send_max_bytes("file", "a.zip", "application/zip"),
            20 * 1024 * 1024
        );
        // 21.12 MB must not go Direct — would hit WeCom 40006.
        assert!(21_123_393 > IM_DIRECT_SEND_MAX_BYTES);
    }

    /// 最小沙箱假环境：`exec` 只认 `ffmpeg`，其余方法够 `StagedFile` 走完一轮。
    ///
    /// 真实 [`Environment`] 有二十多个方法，用例里不值得整套伪造——这里只实现
    /// remux 用到的那几个，其余一律报错（碰不到宿主）。
    struct FakeSandboxEnv {
        map: PathMap,
        files: std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>,
        execs: std::sync::Mutex<Vec<String>>,
        remux_output: Option<Vec<u8>>,
    }

    impl FakeSandboxEnv {
        /// 容器里装了 ffmpeg：`exec` 把 `remux_output` 写到输出路径。
        fn with_ffmpeg(remux_output: &[u8]) -> Arc<Self> {
            Arc::new(Self {
                map: PathMap::new(Vec::new()),
                files: Default::default(),
                execs: Default::default(),
                remux_output: Some(remux_output.to_vec()),
            })
        }

        /// 容器里没有 ffmpeg（沙箱镜像默认不装）：`exec` 报命令不存在。
        fn without_ffmpeg() -> Arc<Self> {
            Arc::new(Self {
                map: PathMap::new(Vec::new()),
                files: Default::default(),
                execs: Default::default(),
                remux_output: None,
            })
        }

        /// 带挂载表的容器档位（`~/.pointer` → 宿主上的用户数据卷）。
        fn with_mounts(map: PathMap) -> Arc<Self> {
            Arc::new(Self {
                map,
                files: Default::default(),
                execs: Default::default(),
                remux_output: None,
            })
        }

        /// 交给被测函数的 trait 对象视图（用例自己还留着具体类型做断言）。
        fn as_env(self: &Arc<Self>) -> Arc<dyn Environment> {
            self.clone()
        }

        fn recorded_execs(&self) -> Vec<String> {
            self.execs.lock().expect("execs").clone()
        }

        /// 被搬进容器的路径（`write_file` 落盘的那些）。
        fn staged_files(&self) -> Vec<String> {
            self.files.lock().expect("files").keys().cloned().collect()
        }
    }

    impl Environment for FakeSandboxEnv {
        fn kind(&self) -> EnvKind {
            EnvKind::Headless
        }
        fn workspace_root(&self) -> &Path {
            Path::new("/home/pointer/.pointer/workspaces")
        }
        fn skills_root(&self) -> &Path {
            Path::new("/skills")
        }
        fn home_root(&self) -> &Path {
            Path::new("/home/pointer")
        }
        fn data_root(&self) -> &Path {
            Path::new("/home/pointer/.pointer")
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::headless()
        }
        fn path_map(&self) -> &PathMap {
            &self.map
        }
        fn exec(&self, argv: &[String], _opts: ExecOptions) -> Result<ExecOutput> {
            let program = argv.first().cloned().unwrap_or_default();
            self.execs.lock().expect("execs").push(program.clone());
            let has_ffmpeg = self.remux_output.is_some();
            let status = match program.as_str() {
                // 可用性探测：`/bin/sh -c "command -v ffmpeg"`。
                // 容器里到底有没有 ffmpeg 由 `remux_output` 决定（镜像默认不装）。
                "/bin/sh" => i32::from(!has_ffmpeg),
                "ffmpeg" => {
                    let Some(output) = self.remux_output.as_ref() else {
                        anyhow::bail!("sandbox env: ffmpeg: command not found");
                    };
                    // 约定：输出路径是最后一个参数（与 `remux_video_faststart` 一致）。
                    if let Some(out_path) = argv.last() {
                        self.files
                            .lock()
                            .expect("files")
                            .insert(out_path.clone(), output.clone());
                    }
                    0
                }
                other => anyhow::bail!("sandbox env: {other}: unexpected program"),
            };
            Ok(ExecOutput {
                status,
                stdout: Vec::new(),
                stderr: Vec::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: false,
            })
        }
        fn spawn(&self, _argv: &[String], _opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
            anyhow::bail!("sandbox env: spawn not supported")
        }
        fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
            self.files
                .lock()
                .expect("files")
                .get(&path.to_string_lossy().into_owned())
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("sandbox env: not found: {}", path.display()))
        }
        fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
            self.files
                .lock()
                .expect("files")
                .insert(path.to_string_lossy().into_owned(), data.to_vec());
            Ok(())
        }
        /// 夹具不承载「只允许一个写者」的落位：`create_new` 不该被调用。
        fn create_new(&self, path: &Path, _data: &[u8]) -> Result<()> {
            anyhow::bail!("sandbox env: create_new not supported: {}", path.display())
        }
        fn list_dir(&self, _path: &Path) -> Result<Vec<DirEntry>> {
            Ok(Vec::new())
        }
        fn metadata(&self, path: &Path) -> Result<FileMetadata> {
            let files = self.files.lock().expect("files");
            let bytes = files
                .get(&path.to_string_lossy().into_owned())
                .ok_or_else(|| anyhow::anyhow!("sandbox env: not found: {}", path.display()))?;
            Ok(FileMetadata {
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
        fn walk(&self, _root: &Path, _opts: WalkOptions) -> Result<Vec<WalkEntry>> {
            Ok(Vec::new())
        }
        fn remove_file(&self, path: &Path) -> Result<()> {
            self.files
                .lock()
                .expect("files")
                .remove(&path.to_string_lossy().into_owned());
            Ok(())
        }
        fn remove_dir_all(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
        fn set_executable(&self, _path: &Path) -> Result<()> {
            Ok(())
        }
    }

    /// 沙箱档位：remux 在**会话环境**里跑（容器内 ffmpeg、容器内字节），
    /// 不拿宿主 ffmpeg 去转一个 guest 路径（宿主上没有这个文件）。
    #[test]
    fn sandbox_env_remux_runs_inside_session_env() {
        let env = FakeSandboxEnv::with_ffmpeg(b"remuxed-bytes");
        let bytes = maybe_remux(
            b"original-video".to_vec(),
            "video/mp4",
            "clip.mp4",
            &env.as_env(),
        );
        assert_eq!(bytes, b"remuxed-bytes");
        assert_eq!(
            env.recorded_execs(),
            vec!["/bin/sh".to_string(), "ffmpeg".to_string()],
            "先探容器里有没有 ffmpeg，再在容器里 remux"
        );
    }

    /// 容器里没有 ffmpeg：**先探测，不搬字节**，原字节照发（best-effort），不让发送失败。
    ///
    /// 改造前这里会先把整段字节写进容器 `/tmp` 再跑一次注定失败的 exec——
    /// 判定撒谎的代价是每个出站 MP4 都白搬一遍。
    #[test]
    fn sandbox_env_without_ffmpeg_returns_original_bytes_without_staging() {
        let env = FakeSandboxEnv::without_ffmpeg();
        let bytes = maybe_remux(
            b"original-video".to_vec(),
            "video/mp4",
            "clip.mp4",
            &env.as_env(),
        );
        assert_eq!(bytes, b"original-video");
        assert_eq!(
            env.recorded_execs(),
            vec!["/bin/sh".to_string()],
            "只探一次可用性，不再跑注定失败的 ffmpeg"
        );
        assert!(
            env.staged_files().is_empty(),
            "没有 ffmpeg 就不该把字节搬进容器，实际 {:?}",
            env.staged_files()
        );
    }

    /// 非 MP4/MOV 不动：一次环境调用都不该发生。
    #[test]
    fn non_remuxable_media_skips_env_exec() {
        let env = FakeSandboxEnv::with_ffmpeg(b"remuxed-bytes");
        let bytes = maybe_remux(b"pdf-bytes".to_vec(), "application/pdf", "a.pdf", &env.as_env());
        assert_eq!(bytes, b"pdf-bytes");
        assert!(env.recorded_execs().is_empty());
    }

    /// 解码签发出来的下载 token 的 payload（`payload_b64.sig`）。
    fn token_payload_json(token: &str) -> serde_json::Value {
        use base64::Engine as _;
        let payload_b64 = token
            .rsplit_once('.')
            .expect("token has payload and signature")
            .0;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(payload_b64)
            .expect("decode token payload");
        serde_json::from_slice(&bytes).expect("payload json")
    }

    /// 容器档位：>20MB 的出站文件签 token 时必须用**宿主路径**，不能是 guest 坐标。
    ///
    /// 缺陷复现：guest `~/.pointer/...` 在宿主上不存在，签发端既认不出用户卷编码也打不开
    /// 文件，最终报「media file not found for public download」，IM 侧只能丢消息。
    #[test]
    fn guest_oversized_file_issues_token_from_host_path() {
        use pointer_core::env::Mount;

        let app_data = app_data_dir().expect("app data dir");
        let key = "_outbound_token_test";
        let conv = "conv-token";
        let data_host = app_data.join("users").join(key).join("data");
        let host_file = data_host.join("attachments").join(conv).join("big.mp4");
        fs::create_dir_all(host_file.parent().expect("parent")).expect("create dirs");
        fs::write(&host_file, b"video-bytes").expect("write host file");

        // 容器档位：`~/.pointer` 挂的就是用户数据卷，guest 路径在宿主上不存在。
        let env = FakeSandboxEnv::with_mounts(PathMap::new(vec![Mount::new(
            data_host.clone(),
            "/home/pointer/.pointer",
            false,
        )]));
        let guest = PathBuf::from(format!("/home/pointer/.pointer/attachments/{conv}/big.mp4"));
        assert!(!guest.exists(), "宿主上不该有 guest 路径");

        struct GuestIo;
        impl OutboundMediaIo for GuestIo {
            fn is_dir(&self, _path: &Path) -> bool {
                false
            }
            fn read(&self, _path: &Path) -> Result<Vec<u8>> {
                Ok(b"video-bytes".to_vec())
            }
        }
        let rel = format!("data:attachments/{conv}/big.mp4");
        let prepared =
            read_outbound_target(&GuestIo, &rel, guest.clone()).expect("prepare guest file");

        let path_for_token = token_path_for(&prepared, env.as_env().as_ref());
        assert!(
            !path_for_token.starts_with("/home/pointer/"),
            "token 路径不能是 guest 坐标: {path_for_token}"
        );

        let token =
            issue_download_token(&path_for_token, Some("big.mp4"), 600).expect("issue token");
        let payload = token_payload_json(&token);
        assert_eq!(payload["root"], "data");
        assert_eq!(payload["rel"], format!("attachments/{conv}/big.mp4"));
        assert_eq!(payload["user"], key);

        let _ = fs::remove_dir_all(app_data.join("users").join(key));
    }

    /// Local 档位：token 路径口径不变（app data rel 优先，退化绝对路径）。
    #[test]
    fn local_tier_token_path_keeps_app_data_rel() {
        let root = app_data_dir().expect("app data dir");
        let rel = format!("{GENERATED_MEDIA_PREFIX}_token_test/u/c/a.png");
        let file = root.join(&rel);
        fs::create_dir_all(file.parent().expect("parent")).unwrap();
        fs::write(&file, b"png").unwrap();

        let prepared = PreparedOutboundFile {
            path: file.clone(),
            file_name: "a.png".into(),
            mime_type: "image/png".into(),
            kind: "file".into(),
            bytes: b"png".to_vec(),
        };
        let env = pointer_core::env::host_env();
        assert_eq!(token_path_for(&prepared, env.as_ref()), rel);

        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir_all(root.join(format!("{GENERATED_MEDIA_PREFIX}_token_test")));
    }

    /// IM 出站没有线程会话时，显式 `SessionSnapshot` 应让 guest MEDIA 路径可解析，
    /// 并剥离 `?attachmentId=`。
    #[tokio::test]
    async fn snapshot_resolves_guest_media_and_strips_attachment_id() {
        use pointer_core::env::{Mount, SessionEnv, SessionScope};

        let app_data = app_data_dir().expect("app data dir");
        let key = "_outbound_snapshot_test";
        let data_host = app_data.join("users").join(key).join("data");
        let workspace = "/home/pointer/.pointer/workspaces/default";
        let guest = format!("{workspace}/hello.txt");
        fs::create_dir_all(&data_host).expect("create data host");
        let env = FakeSandboxEnv::with_mounts(PathMap::new(vec![Mount::new(
            data_host.clone(),
            "/home/pointer/.pointer",
            false,
        )]));
        env.write_file(Path::new(&guest), b"hello").expect("write guest file");

        let session = SessionEnv::try_new(
            env.as_env(),
            SessionScope {
                id: "c:conv-snapshot".into(),
                home_host: data_host.join("home"),
                data_host: data_host.clone(),
            },
        )
        .expect("session env");
        let session_env = session.environment();
        let snapshot = SessionSnapshot::new("conv-snapshot", "", session, workspace);
        let raw = format!("{guest}?attachmentId=abc");
        let (visible, refs) = pointer_core::env::session_snapshot::run_scoped(
            snapshot.clone(),
            async { pointer_core::media::outbound_reply::split_reply_media(&format!("MEDIA:{raw}")) },
        )
        .await;
        assert_eq!(visible, "", "resolved MEDIA marker must be removed from visible text");
        assert_eq!(refs, vec![raw.clone()]);
        let resolved = pointer_core::env::session_snapshot::run_scoped(snapshot, async {
            resolve_im_outbound_media(&raw, &session_env)
        })
        .await
        .expect("snapshot resolves guest media");
        match resolved {
            ImOutboundMediaDelivery::Direct(media) => {
                assert_eq!(media.bytes, b"hello");
                assert_eq!(media.file_name, "hello.txt");
            }
            other => panic!("unexpected delivery: {other:?}"),
        }
        let _ = fs::remove_dir_all(app_data.join("users").join(key));
    }

    /// 为什么不用 `data:` / `home:` 会话相对路径签 token：签发端那条分支要求当前
    /// 线程/任务绑定了会话环境；IM 出站跑在 dispatch 的 `collect` 循环里（回合快照
    /// 作用域之外），走那条路只会把「文件不存在」换成「缺少当前用户的执行环境」。
    #[test]
    fn data_rel_token_issue_requires_bound_session() {
        let err = issue_download_token("data:attachments/conv-token/big.mp4", Some("big.mp4"), 600)
            .expect_err("无会话时 data: rel 签不出 token");
        assert!(
            format!("{err:#}").contains("执行环境"),
            "unexpected error: {err:#}"
        );
    }
}
