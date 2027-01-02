use anyhow::{Context, Result};
use base64::Engine;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

use crate::conversation_store::attachments::SOURCE_UPLOAD;
use crate::env::Environment;
use crate::host::app_data;
use crate::models::ChatMediaPreview;
use crate::session_sandbox::ANONYMOUS_SEGMENT;
use crate::user_storage::session_user_id_for_conversation;

use super::access::{assert_app_media_preview_allowed, path_has_traversal};
use super::filename::safe_attachment_basename;
use super::manager::AttachmentManager;
use super::scope::MediaScope;
use super::layout::{
    bucketed_attachment_id_from_user_rel, parse_storage_rel, resolve_v2_host_path,
    verify_storage_rel_access, LAYOUT_VERSION_PREFIX,
};
use super::path_hint::MEDIA_URI_SCHEME;
use super::resolve::resolve_local_media_path;

pub const CONVERSATION_MEDIA_DIR: &str = "conversation-media";

/// App-data subtrees outside `conversation-media/` that use their own rel prefix.
pub const GENERATED_MEDIA_PREFIX: &str = "generated-media/";
pub const SESSION_SANDBOXES_PREFIX: &str = "session-sandboxes/";
pub const SANDBOX_ATTACHMENTS_DIR: &str = "attachments";
pub const SHORT_ATTACHMENT_ID_LEN: usize = 12;

/// Non-video composer uploads use the user setting (default 100 MB). Videos keep
/// the video ceiling.
pub fn composer_attachment_max_bytes(file_name: &str) -> u64 {
    if super::video::is_video_file_name(file_name) {
        super::video::MAX_VIDEO_BYTES as u64
    } else {
        crate::models::clamp_attachment_upload_max_bytes(
            crate::storage::load_user_settings()
                .unwrap_or_default()
                .attachment_upload_max_bytes,
        ) as u64
    }
}

pub fn ensure_composer_attachment_size(len: u64, file_name: &str) -> Result<()> {
    let limit = composer_attachment_max_bytes(file_name);
    if len > limit {
        anyhow::bail!("文件超过 {} MB 上限", (limit / (1024 * 1024)).max(1));
    }
    Ok(())
}

/// True for rel paths stored directly under `{app_data}/` (not conversation attachment layout).
pub fn is_app_data_subtree_rel(raw: &str) -> bool {
    let rel = raw.trim().trim_start_matches('/');
    // v2 keys live on the user data volume, not under `{app_data}/v2`.
    rel.starts_with(GENERATED_MEDIA_PREFIX) || rel.starts_with(SESSION_SANDBOXES_PREFIX)
}

/// Return a 12-character lowercase hex attachment ID embedded in a sandbox attachment path.
pub fn short_attachment_id_from_sandbox_rel(raw: &str) -> Option<String> {
    let rel = raw.trim().trim_start_matches('/');
    let file_name = Path::new(rel).file_name()?.to_str()?;
    let (id, _) = file_name.split_once('_')?;
    if id.len() == SHORT_ATTACHMENT_ID_LEN && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(id.to_ascii_lowercase())
    } else {
        None
    }
}

/// 宿主口径的 IO：`{app_data}` 下的旧媒体库、沙箱产物目录、文件选择器给出的路径
/// 都在宿主上——会话环境只挂该用户的 `home` / `data`，答不了这些位置。
///
/// 用户卷的读路径**不走这里**：那些走 [`user_volume_env`]（卷根由环境给）。
pub(crate) fn host_io() -> Arc<dyn Environment> {
    crate::env::process_io()
}

/// 环境里的「这是文件吗」：问不到（不存在 / 越界 / 无权限）一律 false。
pub(crate) fn is_file_in(env: &dyn Environment, path: &Path) -> bool {
    env.metadata(path).map(|meta| meta.is_file).unwrap_or(false)
}

/// 用户卷的**宿主视图**环境：`home_root()` / `data_root()` 就是这个用户的两棵树。
///
/// 卷根从此由环境给出，不再自己拼 `users_root()` 再拿 `Path::exists` /
/// `Path::canonicalize` 问宿主。用户按 rel 自带的会话段（或显式 actor）定位；
/// 纯路径推导，不建目录（读路径不该有副作用）。
fn user_volume_env(uid: &str, conversation_id: &str) -> Result<Arc<dyn Environment>> {
    // 走 tier-aware 的宿主两棵树：local 档位是宿主那一套（真实家目录 + `{app_data}`），
    // 其余档位是 `users/<uid>/{home,data}`。这里不能自己拼 `users_root`——那会让
    // 「写进去」与「读回来」判到两棵不同的树上。
    let home = crate::user_data_paths::user_home_host_root(uid, conversation_id)?;
    let data = crate::user_data_paths::user_data_host_root(uid, conversation_id)?;
    let workspace = data.join("workspaces");
    Ok(Arc::new(crate::env::LocalEnv::for_user(home, data, workspace)))
}

/// 旧布局的会话附件目录 `data:attachments/{conv}/`（**环境坐标**）与 `data:` 相对前缀。
///
/// 新附件走 [`crate::media::manager::AttachmentManager::create_bytes`] 的 id 分桶布局
/// `data:attachments/{id[..4]}/{id}_{name}`；这里只服务旧布局的只读兼容（查找 + 懒回填）。
/// 目录由 `env.data_root()` 拼：local 档位就是宿主上的用户数据卷，容器档位是容器里的
/// `~/.pointer`——两者是同一份卷（`~/.pointer` 的挂载源），所以写进去的文件容器里也看得到。
pub(crate) fn attachment_dir_in_env(
    env: &dyn Environment,
    conversation_id: &str,
) -> Result<(PathBuf, String)> {
    let data_root = env.data_root();
    if data_root.as_os_str().is_empty() {
        anyhow::bail!("执行环境缺少数据卷根，无法写入附件");
    }
    let conv = crate::storage::sanitize_storage_dir_segment(conversation_id.trim());
    if conv.is_empty() {
        anyhow::bail!("attachments require a conversation id");
    }
    let stored = crate::user_data_paths::UserRelPath::new(
        crate::user_data_paths::UserRootKind::Data,
        format!("attachments/{conv}/file"),
    )?;
    let encoded = stored.encode();
    let rel_base = encoded
        .rsplit_once('/')
        .map(|(base, _)| base.to_string())
        .unwrap_or(encoded);
    Ok((data_root.join("attachments").join(&conv), rel_base))
}

fn sandbox_attachment_dir_for_path(path: &Path) -> Result<Option<PathBuf>> {
    let root = app_data()?;
    let rel = match path.strip_prefix(&root) {
        Ok(rel) => rel,
        Err(_) => return Ok(None),
    };
    let parts: Vec<_> = rel.components().collect();
    if parts.first().and_then(|part| part.as_os_str().to_str()) != Some("session-sandboxes") {
        return Ok(None);
    }
    let user = parts
        .get(1)
        .ok_or_else(|| anyhow::anyhow!("sandbox path missing user segment"))?;
    let mut sandbox = root.join("session-sandboxes").join(user.as_os_str());
    if user.as_os_str() == std::ffi::OsStr::new(ANONYMOUS_SEGMENT) {
        let conversation = parts.get(2).ok_or_else(|| {
            anyhow::anyhow!("anonymous sandbox path missing conversation segment")
        })?;
        sandbox.push(conversation.as_os_str());
    }
    Ok(Some(sandbox.join(SANDBOX_ATTACHMENTS_DIR)))
}

/// Copy a file created in a default sandbox into its attachment directory and assign a short ID.
///
/// Files already in `attachments/` are returned unchanged. Files outside a default sandbox are
/// ignored so caller-owned paths are never copied without an explicit conversation context.
pub fn register_sandbox_output_file(path: &Path) -> Result<Option<String>> {
    let io = host_io();
    let source = io
        .canonicalize(path)
        .with_context(|| format!("resolve sandbox output {}", path.display()))?;
    let Some(dir) = sandbox_attachment_dir_for_path(&source)? else {
        return Ok(None);
    };
    if source.starts_with(&dir)
        && app_data_media_rel_from_abs(&source)
            .as_deref()
            .and_then(short_attachment_id_from_sandbox_rel)
            .is_some()
    {
        return Ok(app_data_media_rel_from_abs(&source));
    }
    if !is_file_in(io.as_ref(), &source) {
        anyhow::bail!("sandbox output is not a file: {}", source.display());
    }
    io.create_dir_all(&dir)
        .context("create sandbox attachment directory")?;
    let source_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment");
    let (_, dest) = reserve_attachment_file_in(io.as_ref(), &dir, source_name)?;
    let bytes = io
        .read_file(&source)
        .with_context(|| format!("read sandbox output {}", source.display()))?;
    match io
        .write_file(&dest, &bytes)
        .with_context(|| format!("write sandbox attachment {}", dest.display()))
    {
        Ok(()) => app_data_media_rel_from_abs(&dest)
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("sandbox attachment outside app data")),
        Err(e) => {
            let _ = io.remove_file(&dest);
            Err(e)
        }
    }
}

