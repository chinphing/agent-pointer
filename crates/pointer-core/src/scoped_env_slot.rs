//! 生成"线程局部字符串槽 + RAII guard + 子进程环境变量注入"三件套的宏。
//!
//! `SESSION_USER_ID`、`WORKING_DIR`、`POINTER_ACCESS_HOST` 三者的结构完全一致，
//! 只有类型名、函数名和键名不同。第三个槽位出现时，与其再复制一份 50 行样板，
//! 不如用一个宏生成，改一处即三处同步。
//!
//! 为什么用 thread-local 而不是顺着调用链传参：工具调用发生在 `tokio::spawn`
//! 出来的任务里，线程随时可能切换，thread-local 不会自动跟随。所以每个重新
//! 进入的工具分发点都必须重放 guard —— 见 `agent_tool_pass/dispatch/registry.rs`
//! 与 `dispatch/terminal.rs` 里的注释。
//!
//! **只允许在同步紧作用域里用**：这些槽是线程级的，跨 `await` 持有必然出错
//! （future 换了线程，guard 与读取点分离）。回合级的身份 / 环境走
//! `env::session_snapshot`（task-local）；这里的槽只在工具调用与
//! `spawn_blocking` 闭包里重放，作用域是紧的。
//!
//! 生成的公开 API 与手写版本逐字一致，调用方无需改动。

macro_rules! scoped_env_slot {
    (
        $(#[$meta:meta])*
        slot: $slot:ident,
        guard: $guard:ident,
        current: $current:ident,
        apply: $apply:ident,
        apply_to_command: $apply_cmd:ident,
        env_key: $env_key:literal,
        fallback: $fallback:expr,
    ) => {
        // 槽里带上「写入时属于哪个回合」的标记：只有标记与本回合一致才算数。
        // 并发回合共用工作线程时，另一个回合留下的值会被这条判定直接忽略，
        // 而不是顶掉本回合的快照。
        thread_local! {
            static $slot: ::std::cell::RefCell<Option<(usize, String)>> =
                const { ::std::cell::RefCell::new(None) };
        }

        $(#[$meta])*
        pub struct $guard {
            previous: Option<(usize, String)>,
        }

        impl $guard {
            /// 进入作用域。空字符串视为"没有值"，避免注入空的 `env_key`。
            pub fn enter(value: String) -> Self {
                let trimmed = value.trim();
                let next = if trimmed.is_empty() {
                    None
                } else {
                    Some((crate::env::session_snapshot::token(), trimmed.to_string()))
                };
                let previous = $slot.with(|slot| {
                    let prev = slot.borrow().clone();
                    *slot.borrow_mut() = next;
                    prev
                });
                Self { previous }
            }
        }

        impl Drop for $guard {
            fn drop(&mut self) {
                $slot.with(|slot| {
                    *slot.borrow_mut() = self.previous.clone();
                });
            }
        }

        /// 本回合的线程槽优先，其次回合快照（`fallback`）。
        ///
        /// 线程槽只在**写入者与本回合相同**时才算数：槽里记着写入时的回合标记，
        /// 与本回合标记不一致就当作没有（那是别的回合留在同一线程上的残留）。
        pub fn $current() -> Option<String> {
            let token = crate::env::session_snapshot::token();
            $slot
                .with(|slot| slot.borrow().clone())
                .filter(|(owner, _)| *owner == token)
                .map(|(_, value)| value)
                .or_else($fallback)
        }

        pub fn $apply(env: &mut ::std::collections::HashMap<String, String>) {
            if let Some(value) = $current() {
                if !value.trim().is_empty() {
                    env.insert($env_key.into(), value);
                }
            }
        }

        pub fn $apply_cmd(cmd: &mut ::std::process::Command) {
            if let Some(value) = $current() {
                if !value.trim().is_empty() {
                    cmd.env($env_key, value);
                }
            }
        }
    };
}

pub(crate) use scoped_env_slot;
