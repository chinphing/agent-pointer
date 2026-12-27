//! Unified local media path resolution under [`crate::storage::app_data_dir`].
//!
//! Conversation attachment rel paths (`{conv}/{name}_{suffix}`) always resolve via
//! [`super::store::media_abs_path`] — never via process `cwd`.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::storage::app_data_dir;

use super::access::{
    is_user_filesystem_path, normalize_user_path, path_has_traversal, recover_nested_absolute_path,
};
use super::store::{
    is_app_data_subtree_rel, media_abs_path, media_abs_path_unscoped, CONVERSATION_MEDIA_DIR,
};

/// True for persisted attachment rel paths (not user absolute/`~/` paths).
pub fn is_storage_rel_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_user_filesystem_path(trimmed) {
        return false;
    }
    let rel = trimmed.trim_start_matches('/');
    !rel.is_empty()
        && !path_has_traversal(rel)
        && !is_app_data_subtree_rel(rel)
        && rel.contains('/')
}

/// 宿主资源（`{app_data}` 下的旧媒体库 / 生成媒体）的存在性。
///
/// 这类路径不属于任何用户卷，只有宿主上有：绑定会话也照旧问宿主——它不在会话环境里。
fn host_entry_exists(path: &std::path::Path) -> bool {
    crate::env::process_io()
        .metadata(path)
        .map(|meta| meta.is_file || meta.is_dir)
        .unwrap_or(false)
}

fn host_is_file(path: &std::path::Path) -> bool {
    crate::env::process_io()
        .metadata(path)
        .map(|meta| meta.is_file)
        .unwrap_or(false)
}

/// 用户卷候选路径的存在性（**会话口径**）。
///
/// 绑定会话环境时问环境：入参可能是宿主路径（容器挂载源），先经路径表翻成环境坐标再问。
/// 宿主上的同名文件**不算数**——它不是会话产物；问不到就是不存在，不回落宿主直读。
/// 未绑定时问宿主进程环境（Local 部署里这条路径就是本机路径）。
fn session_entry_exists(
    session: Option<&crate::env::SessionEnv>,
    path: &std::path::Path,
) -> bool {
    let Some(session) = session else {
        return host_entry_exists(path);
    };
    let env = session.environment();
    if let Ok(meta) = env.metadata(path) {
        return meta.is_file || meta.is_dir;
    }
    if !env.path_map().is_host_passthrough() {
        if let Ok(guest) = env.path_map().to_agent(path) {
            return env
                .metadata(&guest)
                .map(|meta| meta.is_file || meta.is_dir)
                .unwrap_or(false);
        }
    }
    false
}