pub(crate) fn next_short_attachment_id() -> u64 {
    let raw = Uuid::new_v4().simple().to_string();
    u64::from_str_radix(&raw[..SHORT_ATTACHMENT_ID_LEN], 16).unwrap_or(0)
}

/// 用户卷附件占位（环境版）：`env.exists` 查一次，撞车就顺延。
///
/// 沙箱产物（`{app_data}/session-sandboxes/…`）与用户卷附件共用这一步：都不返回
/// 句柄，字节交给 `env.write_file`——容器档位下没有可写的宿主 `File`。原子性从
/// `create_new` 换成「查一次再写」——48 位随机 id 撞车的概率可以忽略，换来的是
/// 落盘坐标由环境决定，而不是由进程所在的宿主决定。
fn reserve_attachment_file_in(
    env: &dyn Environment,
    dir: &Path,
    file_name: &str,
) -> Result<(String, PathBuf)> {
    let safe_name = safe_attachment_basename(file_name);
    let display_name = if safe_name.is_empty() {
        "attachment".to_string()
    } else {
        safe_name
    };
    let mut value = next_short_attachment_id();
    for _ in 0..=0xFF_FFFF {
        let id = format!("{value:0width$x}", width = SHORT_ATTACHMENT_ID_LEN);
        let path = dir.join(format!("{id}_{display_name}"));
        if !env.exists(&path) {
            return Ok((id, path));
        }
        value = (value + 1) & 0xFF_FFFF_FFFF_FFFF;
    }
    anyhow::bail!("unable to allocate a unique 12-character attachment ID")
}

/// 用户卷相对段里自带的会话 id（旧布局 `attachments/{conv}/…`、`media/chat/{conv}/…` 等）。
///
/// 没有会话段（`memories/…`）返回空串。新附件布局 `attachments/{id[..4]}/{id}_{name}`
/// 的第二段是 id 前缀而不是会话 id，也返回空串（归属由 `attachments` 表给出）。
/// 宿主解析与入口层的归属校验共用这一处判定，避免两边对「会话段在哪」有不同理解。
pub fn conversation_segment_from_user_rel(rel: &crate::user_data_paths::UserRelPath) -> String {
    // New id-bucketed attachment layout (`attachments/{id[..4]}/{id}_{name}`):
    // the second segment is an id prefix, never a conversation id.
    if bucketed_attachment_id_from_user_rel(rel).is_some() {
        return String::new();
    }
    let parts: Vec<&str> = rel
        .rel
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    match parts.as_slice() {
        ["attachments", conv, ..]
        | ["media", "chat", conv, ..]
        | ["media", "generated", conv, ..]
        | ["turn-baselines", conv, ..] => conv.to_string(),
        ["captures", _, conv, ..] => conv.to_string(),
        _ => String::new(),
    }
}

/// Host file for a stored `home:` / `data:` path.
///
/// 用户树从**相对段里自带的会话 id** 推出（登录用户忽略会话 id），不再问线程绑定：
/// 这里要的是宿主路径，而线程绑定描述的是「本次调用属于谁」，回合外（后台 / 面板 /
/// 历史附件）根本拿不到它。
///
/// 卷根与判定都交给用户卷环境：[`user_volume_env`] 的 `home_root()` / `data_root()`
/// 就是这个用户的两棵树，存在性与 `canonicalize` 问环境而不是问宿主。
fn resolve_user_rel_host(
    stored: &crate::user_data_paths::UserRelPath,
    actor: Option<&str>,
) -> Result<PathBuf> {
    if let Some(id) = bucketed_attachment_id_from_user_rel(stored) {
        return resolve_bucketed_attachment_host(stored, &id);
    }
    let conv = conversation_segment_from_user_rel(stored);
    let uid = if conv.is_empty() {
        actor.unwrap_or_default().to_string()
    } else {
        session_user_id_for_conversation(&conv)?
    };
    if uid.is_empty() && conv.is_empty() {
        log::warn!("media: user relative path has no session user");
        anyhow::bail!("媒体路径缺少当前用户");
    }
    let env = user_volume_env(&uid, &conv)?;
    let root = match stored.root {
        crate::user_data_paths::UserRootKind::Home => env.home_root(),
        crate::user_data_paths::UserRootKind::Data => env.data_root(),
    };
    if root.as_os_str().is_empty() {
        log::warn!("media: user volume env has no root for {:?}", stored.root);
        anyhow::bail!("会话环境缺少目录根");
    }
    let path = stored.join_host(env.home_root(), env.data_root());
    if !path.starts_with(root) {
        log::warn!(
            "media: user relative path escaped {} -> {}",
            root.display(),
            path.display()
        );
        anyhow::bail!("媒体文件不在当前用户目录内");
    }
    if is_file_in(env.as_ref(), &path) {
        let canonical = env
            .canonicalize(&path)
            .with_context(|| format!("canonicalize {}", path.display()))?;
        if !canonical.starts_with(root) {
            log::warn!(
                "media: canonical path left user tree {}",
                canonical.display()
            );
            anyhow::bail!("媒体文件不在当前用户目录内");
        }
        return Ok(canonical);
    }
    log::warn!("media: user file missing {}", path.display());
    anyhow::bail!("media file not found under user data: {}", path.display())
}

/// Host path for a new id-bucketed attachment. The owner comes from the
/// `attachments` row — the bucket segment is never treated as a conversation.
fn resolve_bucketed_attachment_host(
    stored: &crate::user_data_paths::UserRelPath,
    id: &str,
) -> Result<PathBuf> {
    let record = super::manager::load_attachment_record(id)?
        .ok_or_else(|| anyhow::anyhow!("attachment {id} not found"))?;
    let scope = MediaScope::for_owner(&record.owner_user_id, &record.owner_conversation_id)?;
    let env = scope.host_env()?;
    let root = match stored.root {
        crate::user_data_paths::UserRootKind::Home => env.home_root(),
        crate::user_data_paths::UserRootKind::Data => env.data_root(),
    };
    if root.as_os_str().is_empty() {
        anyhow::bail!("会话环境缺少目录根");
    }
    let path = stored.join_host(env.home_root(), env.data_root());
    if !path.starts_with(root) {
        log::warn!(
            "media: bucketed attachment escaped {} -> {}",
            root.display(),
            path.display()
        );
        anyhow::bail!("媒体文件不在当前用户目录内");
    }
    if is_file_in(env.as_ref(), &path) {
        let canonical = env
            .canonicalize(&path)
            .with_context(|| format!("canonicalize {}", path.display()))?;
        if !canonical.starts_with(root) {
            anyhow::bail!("媒体文件不在当前用户目录内");
        }
        return Ok(canonical);
    }
    log::warn!("media: attachment file missing {}", path.display());
    anyhow::bail!("media file not found under user data: {}", path.display())
}

/// Path the model should see for a stored key or an on-disk file.
///
/// Stored keys join the session root. A path already inside the session is
/// returned unchanged. A host path is translated into the session. Anything
/// that does not map is refused, so a host absolute path is not shown.
///
/// 环境按**显式会话 id** 查（`env_for_conversation`）；调用方已经持有会话环境时用
/// [`model_visible_path_in`]，不要再按 id 猜一次。
pub fn model_visible_path(conversation_id: &str, raw: &str) -> Result<String> {
    model_visible_path_in(None, conversation_id, raw)
}

