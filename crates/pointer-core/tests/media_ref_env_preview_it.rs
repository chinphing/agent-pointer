//! 媒体引用（`MEDIA:` / 附件 ref）在**会话环境**里的预览 / 下载解析。
//!
//! 沙箱档位下引用是环境内路径（`~/.pointer/workspaces/x.png`），宿主上没有这个文件：
//! 不带会话环境时必须维持原来的宿主错误（不 fail-closed、不静默回落），
//! 带环境时按环境读——字节来源仍由 `workspace_read::media_body_for_streaming`
//! 决定（local 恒等 → 宿主流式；沙箱档位一律经环境读）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use base64::Engine;

use pointer_core::env::{
    Capabilities, ChildHandle, DirEntry, EnvKind, Environment, ExecOptions, ExecOutput,
    FileMetadata, Mount, PathMap, SpawnOptions, WalkEntry, WalkOptions,
};
use pointer_core::media::{
    chat_media_body_in_env, media_ref_body_in_env, read_chat_media_preview_in_env,
    read_media_ref_preview_in_env, MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
};
use pointer_core::workspace_read::WorkspaceMediaBody;

/// 沙箱风格环境：路径是环境内路径（`~/.pointer/workspaces/...`），IO 走内存假文件系统。
///
/// `mounts` 由用例决定：挂载表仅用于路径翻译；媒体字节一律经 Environment（Docker 走 envd）。
struct SandboxEnv {
    workspace: PathBuf,
    map: PathMap,
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    dirs: Mutex<std::collections::BTreeSet<String>>,
}

impl SandboxEnv {
    fn new(mounts: Vec<Mount>) -> Self {
        Self {
            workspace: PathBuf::from("/home/pointer/.pointer/workspaces"),
            map: PathMap::new(mounts),
            files: Mutex::new(BTreeMap::new()),
            dirs: Mutex::new(std::collections::BTreeSet::new()),
        }
    }

    fn put(&self, guest: &str, bytes: &[u8]) {
        self.files
            .lock()
            .expect("files")
            .insert(guest.to_string(), bytes.to_vec());
    }

    fn put_dir(&self, guest: &str) {
        self.dirs.lock().expect("dirs").insert(guest.to_string());
    }

    fn lookup(&self, path: &Path) -> Option<Vec<u8>> {
        self.files
            .lock()
            .expect("files")
            .get(&path.to_string_lossy().into_owned())
            .cloned()
    }
}

