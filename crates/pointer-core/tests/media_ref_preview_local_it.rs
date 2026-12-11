//! 绝对路径媒体引用预览：**命令线程默认没有会话绑定**。
//!
//! ```bash
//! cargo test -p pointer-core --test media_ref_preview_local_it
//! ```
//!
//! 回归：`preview_media_ref` 命令没绑会话时，`resolve_local_media_path` 的
//! `accept_host_media_path(None, …)` 直接 `require_session()` 报错，于是
//! **home / data 树里的**绝对路径引用一律预览失败（聊天里的图片退回成文件胶囊）。
//! 命令层现在按会话 id 重放缓存环境（`bind_cached`），这里锁住这个前提。
//!
//! 注：会话环境只认用户 home / data 两棵树，所以测试文件放在 `$HOME` 下——
//! `/var/folders/...` 这类临时目录在会话口径里本来就不存在。

use std::path::PathBuf;

use pointer_core::env::session_env;
use pointer_core::media::read_media_ref_preview;

/// 1×1 PNG，够 `assert_app_media_preview_allowed` 通过存在性与规范化检查。
const PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
    0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
    0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
    0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn init_local_session(conversation: &str) {
    pointer_core::deployment_mode::init_from_env();

    // desktop + docker 后端：admin 走 local 档位，不会真起容器。
    std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "desktop");
    std::env::set_var("POINTER_SERVER_ENVIRONMENT_BACKEND", "docker");
    std::env::set_var("POINTER_SERVER_ADMIN_ACCOUNTS", "admin");
    std::env::remove_var("POINTER_SERVER_ENVIRONMENT_ACCOUNTS");

    let app = tempfile::tempdir().expect("app data");
    std::env::set_var("POINTER_APP_DATA_DIR", app.path());
    // tempdir 要活到测试结束，泄漏比 drop 更简单（只占一个临时目录）。
    std::mem::forget(app);

    let workspace = tempfile::tempdir().expect("workspace");
    session_env::bind_and_resolve_workspace(conversation, "admin", workspace.path().to_path_buf())
        .expect("bind local session");
    std::mem::forget(workspace);
}

/// A throwaway image under `$HOME` (the only tree a session env can see).
fn home_image(tag: &str) -> PathBuf {
    let home = std::env::var("HOME").expect("HOME");
    let dir = PathBuf::from(home)
        .join(".pointer")
        .join(format!("it-media-ref-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let image = dir.join("image.png");
    std::fs::write(&image, PNG_BYTES).expect("write png");
    image
}

#[test]
fn absolute_media_ref_previews_once_the_session_is_bound() {
    let conversation = "conv-media-ref-preview-local-it";
    init_local_session(conversation);

    let image = home_image("bound");
    let host_path = image.to_string_lossy().to_string();
    let conv = conversation.to_string();
    let preview = std::thread::spawn(move || {
        // 命令线程就是这种形态：没有 thread-local 绑定，只有会话 id。
        let _guard = session_env::bind_cached(&conv).expect("replay cached local env");
        read_media_ref_preview(&host_path)
    })
    .join()
    .expect("join")
    .expect("bound session must preview a host absolute path");

    assert_eq!(preview.mime_type, "image/png");
    assert!(!preview.data_base64.is_empty());
}

#[test]
fn unbound_thread_explains_why_it_cannot_resolve_a_host_path() {
    // 没有会话绑定时的真实报错——命令层必须绑会话，否则用户只会看到
    // 「图片不预览」，看不出原因。
    let image = home_image("unbound");

    let err = std::thread::spawn(move || read_media_ref_preview(&image.to_string_lossy()))
        .join()
        .expect("join")
        .expect_err("unbound thread cannot accept a host path");

    let message = format!("{err:#}");
    assert!(message.contains("执行环境"), "unexpected error: {message}");
}