/// [`model_visible_path`] 的显式环境版本。
pub fn model_visible_path_in(
    env: Option<&dyn crate::env::Environment>,
    conversation_id: &str,
    raw: &str,
) -> Result<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        anyhow::bail!("媒体路径为空");
    }
    let owned;
    let env = match env {
        Some(env) => env,
        None => {
            owned = crate::env::session_env::env_for_conversation(conversation_id)
                .context("媒体路径缺少当前用户的执行环境")?;
            owned.as_ref()
        }
    };
    if env.path_map().is_host_passthrough() {
        log::warn!(
            "media: model path refused passthrough conversation={}",
            conversation_id.trim()
        );
        anyhow::bail!("缺少当前用户的执行环境");
    }
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(raw) {
        let root = match stored.root {
            crate::user_data_paths::UserRootKind::Home => env.home_root(),
            crate::user_data_paths::UserRootKind::Data => env.data_root(),
        };
        if root.as_os_str().is_empty() {
            log::warn!(
                "media: model path missing session root conversation={}",
                conversation_id.trim()
            );
            anyhow::bail!("会话环境缺少目录根");
        }
        let path = root.join(&stored.rel);
        log::info!(
            "media: model path conversation={} path={}",
            conversation_id.trim(),
            path.display()
        );
        return Ok(path.display().to_string());
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Ok(raw.to_string());
    }
    if env.path_map().contains_guest(path) {
        return Ok(raw.to_string());
    }
    match env.path_map().to_agent(path) {
        Ok(guest) => {
            log::info!(
                "media: model path mapped conversation={} path={}",
                conversation_id.trim(),
                guest.display()
            );
            Ok(guest.display().to_string())
        }
        Err(error) => {
            log::warn!(
                "media: model path refused unmapped host path conversation={}: {error:#}",
                conversation_id.trim()
            );
            Err(error)
        }
    }
}

/// Path the model should see: the current session root plus the relative segment.
///
/// 会话环境按**相对路径里自带的会话 id** 查；调用方持有环境时用
/// [`session_display_path_in`]。
pub fn session_display_path(storage_rel_path: &str) -> Result<String> {
    session_display_path_in(None, storage_rel_path)
}

/// [`session_display_path`] 的显式环境版本。
pub fn session_display_path_in(
    env: Option<&dyn crate::env::Environment>,
    storage_rel_path: &str,
) -> Result<String> {
    if crate::user_data_paths::is_host_absolute(storage_rel_path) {
        log::warn!("media: model path refused host absolute path");
        anyhow::bail!("宿主绝对路径不能打开");
    }
    let owned;
    let env = match env {
        Some(env) => env,
        None => {
            owned = session_env_for_storage_rel(storage_rel_path)
                .context("媒体路径缺少当前用户的执行环境")?;
            owned.as_ref()
        }
    };
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(storage_rel_path) {
        let root = match stored.root {
            crate::user_data_paths::UserRootKind::Home => env.home_root(),
            crate::user_data_paths::UserRootKind::Data => env.data_root(),
        };
        return Ok(root.join(&stored.rel).display().to_string());
    }
    // 只用于展示：路径归属由 rel 自带的会话段决定，不读线程身份。
    let host = media_abs_path_unscoped(storage_rel_path)?;
    env.path_map()
        .to_agent(&host)
        .map(|path| path.display().to_string())
}

/// 媒体相对路径里编码的会话 id → 该会话的环境（只查缓存，不建沙箱）。
fn session_env_for_storage_rel(storage_rel_path: &str) -> Option<Arc<dyn crate::env::Environment>> {
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(storage_rel_path) {
        if let Some(id) = bucketed_attachment_id_from_user_rel(&stored) {
            let record = super::manager::load_attachment_record(&id).ok().flatten()?;
            let conv = record.owner_conversation_id.trim();
            if !conv.is_empty() {
                if let Some(env) = crate::env::session_env::env_for_conversation(conv) {
                    return Some(env);
                }
            }
            let uid = record.owner_user_id.trim();
            if !uid.is_empty() {
                let key = crate::user_key::user_key(uid);
                if let Some(env) = crate::env::session_env::env_for_user(&key) {
                    return Some(env);
                }
            }
            return None;
        }
        let conv = conversation_segment_from_user_rel(&stored);
        if !conv.is_empty() {
            return crate::env::session_env::env_for_conversation(&conv);
        }
    }
    let conv = conversation_segment_from_storage_rel(storage_rel_path)?;
    crate::env::session_env::env_for_conversation(&conv)
}

fn conversation_segment_from_storage_rel(storage_rel_path: &str) -> Option<String> {
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(storage_rel_path) {
        if bucketed_attachment_id_from_user_rel(&stored).is_some() {
            return None;
        }
        let conv = conversation_segment_from_user_rel(&stored);
        if !conv.is_empty() {
            return Some(conv);
        }
    }
    parse_storage_rel(storage_rel_path)
        .ok()
        .map(|parsed| parsed.conversation_segment)
        .filter(|conv| !conv.is_empty())
}

pub fn conversation_media_root() -> Result<PathBuf> {
    Ok(app_data()?.join(CONVERSATION_MEDIA_DIR))
}

/// 会话作用域的媒体路径解析：**actor 必须由调用方显式给出**。
///
/// 这里不读任何线程身份（`current_identity` / 线程槽）：同一 rel 在后台线程和
/// 回合线程上必须得到同一个结果。`actor = None` 时用户作用域路径会被
/// [`verify_storage_rel_access`] fail-closed 拒绝。
pub fn media_abs_path(actor: Option<&str>, storage_rel_path: &str) -> Result<PathBuf> {
    media_abs_path_for(actor, storage_rel_path)
}

/// 显式操作者的媒体路径解析（入口层已解析出身份时用这个）。
///
/// `actor = None` 时用户作用域路径会被 [`verify_storage_rel_access`] 拒绝；
/// 已经有自己授权判定的入口（服务端 `require_media_rel_access`、webhook 的
/// 会话校验）请显式用 [`media_abs_path_unscoped`]，不要靠这里放行。
pub fn media_abs_path_for(actor: Option<&str>, storage_rel_path: &str) -> Result<PathBuf> {
    if crate::user_data_paths::is_host_absolute(storage_rel_path) {
        log::warn!("media: refuse host absolute path {}", storage_rel_path);
        anyhow::bail!("宿主绝对路径不能打开");
    }
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(storage_rel_path) {
        return resolve_user_rel_host(&stored, actor);
    }
    let io = host_io();
    let rel = storage_rel_path.trim().trim_start_matches('/');
    if rel.starts_with(&format!("{LAYOUT_VERSION_PREFIX}/")) {
        if let Err(e) = verify_storage_rel_access(actor, storage_rel_path) {
            log::info!("media_abs_path verify_storage_rel_access FAILED: {e:#}");
            return Err(e);
        }
        let path = resolve_v2_host_path(storage_rel_path)?;
        if io.exists(&path) {
            return Ok(path);
        }
        anyhow::bail!("media file not found under user data: {}", path.display());
    }
    if is_app_data_subtree_rel(storage_rel_path) {
        let path = app_data()?.join(rel);
        if io.exists(&path) {
            return Ok(path);
        }
        anyhow::bail!("media file not found under app data: {}", path.display());
    }
    if let Err(e) = verify_storage_rel_access(actor, storage_rel_path) {
        log::info!("media_abs_path verify_storage_rel_access FAILED: {e:#}");
        return Err(e);
    }
    media_abs_path_unscoped(storage_rel_path)
}

/// Resolve a storage rel path without session-user scoping (server outbound / allowlisted reads).
pub fn media_abs_path_unscoped(storage_rel_path: &str) -> Result<PathBuf> {
    if crate::user_data_paths::is_host_absolute(storage_rel_path) {
        log::warn!("media: refuse host absolute path {}", storage_rel_path);
        anyhow::bail!("宿主绝对路径不能打开");
    }
    if let Ok(stored) = crate::user_data_paths::UserRelPath::decode(storage_rel_path) {
        // 真的不读身份：归属只从 rel 自带的会话段推出（`resolve_user_rel_host`）。
        // 没有会话段的路径（例如 `data:memories/…`）在这里解析不出来——调用方要
        // 么先自己确认归属，要么显式用 `media_abs_path_for(Some(actor), …)`。
        return resolve_user_rel_host(&stored, None);
    }
    let rel = storage_rel_path.trim().trim_start_matches('/');
    if rel.is_empty() || rel.contains("..") {
        anyhow::bail!("invalid media rel path");
    }
    let io = host_io();
    if rel.starts_with(&format!("{LAYOUT_VERSION_PREFIX}/")) {
        let path = resolve_v2_host_path(storage_rel_path)?;
        if is_file_in(io.as_ref(), &path) {
            return Ok(path);
        }
    }
    let primary = conversation_media_root()?.join(rel);
    if is_file_in(io.as_ref(), &primary) {
        return Ok(primary);
    }
    // Legacy `{conv}/{file}` paths remain readable after user-scoped layout migration.
    if let Ok(parsed) = parse_storage_rel(rel) {
        if !parsed.legacy {
            let legacy = conversation_media_root()?
                .join(&parsed.conversation_segment)
                .join(&parsed.file_name);
            if is_file_in(io.as_ref(), &legacy) {
                return Ok(legacy);
            }
        }
    }
    // `generated-media/…` and other app-data subtrees (not under conversation-media/).
    if let Ok(data_dir) = app_data() {
        let under_data = data_dir.join(rel);
        if is_file_in(io.as_ref(), &under_data) {
            return Ok(under_data);
        }
    }
    Ok(primary)
}