/// Resolve a local media path to an existing file or directory.
///
/// Order: user path → storage rel → explicit `./`/`../` workspace rel → `{app_data}/…`.
/// Does **not** fall back to `cwd` for storage rel paths.
pub fn resolve_local_media_path(raw: &str) -> Result<PathBuf> {
    // 会话环境在**这个入口**取一次，显式传给下面的判定 helper；helper 不再回读
    // 线程绑定（与改动前同源同点，行为不变）。
    let session = crate::env::current_session();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("empty media path");
    }
    if path_has_traversal(trimmed) {
        anyhow::bail!("media path traversal not allowed: {trimmed}");
    }

    if is_user_filesystem_path(trimmed) {
        let path = normalize_user_path(trimmed)?;
        if path_visible_to_session(session.as_ref(), &path)? {
            return accept_host_media_path(session.as_ref(), path);
        }
        if let Some(nested) = recover_nested_absolute_path(&path) {
            log::warn!(
                "resolve_local_media_path: recovered nested absolute path {} from {}",
                nested.display(),
                path.display()
            );
            return accept_host_media_path(session.as_ref(), nested);
        }
        anyhow::bail!("media file not found: {trimmed}");
    }

    if is_app_data_subtree_rel(trimmed) {
        let rel = trimmed.trim_start_matches('/');
        let path = app_data_dir()?.join(rel);
        if host_entry_exists(&path) {
            return accept_stored_media_path(session.as_ref(), path);
        }
        anyhow::bail!("media file not found under app data: {}", path.display());
    }

    // 用户卷编码键（`home:` / `data:`）是存储相对路径，但顶层文件（如 `home:report.txt`）
    // 没有 `/`——不能只靠 `is_storage_rel_path` 的斜杠形状判断。
    let is_user_rel_key = crate::user_data_paths::UserRelPath::decode(trimmed).is_ok();
    if is_user_rel_key || is_storage_rel_path(trimmed) {
        let rel = trimmed.trim_start_matches('/');
        // 用户卷编码（`home:` / `data:`）里没有会话段时（`workspaces/…`、`memories/…`），
        // 宿主侧推不出归属；只有当前会话的卷根能给出它。落在自己的卷里就认。
        if let Some(path) = resolve_user_rel_under_session(session.as_ref(), rel) {
            return accept_stored_media_path(session.as_ref(), path);
        }
        // 本入口没有 actor：先按「无身份」解析（用户作用域 rel 会被拒绝），
        // 再走 unscoped 兜底——同一 rel 的结果不再取决于线程有没有绑定身份。
        let path = match media_abs_path(None, rel) {
            Ok(p) if session_entry_exists(session.as_ref(), &p) => p,
            Ok(p) => match media_abs_path_unscoped(rel) {
                Ok(p2) if session_entry_exists(session.as_ref(), &p2) => p2,
                _ => p,
            },
            Err(e) if e.to_string().contains("media access denied") => {
                media_abs_path_unscoped(rel).with_context(|| {
                    format!("resolve storage rel path {trimmed} (session access denied, unscoped fallback)")
                })?
            }
            Err(e) => {
                log::warn!(
                    "resolve_local_media_path media_abs_path FAILED: trimmed={trimmed} error: {e:#}"
                );
                return Err(e).with_context(|| format!("resolve storage rel path {trimmed}"));
            }
        };
        if session_entry_exists(session.as_ref(), &path) {
            return accept_stored_media_path(session.as_ref(), path);
        }
        log::warn!(
            "resolve_local_media_path file NOT FOUND: trimmed={trimmed} resolved={}",
            path.display()
        );
        anyhow::bail!("media file not found under app data: {}", path.display());
    }

    if trimmed.starts_with("./") || trimmed.starts_with("../") {
        let path = normalize_user_path(trimmed)?;
        if session_entry_exists(session.as_ref(), &path) {
            return accept_host_media_path(session.as_ref(), path);
        }
        anyhow::bail!("media file not found: {trimmed}");
    }

    if let Ok(data_dir) = app_data_dir() {
        let under_data = data_dir.join(trimmed.trim_start_matches('/'));
        if host_entry_exists(&under_data) {
            return accept_stored_media_path(session.as_ref(), under_data);
        }
        let under_media = data_dir
            .join(CONVERSATION_MEDIA_DIR)
            .join(trimmed.trim_start_matches('/'));
        if host_entry_exists(&under_media) {
            return accept_stored_media_path(session.as_ref(), under_media);
        }
    }

    anyhow::bail!("media file not found: {trimmed}")
}

/// 宿主上看得到，或者给定会话环境能 stat 到。容器里的 `~/.pointer` 在宿主上不是目录。
///
/// 绑定会话后**只问会话环境**（入参可能是宿主路径，先翻成环境坐标再问）：宿主上的
/// 同名文件不是会话产物，拿它顶上会把「容器里没有」伪装成「文件存在」。
pub(super) fn path_visible_to_session(
    session: Option<&crate::env::SessionEnv>,
    path: &std::path::Path,
) -> Result<bool> {
    let visible = session_entry_exists(session, path);
    if !visible && session.is_some() {
        log::info!(
            "media path is not in the session: {}",
            path.display()
        );
    }
    Ok(visible)
}

