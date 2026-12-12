//! 「显示文件位置」在 local 档位下的前提：命令线程按会话重放环境后能解析宿主路径。
//!
//! ```bash
//! cargo test -p pointer-core --test reveal_local_binding_it
//! ```
//!
//! 现场：右侧工作区面板右键「显示文件位置」，`reveal_in_finder` 在 Tauri 命令线程里
//! 跑——那里没有会话绑定（绑定只发生在分发点），`resolve_local_media_path` 于是报
//! 「执行环境未绑定」。命令现在接收会话 id / 工作区根，按面板同一口径
//! （`bind_workspace_request`）重放环境；这里锁住这个前提。

use std::path::PathBuf;

fn init_local_tier() {
    // 桌面壳：档位固定 local（`env/provider.rs:196`）。
    pointer_core::process_entry::set(pointer_core::process_entry::ProcessEntry::Desktop);
    pointer_core::deployment_mode::init_from_env();

    let app = tempfile::tempdir().expect("app data");
    std::env::set_var("POINTER_APP_DATA_DIR", app.path());
    // tempdir 要活到测试结束，泄漏比 drop 更简单。
    std::mem::forget(app);
}

/// 会话环境只认用户 home / data 两棵树，所以文件放在 `$HOME` 下。
fn home_file(tag: &str) -> PathBuf {
    let home = std::env::var("HOME").expect("HOME");
    let dir = PathBuf::from(home)
        .join(".pointer")
        .join(format!("it-reveal-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let file = dir.join("note.txt");
    std::fs::write(&file, b"hi\n").expect("write file");
    file
}

#[test]
fn unbound_command_thread_cannot_resolve_a_host_path() {
    init_local_tier();
    let file = home_file("unbound");

    let err = pointer_core::media::resolve_local_media_path(&file.to_string_lossy())
        .expect_err("没有会话绑定时必须拒绝");
    assert!(
        err.to_string().contains("执行环境未绑定"),
        "现场报错文案变了: {err}"
    );

    let _ = std::fs::remove_dir_all(file.parent().expect("parent"));
}

#[test]
fn panel_binding_lets_the_command_resolve_a_host_path() {
    init_local_tier();
    let workspace = tempfile::tempdir().expect("workspace");
    // 面板口径：会话 id + 工作区根。这里故意不先跑一轮对话——local 档位要能现建。
    let _bound = pointer_core::env::session_env::bind_workspace_request(
        Some("conv-reveal-it"),
        Some("admin"),
        workspace.path(),
    )
    .expect("bind workspace request");

    let file = home_file("bound");
    let resolved = pointer_core::media::resolve_local_media_path(&file.to_string_lossy())
        .expect("绑定会话后应能解析宿主路径");
    assert_eq!(resolved, file);

    let _ = std::fs::remove_dir_all(file.parent().expect("parent"));
}
