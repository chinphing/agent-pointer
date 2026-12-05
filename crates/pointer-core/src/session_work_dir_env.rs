//! `WORKING_DIR`：同步紧作用域的线程槽 + 回合快照回落。
//!
//! 线程槽只由工具分发点 / `spawn_blocking` 闭包在**同步**作用域里重放；
//! 回合级工作区由 `env::session_snapshot`（task-local）承载，跨 `await` 也成立。

use crate::scoped_env_slot::scoped_env_slot;

scoped_env_slot! {
    slot: WORKING_DIR,
    guard: SessionWorkDirGuard,
    current: current_session_work_dir,
    apply: apply_session_work_dir,
    apply_to_command: apply_session_work_dir_to_command,
    env_key: "WORKING_DIR",
    fallback: || {
        crate::env::session_snapshot::current_workspace_root()
            .map(|root| root.display().to_string())
    },
}