/// 会话环境里存在、宿主路径读不到时，翻成宿主路径（容器 `~/.pointer` 挂在宿主卷上）。
///
/// 返回 `None` = 会话环境里也没有这个文件。翻不出宿主映射时退回环境内路径，
/// 由调用方决定能不能用——至少不再把它判成「不存在」。
pub(super) fn resolve_through_session(
    session: Option<&crate::env::SessionEnv>,
    path: &std::path::Path,
) -> Option<PathBuf> {
    let session = session?;
    let env = session.environment();
    if !env.metadata(path).map(|m| m.is_file).unwrap_or(false) {
        return None;
    }
    match env.path_map().to_host(path) {
        Ok(host) if host_is_file(&host) => Some(host),
        _ => Some(path.to_path_buf()),
    }
}

/// 「这个路径是文件吗」的会话口径，返回宿主可读路径。
///
/// 顺序：会话环境 → 调用方显式给的环境。`env = None` 表示调用方拿不到任何环境：
/// 这时只认会话映射，**不问宿主**——宿主上的同名文件不是会话产物，拿它顶上会把
/// 「没有会话环境」伪装成「文件存在」。
pub(super) fn resolve_session_file(
    env: Option<&dyn crate::env::Environment>,
    path: &std::path::Path,
) -> Option<PathBuf> {
    let session = crate::env::current_session();
    if let Some(host) = resolve_through_session(session.as_ref(), path) {
        return Some(host);
    }
    let env = env?;
    if env.metadata(path).map(|m| m.is_file).unwrap_or(false) {
        return Some(path.to_path_buf());
    }
    None
}

/// 已经按库存相对路径解析过的文件。有会话时翻成环境内路径（guest / 用户树）。
fn accept_stored_media_path(
    session: Option<&crate::env::SessionEnv>,
    path: PathBuf,
) -> Result<PathBuf> {
    if let Some(session) = session {
        return crate::media::media_ref::session_env_path_from_host(
            session.environment().as_ref(),
            &path,
        );
    }
    Ok(path)
}

/// `home:` / `data:` 相对键在**当前会话卷内**解析。
///
/// 带会话段的旧附件键（`attachments/{conv}/…`）由 [`super::store::media_abs_path`] 自己
/// 推用户；新分桶附件（`attachments/{id[..4]}/{id}_{name}`）的第二段是 id 前缀而不是会话 id，
/// 归属由 `attachments` 表给出，同样由 `media_abs_path` 解析；`workspaces/…`、`memories/…`
/// 这类没有会话段的键推不出来，只能靠当前会话的两棵卷根。
/// canonicalize 后必须仍在卷根内，`..` / 符号链接逃逸一律拒绝。
fn resolve_user_rel_under_session(
    session: Option<&crate::env::SessionEnv>,
    raw: &str,
) -> Option<PathBuf> {
    use crate::user_data_paths::{UserRelPath, UserRootKind};

    let session = session?;
    let stored = UserRelPath::decode(raw).ok()?;
    let scope = session.scope();
    let root = match stored.root {
        UserRootKind::Home => &scope.home_host,
        UserRootKind::Data => &scope.data_host,
    };
    if root.as_os_str().is_empty() {
        return None;
    }
    // 宿主口径的 realpath：`..` / 符号链接解开后必须仍在卷根内。
    let host = crate::env::process_io();
    let canonical = host.canonicalize(&root.join(&stored.rel)).ok()?;
    let root_canonical = host.canonicalize(root).unwrap_or_else(|_| root.clone());
    if !canonical.starts_with(&root_canonical) {
        log::warn!(
            "resolve_local_media_path: user rel escaped session root {} -> {}",
            root.display(),
            canonical.display()
        );
        return None;
    }
    match host.metadata(&canonical) {
        Ok(meta) if meta.is_file || meta.is_dir => Some(canonical),
        _ => None,
    }
}