/// True when `path` resolves under the Pointer app data directory.
pub fn path_under_app_data(path: &Path) -> Result<bool> {
    let io = host_io();
    let root = io.canonicalize(&app_data()?).context("app data dir")?;
    let canonical = io
        .canonicalize(path)
        .with_context(|| format!("resolve media path {}", path.display()))?;
    Ok(canonical.starts_with(&root))
}

/// Best-effort check for outbound / preview guards; falls back to non-canonical prefix match.
pub fn path_is_under_app_data(path: &Path) -> bool {
    match path_under_app_data(path) {
        Ok(under) => under,
        Err(e) => {
            log::warn!(
                "path_is_under_app_data canonicalize failed path={}: {e:#}; trying prefix check",
                path.display()
            );
            app_data().ok().is_some_and(|root| path.starts_with(&root))
        }
    }
}

/// Map an on-disk file under app data to a storage rel path for API / IM delivery.
pub fn app_data_media_rel_from_abs(path: &Path) -> Option<String> {
    let io = host_io();
    let data_dir = app_data().ok()?;
    let abs = io.canonicalize(path).ok()?;
    let root = io.canonicalize(&data_dir).ok()?;
    let rel = abs.strip_prefix(&root).ok()?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    if let Some(stripped) = rel_str.strip_prefix("conversation-media/") {
        return Some(stripped.to_string());
    }
    if rel_str.starts_with(GENERATED_MEDIA_PREFIX) || rel_str.starts_with(SESSION_SANDBOXES_PREFIX)
    {
        return Some(rel_str);
    }
    None
}

/// 宿主绝对路径 → 用户卷相对键（`home:{rel}` / `data:{rel}`）。
///
/// 卷根取**给定会话环境**的两棵根：容器里 `home_root` / `data_root` 是 guest
/// `/home/pointer` / `~/.pointer`，经路径表翻成宿主上的挂载目录。所以容器里写下的
/// `~/.pointer/workspaces/x/a.txt` 与宿主 `users/{key}/home/.pointer/workspaces/x/a.txt` 编码出
/// 同一个键——容器重建后键仍然指向同一份文件。
///
/// 恒等映射（整机视图）一律返回 `None`：那两棵根不是用户卷。
/// `abs_host_path` 先 canonicalize 再比前缀，`..` 与符号链接都逃不出卷根。
pub fn user_volume_rel_from_abs(
    env: &dyn crate::env::Environment,
    abs_host_path: &Path,
) -> Option<String> {
    use crate::user_data_paths::{UserRelPath, UserRootKind};

    if env.path_map().is_host_passthrough() {
        return None;
    }
    // 宿主口径的 realpath：`..` 与符号链接在这里被解开，之后才比卷根前缀。
    let host = crate::env::process_io();
    let abs = host.canonicalize(abs_host_path).ok()?;
    // home 与 data 在真实布局里是兄弟目录；万一被指到同一棵树上，取更深的那条根。
    let mut best: Option<(usize, UserRelPath)> = None;
    for root in [UserRootKind::Home, UserRootKind::Data] {
        let guest_root = match root {
            UserRootKind::Home => env.home_root(),
            UserRootKind::Data => env.data_root(),
        };
        if guest_root.as_os_str().is_empty() {
            continue;
        }
        let Ok(host_root) = env.path_map().to_host(guest_root) else {
            continue;
        };
        let host_root = host.canonicalize(&host_root).unwrap_or(host_root);
        let Ok(rel) = abs.strip_prefix(&host_root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let Ok(stored) = UserRelPath::new(root, rel) else {
            continue;
        };
        let depth = host_root.components().count();
        if best.as_ref().is_none_or(|(current, _)| depth > *current) {
            best = Some((depth, stored));
        }
    }
    best.map(|(_, stored)| stored.encode())
}

/// 保存附件字节到用户卷（**环境版**）。兼容包装：默认 `source = upload`，内部走
/// [`AttachmentManager::create_bytes`]（新布局 `data:attachments/{bucket}/{id}_{name}` + 表行）。
pub fn save_attachment_bytes_in(
    env: &dyn Environment,
    conversation_id: &str,
    _attachment_id: &str,
    bytes: &[u8],
    file_name: &str,
) -> Result<String> {
    save_attachment_bytes_in_with_source(env, conversation_id, bytes, file_name, SOURCE_UPLOAD)
}

/// 带来源标记的附件写入（`generated` / `webhook` / `reply` / `audio` …）。
pub fn save_attachment_bytes_in_with_source(
    env: &dyn Environment,
    conversation_id: &str,
    bytes: &[u8],
    file_name: &str,
    source: &str,
) -> Result<String> {
    if conversation_id.trim().is_empty() {
        anyhow::bail!("conversation_id required");
    }
    let scope = MediaScope::for_conversation(conversation_id)?;
    let manager = AttachmentManager::new()?;
    let record = manager.create_bytes(&scope, env, bytes, file_name, source)?;
    Ok(record.storage_rel_path)
}

/// 过渡期签名：自己取环境（用户卷宿主视图）后委托 [`save_attachment_bytes_with_source`]。
pub fn save_attachment_bytes(
    conversation_id: &str,
    _attachment_id: &str,
    bytes: &[u8],
    file_name: &str,
) -> Result<String> {
    save_attachment_bytes_with_source(conversation_id, bytes, file_name, SOURCE_UPLOAD)
}

/// 带来源标记的附件写入（自取环境）。
pub fn save_attachment_bytes_with_source(
    conversation_id: &str,
    bytes: &[u8],
    file_name: &str,
    source: &str,
) -> Result<String> {
    if conversation_id.trim().is_empty() {
        anyhow::bail!("conversation_id required");
    }
    let scope = MediaScope::for_conversation(conversation_id)?;
    let env = scope.write_env()?;
    let manager = AttachmentManager::new()?;
    let record = manager.create_bytes(&scope, env.as_ref(), bytes, file_name, source)?;
    Ok(record.storage_rel_path)
}

/// Copy a local filesystem file into the conversation sandbox (no base64 / full-buffer IPC).
///
/// Used by desktop Composer when the user picks or drops a path (videos included —
/// they are stored like any other attachment).
///
/// **环境版**：源是宿主文件选择器给出的绝对路径（不在用户卷里，只能按宿主读），
/// 目标经 `env` 落盘。读取体积受 [`ensure_composer_attachment_size`] 约束。
pub fn save_attachment_from_path_in(
    env: &dyn Environment,
    conversation_id: &str,
    source_path: &Path,
    file_name: &str,
) -> Result<String> {
    if conversation_id.trim().is_empty() {
        anyhow::bail!("conversation_id required");
    }
    let scope = MediaScope::for_conversation(conversation_id)?;
    let manager = AttachmentManager::new()?;
    let record = manager.create_from_path(&scope, env, source_path, file_name, SOURCE_UPLOAD)?;
    Ok(record.storage_rel_path)
}

/// 过渡期签名：自己取环境后委托 [`save_attachment_from_path_in`]。
pub fn save_attachment_from_path(
    conversation_id: &str,
    source_path: &Path,
    file_name: &str,
) -> Result<String> {
    if conversation_id.trim().is_empty() {
        anyhow::bail!("conversation_id required");
    }
    let scope = MediaScope::for_conversation(conversation_id)?;
    let env = scope.write_env()?;
    let manager = AttachmentManager::new()?;
    let record =
        manager.create_from_path(&scope, env.as_ref(), source_path, file_name, SOURCE_UPLOAD)?;
    Ok(record.storage_rel_path)
}

/// 按短 id 找附件（经 [`AttachmentManager::find_for_conversation`]）：先查 `attachments` 表
/// （带会话 owner 校验），未命中再扫旧布局的会话目录 `data:attachments/{conv}/`
/// （文件存成 `<short_id>_<原名>`）并按需回填表行。
///
/// 附件不一定要先进过某条消息：ask 卡片上传的文件只有 tool 返回里的字符串，
/// 消息里没有 `attachments` 条目。按 `attachmentId` 解析时消息里查不到，就落到
/// 这里——新布局按 id 分桶查表，旧布局靠文件名的短 id 前缀作索引。
pub fn find_stored_attachment_in_conversation(
    conversation_id: &str,
    short_id: &str,
) -> Result<Option<crate::models::MediaAttachment>> {
    let id = short_id.trim().to_ascii_lowercase();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let manager = AttachmentManager::new()?;
    manager.find_for_conversation(conversation_id, &id)
}

/// 粗分类型；`media_understand` 真正看的是 mime 和扩展名。
pub(crate) fn attachment_kind_for_name(file_name: &str) -> String {
    let lower = file_name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "heic" | "heif" | "tiff" => "image",
        "mp3" | "wav" | "m4a" | "aac" | "ogg" | "flac" | "opus" => "audio",
        "mp4" | "m4v" | "mov" | "webm" | "mkv" | "mpeg" | "mpg" | "avi" => "video",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "csv" | "json" => {
            "document"
        }
        _ => "file",
    }
    .to_string()
}

