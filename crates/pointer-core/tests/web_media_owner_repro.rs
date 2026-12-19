use std::sync::Arc;

use pointer_core::env::{Environment, LocalEnv};
use pointer_core::media::read_chat_media_preview_in_env;

const PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
    0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
    0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
    0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[test]
fn web_workspace_image_resolves_under_conversation_owner() {
    let root = std::env::temp_dir().join(format!(
        "pointer-web-media-repro-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // 容器档位：用户目录在 users/<user_key>/home 下（数据根是 home/.pointer），而不是宿主真实 home。
    std::env::set_var("POINTER_APP_DATA_DIR", &root);
    std::env::set_var("POINTER_SERVER_ENVIRONMENT_PROVIDER", "desktop");
    pointer_core::deployment_mode::init_from_env();

    let owner = "owner-uid";
    let conversation_id = "conv-web-owner";
    let store = pointer_core::conversation_store::global_store().unwrap();
    store.set_session_user_id(conversation_id, owner).unwrap();

    // 容器产物落在会话 owner 的 workspace 卷里。
    let target = root
        .join("users")
        .join(owner)
        .join("home")
        .join(".pointer")
        .join("workspaces")
        .join("default")
        .join("pic.png");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, PNG_BYTES).unwrap();

    // Web 登录身份 local-admin 与会话 owner 不同；媒体解析应取会话 owner。
    let actor =
        pointer_core::user_storage::media_actor_for_conversation("local-admin", Some(conversation_id));
    assert_eq!(actor, owner);
    let env: Arc<dyn Environment> = Arc::new(LocalEnv::new(&root));
    let result = read_chat_media_preview_in_env(
        Some(actor.as_str()),
        "data:workspaces/default/pic.png",
        &env,
    );
    let preview = result.expect("web 登录身份应能读到会话 owner 的 workspace 图片");
    assert_eq!(preview.file_name, "pic.png");
    assert!(!preview.data_base64.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}