impl Environment for SandboxEnv {
    fn kind(&self) -> EnvKind {
        EnvKind::Headless
    }
    fn workspace_root(&self) -> &Path {
        &self.workspace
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
    fn exec(&self, _argv: &[String], _opts: ExecOptions) -> Result<ExecOutput> {
        Err(anyhow!("sandbox env: exec not supported"))
    }
    fn spawn(&self, _argv: &[String], _opts: SpawnOptions) -> Result<Box<dyn ChildHandle>> {
        Err(anyhow!("sandbox env: spawn not supported"))
    }
    fn read_file(&self, path: &Path) -> Result<Vec<u8>> {
        self.lookup(path)
            .ok_or_else(|| anyhow!("sandbox env: not found: {}", path.display()))
    }
    fn write_file(&self, path: &Path, data: &[u8]) -> Result<()> {
        self.put(&path.to_string_lossy(), data);
        Ok(())
    }
    /// 夹具不承载「只允许一个写者」的落位：`create_new` 不该被调用。
    fn create_new(&self, path: &Path, _data: &[u8]) -> Result<()> {
        Err(anyhow!("sandbox env: create_new not supported: {}", path.display()))
    }
    fn list_dir(&self, _path: &Path) -> Result<Vec<DirEntry>> {
        Ok(Vec::new())
    }
    fn metadata(&self, path: &Path) -> Result<FileMetadata> {
        let key = path.to_string_lossy().into_owned();
        if self.dirs.lock().expect("dirs").contains(&key) {
            return Ok(FileMetadata {
                is_file: false,
                is_dir: true,
                is_symlink: false,
                len: 0,
                modified: None,
            });
        }
        let bytes = self
            .lookup(path)
            .ok_or_else(|| anyhow!("sandbox env: not found: {}", path.display()))?;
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
    fn remove_file(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
    fn remove_dir_all(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
    fn set_executable(&self, _path: &Path) -> Result<()> {
        Ok(())
    }
}

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nfake-png";

fn decode(preview: &pointer_core::models::ChatMediaPreview) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(preview.data_base64.trim())
        .expect("decode preview base64")
}

#[test]
fn sandbox_media_ref_preview_reads_from_session_env() {
    pointer_core::deployment_mode::init_from_env();

    // 云端 envd：宿主上没有 `~/.pointer/workspaces/pic.png`，只有环境里有。
    let env = SandboxEnv::new(Vec::new());
    env.put("/home/pointer/.pointer/workspaces/pic.png", PNG_BYTES);

    let preview =
        read_media_ref_preview_in_env("/home/pointer/.pointer/workspaces/pic.png", Some(&env)).expect("env preview");

    assert_eq!(decode(&preview), PNG_BYTES);
    assert_eq!(preview.mime_type, "image/png");
    assert_eq!(preview.file_name, "pic.png");
}

#[test]
fn sandbox_media_ref_preview_strips_pointer_media_scheme() {
    pointer_core::deployment_mode::init_from_env();

    let env = SandboxEnv::new(Vec::new());
    env.put("/home/pointer/.pointer/workspaces/pic.png", PNG_BYTES);

    let preview = read_media_ref_preview_in_env("pointer-media:///home/pointer/.pointer/workspaces/pic.png", Some(&env))
        .expect("env preview with scheme");

    assert_eq!(decode(&preview), PNG_BYTES);
}

#[test]
fn sandbox_media_ref_body_uses_env_even_when_host_mount_present() {
    pointer_core::deployment_mode::init_from_env();

    // Docker 也经 Environment（envd `/files`），有 bind mount 也不走宿主 fs。
    let host_ws = tempfile::tempdir().expect("temp workspace");
    let host_file = host_ws.path().join("workspaces").join("pic.png");
    std::fs::create_dir_all(host_file.parent().expect("parent")).expect("mkdir workspaces");
    std::fs::write(&host_file, PNG_BYTES).expect("write host file");
    let env = SandboxEnv::new(vec![Mount::new(host_ws.path(), "/home/pointer/.pointer", false)]);
    env.put("/home/pointer/.pointer/workspaces/pic.png", PNG_BYTES);

    let (body, mime, name) = media_ref_body_in_env(
        "/home/pointer/.pointer/workspaces/pic.png",
        Some(&env),
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect("env body");

    assert_eq!(body, WorkspaceMediaBody::Inline(PNG_BYTES.to_vec()));
    assert_eq!(mime, "image/png");
    assert_eq!(name, "pic.png");
}

#[test]
fn sandbox_media_ref_body_reads_env_bytes_when_host_has_no_file() {
    pointer_core::deployment_mode::init_from_env();

    let host_ws = tempfile::tempdir().expect("temp workspace");
    let env = SandboxEnv::new(vec![Mount::new(host_ws.path(), "/home/pointer/.pointer", false)]);
    env.put("/home/pointer/.pointer/workspaces/pic.png", PNG_BYTES);

    let (body, _, _) = media_ref_body_in_env(
        "/home/pointer/.pointer/workspaces/pic.png",
        Some(&env),
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect("env body");

    assert_eq!(body, WorkspaceMediaBody::Inline(PNG_BYTES.to_vec()));
}

#[test]
fn media_ref_without_env_keeps_host_error() {
    pointer_core::deployment_mode::init_from_env();

    // 没有会话环境（缺 conversationId / 环境没建）：维持宿主读取，报宿主错误。
    let err = read_media_ref_preview_in_env("/home/pointer/.pointer/workspaces/pic.png", None)
        .expect_err("host has no such file");
    assert!(
        err.to_string().contains("media file not found"),
        "unexpected error: {err:#}"
    );

    let err = media_ref_body_in_env("/home/pointer/.pointer/workspaces/pic.png", None, MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES)
        .expect_err("host has no such file");
    assert!(
        err.to_string().contains("media file not found"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn relative_media_ref_is_not_resolved_inside_env() {
    pointer_core::deployment_mode::init_from_env();

    // 存储 rel 路径是宿主应用数据里的附件：环境里没有对应的绝对路径，直接报错。
    let env = SandboxEnv::new(Vec::new());
    env.put("conv/pic.png", PNG_BYTES);

    let err = read_media_ref_preview_in_env("conv/pic.png", Some(&env))
        .expect_err("storage rel must not be env-resolved");
    assert!(
        err.to_string().contains("is not an absolute path"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn sandbox_download_refuses_host_file_instead_of_falling_back() {
    pointer_core::deployment_mode::init_from_env();

    // 宿主上**确实存在**这个文件，而且绑了宿主会话——旧的两段式会把它当命中、
    // 返回 `HostPath`。沙箱档位下绝对路径是环境内坐标：容器里没有就报错，不回落宿主。
    let host_dir = tempfile::tempdir().expect("temp host dir");
    let host_file = host_dir.path().join("pic.png");
    std::fs::write(&host_file, PNG_BYTES).expect("write host file");
    let session = pointer_core::env::SessionEnv::open_roots(
        "media-ref-download-sandbox",
        host_dir.path(),
        host_dir.path(),
        host_dir.path(),
    )
    .expect("host session");
    let _guard = pointer_core::env::EnvironmentGuard::enter(session);
    let ref_str = host_file.display().to_string();

    let env = SandboxEnv::new(Vec::new());
    let err = media_ref_body_in_env(&ref_str, Some(&env), MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES)
        .expect_err("sandbox download must not read the host file");
    assert!(
        err.to_string().contains("read media ref") || err.to_string().contains("not found"),
        "unexpected error: {err:#}"
    );

    // 同一份字节放进环境里就能读到——判定按档位，不按「哪边有」。
    env.put(&ref_str, PNG_BYTES);
    let (body, mime, name) =
        media_ref_body_in_env(&ref_str, Some(&env), MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES)
            .expect("env body");
    assert_eq!(body, WorkspaceMediaBody::Inline(PNG_BYTES.to_vec()));
    assert_eq!(mime, "image/png");
    assert_eq!(name, "pic.png");
}

#[test]
fn host_media_ref_still_previews_with_local_env() {
    pointer_core::deployment_mode::init_from_env();

    // local 档位：kind() == Local → 宿主口径，宿主文件直接读。
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("shot.png");
    std::fs::write(&file, PNG_BYTES).expect("write file");
    let session = pointer_core::env::SessionEnv::open_roots(
        "test",
        dir.path(),
        dir.path(),
        dir.path(),
    )
    .expect("local session");
    let env = session.environment();
    let _guard = pointer_core::env::EnvironmentGuard::enter(session);

    let preview = read_media_ref_preview_in_env(&file.to_string_lossy(), Some(env.as_ref()))
        .expect("host preview");
    assert_eq!(decode(&preview), PNG_BYTES);
    assert_eq!(preview.file_name, "shot.png");
}

#[test]
fn reference_image_resolves_sandbox_workspace_path() {
    pointer_core::deployment_mode::init_from_env();

    // `image_generate` / `video_generate` 的参考图可以是工作区路径。
    let env = SandboxEnv::new(Vec::new());
    env.put("/home/pointer/.pointer/workspaces/ref.png", PNG_BYTES);

    let out = pointer_core::media_generation::resolve_reference_image_for_api_in_env(
        "/home/pointer/.pointer/workspaces/ref.png",
        Some(&env),
    )
    .expect("env reference image");

    assert!(out.starts_with("data:image/png;base64,"), "got {out}");
    let encoded = out.trim_start_matches("data:image/png;base64,");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("decode data url"),
        PNG_BYTES
    );
}

#[test]
fn sandbox_chat_media_preview_reads_data_volume_from_env() {
    pointer_core::deployment_mode::init_from_env();

    let env = SandboxEnv::new(Vec::new());
    env.put("/home/pointer/.pointer/attachments/conv1/pic.png", PNG_BYTES);
    let arc: Arc<dyn Environment> = Arc::new(env);

    let preview = read_chat_media_preview_in_env(
        None,
        "v2/uabc/attachments/conv1/pic.png",
        &arc,
    )
    .expect("env preview");

    assert_eq!(decode(&preview), PNG_BYTES);
    assert_eq!(preview.mime_type, "image/png");
    assert_eq!(preview.file_name, "pic.png");
}

#[test]
fn sandbox_chat_media_body_reads_env_when_host_mount_has_no_file() {
    pointer_core::deployment_mode::init_from_env();

    let host = tempfile::tempdir().expect("temp data");
    let env = SandboxEnv::new(vec![Mount::new(host.path(), "/home/pointer/.pointer", false)]);
    env.put("/home/pointer/.pointer/media/chat/conv1/clip.mp4", b"fake-mp4");

    let (body, mime, name) = chat_media_body_in_env(
        None,
        "v2/uabc/media/chat/conv1/clip.mp4",
        &env,
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect("env body");

    assert_eq!(body, WorkspaceMediaBody::Inline(b"fake-mp4".to_vec()));
    assert_eq!(mime, "video/mp4");
    assert_eq!(name, "clip.mp4");
}

#[test]
fn sandbox_chat_media_body_uses_env_even_when_host_mount_present() {
    pointer_core::deployment_mode::init_from_env();

    let host = tempfile::tempdir().expect("temp data");
    let host_file = host.path().join("attachments").join("conv1").join("pic.png");
    std::fs::create_dir_all(host_file.parent().expect("parent")).expect("dirs");
    std::fs::write(&host_file, PNG_BYTES).expect("write host file");
    let env = SandboxEnv::new(vec![Mount::new(host.path(), "/home/pointer/.pointer", false)]);
    env.put("/home/pointer/.pointer/attachments/conv1/pic.png", PNG_BYTES);

    let (body, _, _) = chat_media_body_in_env(
        None,
        "v2/uabc/attachments/conv1/pic.png",
        &env,
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect("mounted body");

    assert_eq!(body, WorkspaceMediaBody::Inline(PNG_BYTES.to_vec()));
}

/// 沙箱档位读不到就是读不到：**不回落宿主**。
///
/// 宿主上放一份同名诱饵（容器数据卷的宿主侧映射），环境里没有这个文件——
/// 断言拿到的是错误，而不是诱饵字节。
#[test]
fn sandbox_chat_media_missing_file_does_not_fall_back_to_host() {
    pointer_core::deployment_mode::init_from_env();

    let host = tempfile::tempdir().expect("temp data");
    let decoy = host.path().join("attachments").join("conv1").join("pic.png");
    std::fs::create_dir_all(decoy.parent().expect("parent")).expect("dirs");
    std::fs::write(&decoy, b"host-decoy").expect("write decoy");
    let env = SandboxEnv::new(vec![Mount::new(host.path(), "/home/pointer/.pointer", false)]);
    let arc: Arc<dyn Environment> = Arc::new(env);

    let preview_err = read_chat_media_preview_in_env(None, "data:attachments/conv1/pic.png", &arc)
        .expect_err("sandbox env has no such file");
    let message = format!("{preview_err:#}");
    assert!(
        message.contains("not found") || message.contains("does not exist"),
        "unexpected error: {message}"
    );

    let body_err = chat_media_body_in_env(
        None,
        "data:attachments/conv1/pic.png",
        arc.as_ref(),
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect_err("sandbox env has no such file");
    let message = format!("{body_err:#}");
    assert!(
        message.contains("not found") || message.contains("does not exist"),
        "unexpected error: {message}"
    );
}

/// Local 档位仍然读宿主：`storage_rel_path` 解成宿主路径后用 `std::fs` 读。
#[test]
fn local_chat_media_still_reads_host_file() {
    pointer_core::deployment_mode::init_from_env();

    let uid = "chat-media-local-test";
    // local 档位的数据根就是宿主 `{app_data}`（没有 `users/<uid>` 这一层），
    // 所以测试只用自己独占的子目录，绝不删数据根的任何上级目录。
    let scratch = "local-media-it";
    let rel = "data:local-media-it/pic.png";
    let data_root = pointer_core::user_data_paths::user_data_host_root(uid, "").expect("user data");
    let scratch_dir = data_root.join(scratch);
    let target = scratch_dir.join("pic.png");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("dirs");
    std::fs::write(&target, PNG_BYTES).expect("write host file");

    let tmp = tempfile::tempdir().expect("tmp");
    let env: Arc<dyn Environment> = Arc::new(pointer_core::env::LocalEnv::new(tmp.path()));
    assert_eq!(env.kind(), EnvKind::Local);

    // rel → 宿主路径的映射就是端点用的那一个。
    assert_eq!(
        pointer_core::media::media_abs_path(Some(uid), rel).expect("host path"),
        target
    );

    let preview = read_chat_media_preview_in_env(Some(uid), rel, &env)
        .expect("local preview reads the host file");
    assert_eq!(decode(&preview), PNG_BYTES);
    assert_eq!(preview.file_name, "pic.png");

    let (body, mime, name) = chat_media_body_in_env(
        Some(uid),
        rel,
        env.as_ref(),
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect("local body");
    assert_eq!(body, WorkspaceMediaBody::HostPath(target.clone()));
    assert_eq!(mime, "image/png");
    assert_eq!(name, "pic.png");

    let _ = std::fs::remove_dir_all(&scratch_dir);
}

#[test]
fn reference_image_passes_through_http_without_env() {
    pointer_core::deployment_mode::init_from_env();

    let url = "https://example.com/a.png";
    assert_eq!(
        pointer_core::media_generation::resolve_reference_image_for_api_in_env(url, None)
            .expect("http passthrough"),
        url
    );
}

// ---- `data:` / `home:` 用户卷路径（附件写入格式）在沙箱档位下 ----

#[test]
fn media_path_in_env_decodes_user_volume_paths() {
    pointer_core::deployment_mode::init_from_env();

    let env = SandboxEnv::new(Vec::new());
    assert_eq!(
        pointer_core::media::media_path_in_env(&env, "data:attachments/conv1/pic.png")
            .expect("data path"),
        PathBuf::from("/home/pointer/.pointer/attachments/conv1/pic.png")
    );
    assert_eq!(
        pointer_core::media::media_path_in_env(&env, "home:notes/pic.png").expect("home path"),
        PathBuf::from("/home/pointer/notes/pic.png")
    );
    // 历史 v2 键仍然解到 guest `~/.pointer`。
    assert_eq!(
        pointer_core::media::media_path_in_env(&env, "v2/uabc/attachments/conv1/pic.png")
            .expect("v2 path"),
        PathBuf::from("/home/pointer/.pointer/attachments/conv1/pic.png")
    );
}

#[test]
fn media_path_in_env_rejects_traversal_and_host_absolute() {
    pointer_core::deployment_mode::init_from_env();

    let env = SandboxEnv::new(Vec::new());
    for rel in [
        "data:attachments/../../etc/passwd",
        "data:../etc/passwd",
        "home:../../etc/passwd",
    ] {
        let err = pointer_core::media::media_path_in_env(&env, rel)
            .expect_err("traversal must be rejected");
        assert!(
            format!("{err:#}").contains("escapes"),
            "unexpected error for {rel}: {err:#}"
        );
    }
    assert!(pointer_core::media::media_path_in_env(&env, "/home/pointer/.pointer/attachments/conv1/pic.png").is_err());
}

#[test]
fn media_path_in_env_local_tier_keeps_host_path() {
    pointer_core::deployment_mode::init_from_env();

    let home = tempfile::tempdir().expect("home");
    let data = tempfile::tempdir().expect("data");
    let session = pointer_core::env::SessionEnv::open_roots(
        "media-path-local",
        home.path(),
        data.path(),
        home.path(),
    )
    .expect("local session");

    let path = pointer_core::media::media_path_in_env(&*session, "data:attachments/conv1/pic.png")
        .expect("local user volume path");
    assert_eq!(path, session.data_root().join("attachments/conv1/pic.png"));
    assert!(path.starts_with(session.data_root()));
}

#[test]
fn sandbox_media_path_refuses_host_only_path() {
    pointer_core::deployment_mode::init_from_env();

    // 应用数据目录里的旧路径没有挂进容器：拒绝，不回落宿主直读。
    let env = SandboxEnv::new(Vec::new());
    let err = pointer_core::media::media_path_in_env(&env, "conversation-media/conv1/pic.png")
        .expect_err("host-only path must be refused");
    assert!(
        format!("{err:#}").contains("文件不在会话数据卷内"),
        "unexpected error: {err:#}"
    );
}

#[test]
fn sandbox_chat_media_preview_reads_user_volume_data_path() {
    pointer_core::deployment_mode::init_from_env();

    let env = SandboxEnv::new(Vec::new());
    env.put("/home/pointer/.pointer/attachments/conv1/pic.png", PNG_BYTES);
    let arc: Arc<dyn Environment> = Arc::new(env);

    let preview = read_chat_media_preview_in_env(
        None,
        "data:attachments/conv1/pic.png",
        &arc,
    )
    .expect("user-volume preview");

    assert_eq!(decode(&preview), PNG_BYTES);
    assert_eq!(preview.mime_type, "image/png");
    assert_eq!(preview.file_name, "pic.png");
}

#[test]
fn sandbox_chat_media_preview_reads_user_volume_home_path() {
    pointer_core::deployment_mode::init_from_env();

    let env = SandboxEnv::new(Vec::new());
    env.put("/home/pointer/notes/pic.png", PNG_BYTES);
    let arc: Arc<dyn Environment> = Arc::new(env);

    let preview = read_chat_media_preview_in_env(None, "home:notes/pic.png", &arc)
        .expect("home-volume preview");

    assert_eq!(decode(&preview), PNG_BYTES);
    assert_eq!(preview.file_name, "pic.png");
}

#[test]
fn sandbox_chat_media_body_reads_user_volume_data_path() {
    pointer_core::deployment_mode::init_from_env();

    let host = tempfile::tempdir().expect("temp data");
    let env = SandboxEnv::new(vec![Mount::new(host.path(), "/home/pointer/.pointer", false)]);
    env.put("/home/pointer/.pointer/media/chat/conv1/clip.mp4", b"fake-mp4");

    let (body, mime, name) = chat_media_body_in_env(
        None,
        "data:media/chat/conv1/clip.mp4",
        &env,
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect("user-volume body");

    assert_eq!(body, WorkspaceMediaBody::Inline(b"fake-mp4".to_vec()));
    assert_eq!(mime, "video/mp4");
    assert_eq!(name, "clip.mp4");
}

#[test]
fn sandbox_chat_media_body_uses_env_for_user_volume_even_when_host_mount_present() {
    pointer_core::deployment_mode::init_from_env();

    // 宿主侧那份（同路径）内容是诱饵：沙箱档位必须读容器里的字节。
    let host = tempfile::tempdir().expect("temp data");
    let host_file = host.path().join("attachments").join("conv1").join("pic.png");
    std::fs::create_dir_all(host_file.parent().expect("parent")).expect("dirs");
    std::fs::write(&host_file, b"host-decoy").expect("write host file");
    let env = SandboxEnv::new(vec![Mount::new(host.path(), "/home/pointer/.pointer", false)]);
    env.put("/home/pointer/.pointer/attachments/conv1/pic.png", PNG_BYTES);

    let (body, _, _) = chat_media_body_in_env(
        None,
        "data:attachments/conv1/pic.png",
        &env,
        MEDIA_REF_ENV_DOWNLOAD_MAX_BYTES,
    )
    .expect("env body");

    assert_eq!(body, WorkspaceMediaBody::Inline(PNG_BYTES.to_vec()));
}

/// `media_understand` 的目录判定走会话环境：容器里的目录在宿主上不存在，
/// 只有 env 能回答「这是目录」。
#[test]
fn media_understand_directory_hint_is_judged_in_the_session_env() {
    pointer_core::deployment_mode::init_from_env();

    let host = tempfile::tempdir().expect("temp data");
    let env = SandboxEnv::new(vec![Mount::new(host.path(), "/home/pointer/.pointer", false)]);
    env.put_dir("/home/pointer/.pointer/workspaces/shots");

    let session = pointer_core::env::SessionEnv::try_new(
        Arc::new(env),
        pointer_core::env::SessionScope {
            id: "u:media-understand-dir".into(),
            home_host: host.path().to_path_buf(),
            data_host: host.path().to_path_buf(),
        },
    )
    .expect("session env");
    let _guard = pointer_core::env::EnvironmentGuard::enter(session);

    let mode = pointer_core::tools::media_understand::resolve_mode(
        &serde_json::json!({}),
        &["/home/pointer/.pointer/workspaces/shots".to_string()],
    )
    .expect("directory hint resolves to image mode");

    assert_eq!(mode, "image");
}