/// 读取媒体字节。**不读线程身份**：先按「无 actor」解析，被拒后再走 unscoped
/// （归属由 rel 自带的会话段决定），因此后台线程与回合线程结果一致。
pub fn read_media_bytes(storage_rel_path: &str) -> Result<Vec<u8>> {
    let path = match media_abs_path(None, storage_rel_path) {
        Ok(p) => p,
        Err(e) if e.to_string().contains("media access denied") => {
            log::info!(
                "read_media_bytes: session access denied for {storage_rel_path}, trying unscoped"
            );
            media_abs_path_unscoped(storage_rel_path)?
        }
        Err(e) => return Err(e),
    };
    host_io()
        .read_file(&path)
        .with_context(|| format!("read media file {}", path.display()))
}

/// Absolute path, MIME, and file name for HTTP download/stream handlers (storage rel).
///
/// `actor` 由 HTTP 入口显式给出（请求已认证的用户）；没有 fallback，拿不到就拒绝。
pub fn chat_media_file_meta(
    actor: Option<&str>,
    storage_rel_path: &str,
) -> Result<(PathBuf, String, String)> {
    let path = media_abs_path(actor, storage_rel_path)?;
    media_file_meta_from_path(&path)
}

/// Absolute path, MIME, and file name for HTTP handlers resolving arbitrary media refs.
pub fn chat_media_ref_file_meta(media_ref: &str) -> Result<(PathBuf, String, String)> {
    let trimmed = media_ref.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty media ref");
    }
    let rel = trimmed
        .strip_prefix(MEDIA_URI_SCHEME)
        .map(str::trim)
        .unwrap_or(trimmed);
    let path = resolve_local_media_path(rel)?;
    if !is_file_in(host_io().as_ref(), &path) {
        anyhow::bail!("media file not found: {}", path.display());
    }
    media_file_meta_from_path(&path)
}

fn media_file_meta_from_path(path: &Path) -> Result<(PathBuf, String, String)> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment")
        .to_string();
    let mime_type = mime_from_path(path);
    Ok((path.to_path_buf(), mime_type, file_name))
}

/// `{conv}/{id}.bin` -> `{conv}/{id}.wav` when the wav file already exists on disk.
pub fn stored_wav_sibling_rel(storage_rel_path: &str) -> Option<String> {
    let rel = storage_rel_path.trim().trim_start_matches('/');
    let lower = rel.to_ascii_lowercase();
    if !lower.ends_with(".bin") {
        return None;
    }
    let wav_rel = format!("{}wav", &rel[..rel.len() - 3]);
    // 同目录的 wav 兄弟文件：归属由 rel 自带，不读线程身份。
    let path = match media_abs_path_unscoped(&wav_rel) {
        Ok(p) => p,
        Err(_) => return None,
    };
    if is_file_in(host_io().as_ref(), &path) {
        Some(wav_rel)
    } else {
        None
    }
}

/// Parse storage rel into `(conversation_segment, attachment_id_stem)`.
/// Supports legacy `{conv}/{file}` and `{user}/{conv}/{file}` layouts.
pub fn parse_conversation_media_ids(storage_rel_path: &str) -> Option<(String, String)> {
    let parsed = parse_storage_rel(storage_rel_path).ok()?;
    let conv = parsed.conversation_segment;
    let stem = parsed
        .file_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(parsed.file_name.as_str());
    if conv.is_empty() || stem.is_empty() {
        return None;
    }
    Some((conv, stem.to_string()))
}

pub fn conversation_media_abs_to_rel(path: &Path) -> Option<String> {
    let root = match conversation_media_root() {
        Ok(r) => r,
        Err(_) => return None,
    };
    let rel = match path.strip_prefix(&root) {
        Ok(r) => r,
        Err(_) => return None,
    };
    Some(rel.to_string_lossy().replace('\\', "/"))
}

fn wav_sibling_abs_path(path: &Path) -> Option<PathBuf> {
    let name = path.file_name().and_then(|n| n.to_str())?;
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".bin") {
        return None;
    }
    let wav_name = format!("{}wav", &name[..name.len() - 3]);
    let wav_path = path.with_file_name(wav_name);
    if is_file_in(host_io().as_ref(), &wav_path) {
        Some(wav_path)
    } else {
        None
    }
}

/// 聊天附件预览。
///
/// `env` **必填**：环境由调用方按身份解析（有会话 → `env_for_conversation`；没有 →
/// 当前用户的环境）。这里不再按路径长相「猜」环境，也不再有「宿主读失败再试环境」
/// 之类的跨档位回落。
///
/// 档位只按 [`crate::env::EnvKind`] 判：
///
/// - `Local`：`storage_rel_path` 解成宿主路径直读（附件就在这台机器上）；
/// - 其余档位（docker / envd / 桌面容器）：一律解成**容器坐标**再经该环境读
///   （见 [`media_path_in_env`]：`data:` / `home:` 用户卷编码、历史 v2 键、路径表翻译），
///   读不到就报错、**不回落宿主直读**。
pub fn read_chat_media_preview_in_env(
    actor: Option<&str>,
    storage_rel_path: &str,
    env: &std::sync::Arc<dyn crate::env::Environment>,
) -> Result<ChatMediaPreview> {
    if env.kind() == crate::env::EnvKind::Local {
        let path = media_abs_path(actor, storage_rel_path)?;
        return read_file_preview(&path, env);
    }
    let guest = media_path_in_env(env.as_ref(), storage_rel_path).map_err(|error| {
        log::warn!(
            "chat media preview: sandbox refuses host fallback rel={storage_rel_path}: {error:#}"
        );
        error
    })?;
    let path = wav_sibling_in_env(env.as_ref(), &guest);
    log::info!(
        "chat media preview via environment rel={storage_rel_path} guest={}",
        path.display()
    );
    let body = crate::workspace_read::media_body_for_streaming(
        env.as_ref(),
        &path,
        MEDIA_REF_ENV_PREVIEW_MAX_BYTES,
    )
    .with_context(|| format!("read chat media {storage_rel_path} via environment"))?;
    let bytes = read_media_body(body)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("attachment")
        .to_string();
    let mime_type = mime_from_path(&path);
    finish_media_preview(bytes, &file_name, &mime_type, None, env)
}