/// 调用方直接给出的宿主路径。翻成会话环境路径；没有会话或未映射则拒绝。
fn accept_host_media_path(
    session: Option<&crate::env::SessionEnv>,
    path: PathBuf,
) -> Result<PathBuf> {
    let session = match session {
        Some(session) => session,
        None => {
            // 没有显式会话：用 env 层统一的「未绑定」错误文案（此时必然 Err）。
            crate::env::require_session()?;
            anyhow::bail!("媒体路径缺少当前用户的执行环境");
        }
    };
    let env = session.environment();
    // 入参可能是宿主路径（含 Linux `/tmp/...`，与 guest `/tmp` 前缀撞车），也可能是
    // 已经按 guest 坐标给出的绝对路径（如 `/home/pointer/...`）。先按宿主挂载点翻，
    // 翻不到再按 guest 路径认。
    crate::media::media_ref::session_env_path_from_host(env.as_ref(), &path)
        .or_else(|_| crate::media::media_ref::session_env_path(env.as_ref(), &path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn storage_rel_is_not_user_path() {
        assert!(is_storage_rel_path(
            "weixin_default_weixin_dm_o9cq80w5c6zrEn3gvKlFfwKNhdco_im_wechat_s1/abc_video.mp4"
        ));
        assert!(!is_user_filesystem_path(
            "weixin_default_weixin_dm_o9cq80w5c6zrEn3gvKlFfwKNhdco_im_wechat_s1/abc_video.mp4"
        ));
    }

    #[test]
    fn normalize_user_path_does_not_join_cwd_for_storage_rel() {
        let raw = "conv_folder/attachment_id_file.mp4";
        let path = normalize_user_path(raw).expect("normalize");
        assert_eq!(path, Path::new(raw));
        assert!(!path.is_absolute());
    }

    #[test]
    fn resolve_generated_media_rel_under_app_data() {
        use super::super::store::GENERATED_MEDIA_PREFIX;
        use crate::storage::app_data_dir;
        use std::fs;

        // Resolution reads the process-global app data dir, so take the same lock
        // every other test that replaces it uses, and pin a directory of our own.
        let _lock = crate::storage::test_app_data_dir_lock();
        let dir = tempfile::tempdir().expect("temp data dir");
        crate::storage::set_test_app_data_dir(dir.path().to_path_buf());

        let root = app_data_dir().expect("app data");
        let rel = format!("{GENERATED_MEDIA_PREFIX}_resolve_test/conv/a.png");
        let file = root.join(&rel);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&file, b"img").unwrap();

        let path = resolve_local_media_path(&rel).expect("resolve generated media");
        assert_eq!(path, file);

        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir_all(root.join("generated-media/_resolve_test"));
    }

    #[test]
    fn generated_media_prefix_is_app_data_subtree_not_storage_rel() {
        use super::super::store::is_app_data_subtree_rel;
        let raw = "generated-media/user/conv/abc.png";
        assert!(is_app_data_subtree_rel(raw));
        assert!(!is_storage_rel_path(raw));
    }

    #[test]
    fn session_sandbox_prefix_is_app_data_subtree_not_storage_rel() {
        use super::super::store::is_app_data_subtree_rel;
        let raw = "session-sandboxes/user/conv/out.png";
        assert!(is_app_data_subtree_rel(raw));
        assert!(!is_storage_rel_path(raw));
    }

    #[test]
    fn resolve_recovers_absolute_path_joined_under_sandbox() {
        use std::fs;
        let real = std::env::temp_dir().join(format!(
            "pointer-media-nested-{}.json",
            uuid::Uuid::new_v4()
        ));
        fs::write(&real, b"{\"ok\":true}").unwrap();
        let real_unix = real.to_string_lossy().replace('\\', "/");
        let suffix = real_unix.trim_start_matches('/');
        let doubled = format!(
            "/Users/alice/Library/Application Support/PointerApp/session-sandboxes/00000000-0000-0000-0000-000000000000/{suffix}"
        );
        let err = resolve_local_media_path(&doubled)
            .expect_err("nested host path must not open without a session");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("缺少当前用户的执行环境") || msg.contains("PATH_NOT_MAPPED"),
            "{msg}"
        );
        let _ = fs::remove_file(&real);
    }

    /// 用户卷编码里没有会话段（`workspaces/…`）时，宿主侧推不出用户；
    /// 当前会话的卷根能给出归属，同一个键必须能读回同一份字节。
    #[test]
    fn user_volume_rel_without_conversation_segment_resolves_in_session() {
        use std::fs;
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let workspace = data.join("workspaces");
        for dir in [&home, &data, &workspace] {
            fs::create_dir_all(dir).expect("dir");
        }
        let file = workspace.join("x").join("a.txt");
        fs::create_dir_all(file.parent().expect("parent")).expect("dir");
        fs::write(&file, b"container-bytes").expect("write");

        let session =
            crate::env::SessionEnv::open_roots("u:volume-resolve", &home, &data, &workspace)
                .expect("session");
        let _guard = crate::env::EnvironmentGuard::enter(session);

        let resolved = resolve_local_media_path("data:workspaces/x/a.txt").expect("resolve");
        assert_eq!(fs::read(&resolved).expect("read"), b"container-bytes");

        assert!(resolve_local_media_path("data:workspaces/x/missing.txt").is_err());
        // `..` 由 UserRelPath 拒绝，绝不落地到卷根之外。
        assert!(resolve_local_media_path("data:../outside.txt").is_err());
    }

    /// 没有会话时同一个键解析不出来——不静默退化成宿主路径。
    #[test]
    fn user_volume_rel_needs_a_session() {
        assert!(resolve_local_media_path("data:workspaces/x/a.txt").is_err());
    }

    /// 候选路径逐个在**会话环境**里 `metadata`：宿主上有同名诱饵文件、会话卷里没有时
    /// 必须判「不存在」，不拿宿主那份顶替。
    #[test]
    fn session_entry_exists_ignores_host_files_outside_the_session_volume() {
        use std::fs;

        let host = tempfile::tempdir().expect("host");
        let host_file = host
            .path()
            .join("users/uabc/data/attachments/conv-x/leak.txt");
        fs::create_dir_all(host_file.parent().expect("parent")).expect("dir");
        fs::write(&host_file, b"host-decoy").expect("write decoy");

        // 会话卷是另一处（容器 `~/.pointer`），里面没有这个文件。
        let vol = tempfile::tempdir().expect("volume");
        let home = vol.path().join("home");
        let data = vol.path().join("data");
        let workspace = data.join("workspaces");
        let session = crate::env::SessionEnv::open_roots("u:entry-exists", &home, &data, &workspace)
            .expect("session");

        // 未绑定：问宿主，诱饵可达。
        assert!(session_entry_exists(None, &host_file));
        // 绑定会话：只问会话环境，宿主上的同名文件不算数。
        assert!(!session_entry_exists(Some(&session), &host_file));

        // 同一个相对路径落进会话卷才算存在。
        let inside = data.join("attachments/conv-x/leak.txt");
        fs::create_dir_all(inside.parent().expect("parent")).expect("dir");
        fs::write(&inside, b"container-bytes").expect("write inside");
        assert!(session_entry_exists(Some(&session), &inside));
    }

    /// 解析入口的多候选同样走会话口径：绑定会话后宿主上的同名文件不再让候选「命中」。
    #[test]
    fn storage_rel_candidates_do_not_hit_host_files_under_a_session() {
        use crate::storage::app_data_dir;
        use std::fs;

        let _lock = crate::storage::test_app_data_dir_lock();
        let app = tempfile::tempdir().expect("app data");
        crate::storage::set_test_app_data_dir(app.path().to_path_buf());

        let rel = "attachments/conv-decoy/leak.txt";
        let decoy = app_data_dir()
            .expect("app data")
            .join("users/uabc/data")
            .join(rel);
        fs::create_dir_all(decoy.parent().expect("parent")).expect("dir");
        fs::write(&decoy, b"host-decoy").expect("write decoy");

        // 会话卷在另一处，里面没有这个 rel。
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        let workspace = data.join("workspaces");
        let session =
            crate::env::SessionEnv::open_roots("u:resolve-decoy", &home, &data, &workspace)
                .expect("session");
        let _guard = crate::env::EnvironmentGuard::enter(session);

        assert!(
            resolve_local_media_path(rel).is_err(),
            "宿主上的同名文件不能顶替会话卷里不存在的候选"
        );
    }
}