/// 聊天附件下载 / 流式播放的字节来源。规则同 [`read_chat_media_preview_in_env`]。
pub fn chat_media_body_in_env(
    actor: Option<&str>,
    storage_rel_path: &str,
    env: &dyn crate::env::Environment,
    max_bytes: u64,
) -> Result<(crate::workspace_read::WorkspaceMediaBody, String, String)> {
    if env.kind() != crate::env::EnvKind::Local {
        let guest = media_path_in_env(env, storage_rel_path).map_err(|error| {
            log::warn!(
                "chat media body: sandbox refuses host fallback rel={storage_rel_path}: {error:#}"
            );
            error
        })?;
        log::info!(
            "chat media body via environment rel={storage_rel_path} guest={}",
            guest.display()
        );
        let body = crate::workspace_read::media_body_for_streaming(env, &guest, max_bytes)
            .with_context(|| format!("read chat media {storage_rel_path} via environment"))?;
        let file_name = guest
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("attachment")
            .to_string();
        let mime_type = mime_from_path(&guest);
        return Ok((body, mime_type, file_name));
    }
    let (path, mime_type, file_name) = chat_media_file_meta(actor, storage_rel_path)?;
    Ok((
        crate::workspace_read::WorkspaceMediaBody::HostPath(path),
        mime_type,
        file_name,
    ))
}

/// 沙箱档位下把 `storage_rel_path` 解成**环境内路径**（容器坐标）。
///
/// 附件写入用的是 `data:attachments/{id[..4]}/{id}_{name}`（[`crate::user_data_paths::UserRelPath::encode`]；
/// 旧布局 `data:attachments/{conv}/{id}_{name}` 只读兼容），
/// 这类路径本来就在容器里可见（`users/{key}/home/.pointer` → `~/.pointer`，`users/{key}/home` → `/home/pointer`），
/// 只是没被解码。回落顺序：
///
/// 1. `data:` / `home:` 用户卷编码 → `env.data_root()` / `env.home_root()` 拼上 rel 自带段
///    （`..`、绝对路径由 [`crate::user_data_paths::UserRelPath::decode`] 拒绝）。
/// 2. 历史 v2 键 `v2/{user}/{kind}/{conv}/{file}` → guest `~/.pointer/...`（[`v2_guest_data_path`]，逻辑不变）。
/// 3. 其余（`conversation-media/…`、`generated-media/…`）→ 宿主路径再经路径表翻成环境路径；
///    映射不出来就报「文件不在会话数据卷内」，**不回落宿主直读**。
pub fn media_path_in_env(
    env: &dyn crate::env::Environment,
    storage_rel_path: &str,
) -> Result<PathBuf> {
    if crate::user_data_paths::is_host_absolute(storage_rel_path) {
        log::warn!("media: refuse host absolute path {storage_rel_path}");
        anyhow::bail!("宿主绝对路径不能打开");
    }
    let raw = storage_rel_path.trim();
    let declared_user_rel = raw.starts_with("data:") || raw.starts_with("home:");
    if declared_user_rel || crate::user_data_paths::UserRelPath::decode(raw).is_ok() {
        // 声明成用户卷的路径解析失败就拒绝，不再改判成别的布局（`..` / 绝对段一律不落地）。
        let stored = crate::user_data_paths::UserRelPath::decode(raw)
            .with_context(|| format!("无效的用户卷路径: {storage_rel_path}"))?;
        let root = match stored.root {
            crate::user_data_paths::UserRootKind::Home => env.home_root(),
            crate::user_data_paths::UserRootKind::Data => env.data_root(),
        };
        if root.as_os_str().is_empty() {
            anyhow::bail!("会话环境缺少目录根: {storage_rel_path}");
        }
        let path = root.join(&stored.rel);
        if !path.starts_with(root) {
            anyhow::bail!("文件不在会话数据卷内: {storage_rel_path}");
        }
        return Ok(path);
    }
    if let Ok(guest) = v2_guest_data_path(storage_rel_path) {
        return Ok(guest);
    }
    let host = media_abs_path_unscoped(storage_rel_path)?;
    env.path_map()
        .to_agent(&host)
        .with_context(|| format!("文件不在会话数据卷内: {storage_rel_path}"))
}

/// v2 `storage_rel_path` → guest `/home/pointer/.pointer/{kind}/{conversation}/{file}`.
fn v2_guest_data_path(storage_rel_path: &str) -> Result<PathBuf> {
    let parsed = parse_storage_rel(storage_rel_path)?;
    if !parsed.versioned {
        anyhow::bail!("not a v2 data-volume path");
    }
    let kind = parsed.kind.as_deref().unwrap_or("attachments");
    let mut path = PathBuf::from(crate::workspace_resolve::SANDBOX_DATA_ROOT);
    for segment in kind.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            anyhow::bail!("invalid v2 data kind");
        }
        path.push(segment);
    }
    if parsed.conversation_segment.is_empty()
        || parsed.conversation_segment == "."
        || parsed.conversation_segment == ".."
        || parsed.file_name.is_empty()
        || parsed.file_name.contains('/')
        || parsed.file_name == "."
        || parsed.file_name == ".."
    {
        anyhow::bail!("invalid v2 data path");
    }
    path.push(&parsed.conversation_segment);
    path.push(&parsed.file_name);
    Ok(path)
}

fn wav_sibling_in_env(env: &dyn crate::env::Environment, path: &Path) -> PathBuf {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return path.to_path_buf();
    };
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".bin") {
        return path.to_path_buf();
    }
    let wav_name = format!("{}wav", &name[..name.len() - 3]);
    let wav_path = path.with_file_name(wav_name);
    match env.metadata(&wav_path) {
        Ok(meta) if meta.is_file => wav_path,
        Ok(_) => path.to_path_buf(),
        Err(_) => path.to_path_buf(),
    }
}

fn read_media_body(body: crate::workspace_read::WorkspaceMediaBody) -> Result<Vec<u8>> {
    match body {
        crate::workspace_read::WorkspaceMediaBody::HostPath(host) => host_io()
            .read_file(&host)
            .with_context(|| format!("read media file {}", host.display())),
        crate::workspace_read::WorkspaceMediaBody::Inline(bytes) => Ok(bytes),
    }
}

/// Preview a media reference from assistant `MEDIA:` markers or attachment metadata.
pub fn read_media_ref_preview(media_ref: &str) -> Result<ChatMediaPreview> {
    let trimmed = media_ref.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty media ref");
    }

    let rel = trimmed
        .strip_prefix(MEDIA_URI_SCHEME)
        .map(str::trim)
        .unwrap_or(trimmed);

    if path_has_traversal(rel) {
        anyhow::bail!("media path traversal not allowed: {rel}");
    }

    let path = resolve_local_media_path(rel)?;
    // 这条路径解析出来的是**宿主应用数据**里的附件（`resolve_local_media_path`）：
    // 读取与转码显式给宿主环境，不按部署档位猜。沙箱档位的 guest 路径由
    // [`read_media_ref_preview_in_env`] 的 env 分支接手。
    let host = crate::env::host_env();
    assert_app_media_preview_allowed(host.as_ref(), &path)?;
    read_file_preview(&path, &host)
}

/// 沙箱档位下媒体引用预览的整段读上限（32 MB，与工作区在线预览同一口径）。
pub const MEDIA_REF_ENV_PREVIEW_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// 沙箱档位下媒体引用**下载**的整段读上限（256 MB）。
///
/// 沙箱档位（docker / envd）字节一律经 Environment 整段读进内存；超过上限明确报错，
/// 不静默截断。local 恒等映射仍走宿主流式，不受此上限约束。
pub const MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// 媒体引用在**会话环境内**的路径。
///
/// 只有绝对路径才按会话环境解析：相对 / 存储 rel 路径（用户卷 `data:attachments/…`、
/// app-data 的 `conversation-media/…` 等）由各自的宿主解析负责，宿主解析失败就是真的没有，
/// 不该拿去环境里猜。
pub fn media_ref_env_path(media_ref: &str) -> Result<PathBuf> {
    let trimmed = media_ref.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty media ref");
    }
    let rel = trimmed
        .strip_prefix(MEDIA_URI_SCHEME)
        .map(str::trim)
        .unwrap_or(trimmed);
    if path_has_traversal(rel) {
        anyhow::bail!("media path traversal not allowed: {rel}");
    }
    let path = PathBuf::from(rel);
    if !path.is_absolute() {
        anyhow::bail!("media ref is not an absolute path: {rel}");
    }
    Ok(path)
}

/// 媒体引用的字节来源：按**环境档位**决定读哪一侧，不按「哪边读得到」兜底。
///
/// - `env = None` 或 `kind() == Local`：宿主口径（[`chat_media_ref_file_meta`]），
///   交回 [`crate::workspace_read::WorkspaceMediaBody::HostPath`] 走宿主流式；
/// - 其余档位（`Headless` / `Desktop`）：只走会话环境。沙箱里的 `MEDIA:` 引用是
///   环境内路径（`~/.pointer/...`），宿主上没有这个文件——先试宿主只会把「容器里有」
///   读成「文件不存在」。
///
/// 不做「先宿主、失败再环境」的两段式：应用数据里的历史附件（`conversation-media/`
/// 这类相对路径）在沙箱档位下不在环境里，读不到就报错，不回落宿主。
///
/// 字节来源判定复用 [`crate::workspace_read::media_body_for_streaming`]：local 恒等
/// → 宿主流式；沙箱档位一律经环境读（有上限）。
pub fn media_ref_body_in_env(
    media_ref: &str,
    env: Option<&dyn crate::env::Environment>,
    max_bytes: u64,
) -> Result<(crate::workspace_read::WorkspaceMediaBody, String, String)> {
    let Some(env) = env else {
        return media_ref_body_on_host(media_ref);
    };
    if env.kind() == crate::env::EnvKind::Local {
        return media_ref_body_on_host(media_ref);
    }
    // 只有绝对路径是环境内路径；相对 / 存储 rel 路径是宿主应用数据里的附件，
    // 环境里没有对应的文件——报错，不回落宿主。
    let path = media_ref_env_path(media_ref).map_err(|error| {
        log::warn!("media ref body: sandbox refuses host fallback ref={media_ref}: {error:#}");
        error
    })?;
    let body = crate::workspace_read::media_body_for_streaming(env, &path, max_bytes)
        .with_context(|| format!("read media ref {media_ref} from session env"))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("attachment")
        .to_string();
    let mime_type = mime_from_path(&path);
    Ok((body, mime_type, file_name))
}

/// 宿主口径的媒体引用字节：只在 `env = None` / `Local` 档位用（宿主流式，不进内存）。
fn media_ref_body_on_host(
    media_ref: &str,
) -> Result<(crate::workspace_read::WorkspaceMediaBody, String, String)> {
    let (path, mime_type, file_name) = chat_media_ref_file_meta(media_ref)?;
    Ok((
        crate::workspace_read::WorkspaceMediaBody::HostPath(path),
        mime_type,
        file_name,
    ))
}

/// 同 [`read_media_ref_preview`]，但按**会话环境**决定读哪一侧。
///
/// - `env = None` 或 `kind() == Local`：宿主口径（[`read_media_ref_preview`]）；
/// - 其余档位（`Headless` / `Desktop`）：只走会话环境。沙箱里的 `MEDIA:` 引用是
///   环境内路径（`~/.pointer/...`），宿主上没有这个文件——先试宿主只会把「容器里有」
///   读成「文件不存在」。
///
/// 不做「先宿主、失败再环境」的两段式：应用数据里的历史附件（`conversation-media/`
/// 这类相对路径）在沙箱档位下不在环境里，读不到就报错，不回落宿主。
pub fn read_media_ref_preview_in_env(
    media_ref: &str,
    env: Option<&dyn crate::env::Environment>,
) -> Result<ChatMediaPreview> {
    let Some(env) = env else {
        return read_media_ref_preview(media_ref);
    };
    if env.kind() == crate::env::EnvKind::Local {
        return read_media_ref_preview(media_ref);
    }
    // 只有绝对路径是环境内路径；相对 / 存储 rel 路径是宿主应用数据里的附件，
    // 环境里没有对应的文件。
    let path = media_ref_env_path(media_ref)?;
    let body = crate::workspace_read::media_body_for_streaming(
        env,
        &path,
        MEDIA_REF_ENV_PREVIEW_MAX_BYTES,
    )
    .with_context(|| format!("read media ref {media_ref} from session env"))?;
    let bytes = match body {
        crate::workspace_read::WorkspaceMediaBody::HostPath(host) => host_io()
            .read_file(&host)
            .with_context(|| format!("read media file {}", host.display()))?,
        crate::workspace_read::WorkspaceMediaBody::Inline(bytes) => bytes,
    };
    Ok(ChatMediaPreview {
        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        mime_type: mime_from_path(&path),
        file_name: path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("attachment")
            .to_string(),
    })
}

fn read_file_preview(
    path: &Path,
    env: &std::sync::Arc<dyn crate::env::Environment>,
) -> Result<ChatMediaPreview> {
    assert_app_media_preview_allowed(env.as_ref(), path)?;
    // 这条路径是宿主口径（附件库 / 应用数据）：读字节问宿主环境，
    // 会话环境的可见范围只有该用户的 home / data，答不了应用数据里的旧附件。
    let io = host_io();
    if let Some(wav_path) = wav_sibling_abs_path(path) {
        let bytes = io
            .read_file(&wav_path)
            .with_context(|| format!("read persisted wav {}", wav_path.display()))?;
        let file_name = wav_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio.wav")
            .to_string();
        return Ok(ChatMediaPreview {
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            mime_type: "audio/wav".into(),
            file_name,
        });
    }
    let bytes = io
        .read_file(path)
        .with_context(|| format!("read media file {}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment")
        .to_string();
    let mime_type = mime_from_path(path);
    finish_media_preview(bytes, &file_name, &mime_type, Some(path), env)
}

fn finish_media_preview(
    bytes: Vec<u8>,
    file_name: &str,
    mime_type: &str,
    storage_abs: Option<&Path>,
    env: &std::sync::Arc<dyn crate::env::Environment>,
) -> Result<ChatMediaPreview> {
    let mime_lower = mime_type.to_ascii_lowercase();
    let needs_audio_transcode = mime_lower.starts_with("audio/") && mime_lower != "audio/wav"
        || file_name.to_ascii_lowercase().ends_with(".bin");
    if needs_audio_transcode && crate::media::ffmpeg::ffmpeg_available(env) {
        let storage_ctx = storage_abs
            .and_then(conversation_media_abs_to_rel)
            .map(|rel| {
                let (conv, id) =
                    parse_conversation_media_ids(&rel).unwrap_or((String::new(), String::new()));
                crate::media::audio::AudioStorageContext {
                    storage_rel_path: Some(rel),
                    conversation_id: conv,
                    attachment_id: id,
                }
            });
        match crate::media::audio::prepare_audio_bytes_for_asr_cached(
            env,
            &bytes,
            mime_type,
            file_name,
            storage_ctx.as_ref(),
        ) {
            Ok(prepared) if prepared.mime_type == "audio/wav" => {
                return Ok(ChatMediaPreview {
                    data_base64: base64::engine::general_purpose::STANDARD.encode(&prepared.bytes),
                    mime_type: prepared.mime_type,
                    file_name: prepared.file_name,
                });
            }
            Err(e) => {
                log::warn!(
                    "media preview: audio transcode failed for {}: {:#}",
                    file_name,
                    e
                );
            }
            _ => {}
        }
    }
    Ok(ChatMediaPreview {
        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        mime_type: mime_type.to_string(),
        file_name: file_name.to_string(),
    })
}

pub(crate) fn mime_from_path(path: &Path) -> String {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png".into(),
        Some("jpg") | Some("jpeg") => "image/jpeg".into(),
        Some("gif") => "image/gif".into(),
        Some("webp") => "image/webp".into(),
        Some("pdf") => "application/pdf".into(),
        Some("txt") => "text/plain".into(),
        Some("md") => "text/markdown".into(),
        Some("json") => "application/json".into(),
        Some("mp4") | Some("m4v") => "video/mp4".into(),
        Some("webm") => "video/webm".into(),
        Some("mov") => "video/quicktime".into(),
        Some("mkv") => "video/x-matroska".into(),
        Some("mp3") => "audio/mpeg".into(),
        Some("wav") => "audio/wav".into(),
        Some("m4a") => "audio/mp4".into(),
        Some("aac") => "audio/aac".into(),
        Some("ogg") => "audio/ogg".into(),
        Some("flac") => "audio/flac".into(),
        _ => "application/octet-stream".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn sandbox_attachment_filename_contains_twelve_hex_id() {
        let dir = std::env::temp_dir().join(format!("pointer-store-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let io = host_io();
        let (id, path) = reserve_attachment_file_in(io.as_ref(), &dir, "Quarterly report.pdf")
            .expect("reserve");
        io.write_file(&path, b"test").expect("write");
        let rel = format!(
            "session-sandboxes/user-1/attachments/{}",
            path.file_name().unwrap().to_string_lossy()
        );

        assert_eq!(id.len(), SHORT_ATTACHMENT_ID_LEN);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(
            short_attachment_id_from_sandbox_rel(&rel).as_deref(),
            Some(id.as_str())
        );
        assert!(is_file_in(io.as_ref(), &path));

        fs::remove_dir_all(dir).unwrap();
    }

    /// 守卫（local 档位）：媒体卷的根就是宿主那两棵树，不建 `users/<uid>`。
    ///
    /// 这条锁住 [`user_volume_env`]：它一旦自己拼 `users_root()`，读回与写进就会
    /// 判到两棵不同的树上（local 档位没有 per-user 树）。
    #[test]
    fn local_tier_media_volume_roots_are_the_host_roots() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());
        let _home =
            crate::storage::TestPointerHome::set(data.path().join("host-home").join(".pointer"));
        let _tier = crate::env::TestTierOverride::set(crate::env::provider::Tier::Local);

        let env = user_volume_env("portal:fanwei1", "conv-1").expect("volume env");
        let app_data = crate::storage::app_data_dir().unwrap();
        let host_home = crate::storage::host_home_dir().unwrap();
        // 环境里的根会 canonicalize（macOS 的 /var → /private/var），比较前统一。
        assert_eq!(
            env.home_root().canonicalize().unwrap(),
            host_home.canonicalize().unwrap(),
            "local 档位的媒体卷 home 就是宿主家目录"
        );
        assert_eq!(
            env.data_root().canonicalize().unwrap(),
            host_home.join(".pointer").canonicalize().unwrap(),
            "local 档位的媒体卷 data 就是家目录下的 ~/.pointer"
        );
        assert!(!app_data.join("users").exists(), "local 档位不建 users/");
        // 另一个账号看到的是同一份卷。
        let other = user_volume_env("portal:fanwei2", "conv-2").expect("volume env");
        assert_eq!(other.home_root(), env.home_root());
        assert_eq!(other.data_root(), env.data_root());
        crate::storage::clear_test_app_data_dir();
    }

    #[test]
    fn short_id_parser_rejects_non_attachment_names() {
        assert!(
            short_attachment_id_from_sandbox_rel("session-sandboxes/user-1/notes/report.pdf")
                .is_none()
        );
        assert!(short_attachment_id_from_sandbox_rel(
            "session-sandboxes/user-1/attachments/abcdef_notes.pdf"
        )
        .is_none());
    }

    #[test]
    fn save_attachment_from_path_copies_without_loading_all_bytes_in_caller() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());

        let src_dir = tempfile::tempdir().expect("src");
        let src = src_dir.path().join("photo.png");
        let payload = {
            let mut bytes = vec![0x89u8, 0x50, 0x4E, 0x47];
            bytes.extend(vec![7u8; 64_000]);
            bytes
        };
        fs::write(&src, &payload).expect("write src");

        let rel = save_attachment_from_path("conv-path-copy", &src, "photo.png").expect("copy");
        assert!(
            rel.starts_with("data:attachments/"),
            "expected user data rel, got {rel}"
        );
        assert!(rel.contains("attachments/"));
        assert!(rel.ends_with("_photo.png") || rel.contains("_photo.png"));

        let dest = media_abs_path(None, &rel).expect("resolve");
        assert_eq!(fs::read(&dest).expect("read dest"), payload);

        let _ = fs::remove_dir_all(data.path());
    }

    #[test]
    fn save_attachment_from_path_accepts_video_as_normal_attachment() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());

        let src_dir = tempfile::tempdir().expect("src");
        let src = src_dir.path().join("clip.mp4");
        let payload = {
            let mut bytes = vec![0u8, 0, 0, 0x18];
            bytes.extend_from_slice(b"ftypmp42");
            bytes.extend(vec![9u8; 32_000]);
            bytes
        };
        fs::write(&src, &payload).expect("write src");

        let rel = save_attachment_from_path("conv-path-video", &src, "clip.mp4")
            .expect("video should be stored as a normal attachment");
        assert!(rel.starts_with("data:attachments/"), "{rel}");
        assert!(rel.ends_with("_clip.mp4"), "{rel}");

        let dest = media_abs_path(None, &rel).expect("resolve");
        assert_eq!(fs::read(&dest).expect("read dest"), payload);

        let manager = crate::media::manager::AttachmentManager::new().expect("manager");
        let records = manager
            .list_by_conversation("conv-path-video")
            .expect("list attachments");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].kind, "video");
        assert_eq!(records[0].mime_type, "video/mp4");
        assert_eq!(records[0].size_bytes, payload.len() as u64);

        let _ = fs::remove_dir_all(data.path());
    }

    #[test]
    fn v2_attachment_is_not_resolved_under_app_data_v2_prefix() {
        let _lock = crate::storage::test_app_data_dir_lock();
        let data = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(data.path().to_path_buf());
        let rel = save_attachment_bytes("conv-v2-read", "ignored", b"hello-v2", "note.txt")
            .expect("save");
        assert!(rel.starts_with("data:attachments/"), "{rel}");
        let path = crate::media::resolve::resolve_local_media_path(&rel).expect("resolve v2");
        assert_eq!(fs::read(&path).expect("read"), b"hello-v2");
        let mistaken = data.path().join(rel.trim_start_matches('/'));
        assert_ne!(path, mistaken);
        assert!(!mistaken.exists());
    }

    #[test]
    fn absolute_storage_rel_is_not_opened() {
        let tmp = tempfile::tempdir().expect("tmp");
        let secret = tmp.path().join("secret.txt");
        fs::write(&secret, b"host-secret").expect("write");
        let err = media_abs_path(None, &secret.display().to_string()).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("宿主绝对路径不能打开"), "{msg}");
        assert!(!msg.contains("host-secret"), "{msg}");
    }

    fn volume_env(root: &Path) -> (crate::env::LocalEnv, PathBuf, PathBuf) {
        let home = root.join("home");
        let data = root.join("data");
        let workspace = data.join("workspaces");
        for dir in [&home, &data, &workspace] {
            fs::create_dir_all(dir).expect("dir");
        }
        (
            crate::env::LocalEnv::for_user(&home, &data, &workspace),
            home,
            data,
        )
    }

    #[test]
    fn user_volume_rel_encodes_data_and_home_roots() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (env, home, data) = volume_env(tmp.path());

        let in_data = data
            .join("workspaces")
            .join("x")
            .join("f4755a4a7c9e_fw.txt");
        fs::create_dir_all(in_data.parent().expect("parent")).expect("dir");
        fs::write(&in_data, b"data-bytes").expect("write");
        let rel = user_volume_rel_from_abs(&env, &in_data).expect("data rel");
        assert_eq!(rel, "data:workspaces/x/f4755a4a7c9e_fw.txt");
        // 短 ID 沿用文件名里已有的 12 位前缀，不另起规则。
        assert_eq!(
            short_attachment_id_from_sandbox_rel(&rel).as_deref(),
            Some("f4755a4a7c9e")
        );

        let in_home = home.join(".pointer").join("notes").join("a.txt");
        fs::create_dir_all(in_home.parent().expect("parent")).expect("dir");
        fs::write(&in_home, b"home-bytes").expect("write");
        assert_eq!(
            user_volume_rel_from_abs(&env, &in_home).as_deref(),
            Some("home:.pointer/notes/a.txt")
        );

        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, b"x").expect("write");
        assert!(user_volume_rel_from_abs(&env, &outside).is_none());
    }

    /// 符号链接指向卷外时，canonicalize 后不再落在卷根下 → 不编码。
    #[cfg(unix)]
    #[test]
    fn user_volume_rel_rejects_symlink_escape() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (env, _home, data) = volume_env(tmp.path());
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, b"secret").expect("write");
        let link = data.join("workspaces").join("leak.txt");
        std::os::unix::fs::symlink(&outside, &link).expect("symlink");
        assert!(user_volume_rel_from_abs(&env, &link).is_none());
    }

    /// 整机恒等映射 / 未绑定环境没有「用户卷」，一律不编码。
    #[test]
    fn user_volume_rel_refuses_host_passthrough_env() {
        let tmp = tempfile::tempdir().expect("tmp");
        let env = crate::env::LocalEnv::new(tmp.path());
        let file = tmp.path().join("a.txt");
        fs::write(&file, b"x").expect("write");
        assert!(user_volume_rel_from_abs(&env, &file).is_none());
        let process = crate::env::process_io();
        assert!(user_volume_rel_from_abs(process.as_ref(), &file).is_none());
    }
}
