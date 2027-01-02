// 宿主访问门禁（docs/zh-CN/design/session-environment-context.md 阶段 1）：
// `crates/pointer-core/clippy.toml` 的 `disallowed-methods` / `disallowed-types`
// 全 crate 生效，但阶段 1 只强制 `tools/` `skills/` `plugins/` 三个模块——它们各自的
// `mod.rs` 用 `#![deny(...)]` 覆盖这里的 allow。其余模块保持现状，阶段 3 逐个打开。
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]
// future 嵌套深度（dispatcher 的 `tokio::spawn` → sub-agent 循环 → tool pass）已贴近默认
// 上限 128，Windows 目标多出几条 cfg 分支后就会在 `Send` 检查上 overflow（nightly 视为
// 未来的硬错误）。这里抬高上限修根因，不用 `#[allow]` 掩盖。
#![recursion_limit = "512"]

pub mod agent_events;
pub mod agent_instance_scope;
pub mod agents;
pub mod auth_provider;
pub mod auth_rate_limit;
pub mod access_host_env;
pub mod access_host_scope;
pub mod channel_outbound;
pub mod chat_service;
pub mod client_env;
pub mod console_session;
pub mod console_term_query;
pub mod context_compression;
pub mod conversation_execution;
pub mod conversation_session;
pub mod conversation_snapshot;
pub mod conversation_store;
pub mod conversation_transcript;
pub mod connectors;
pub mod deployment_mode;
pub mod dispatcher;
pub mod dotenv;
pub mod edition;
pub mod env;
pub mod env_prompt;
pub mod host;
pub mod i18n;
pub mod extensions;
pub mod im_ask_user;
pub mod license;
pub mod local_auth;
pub mod login_hooks;
pub mod marketplace_avatar;
pub mod memory;
pub mod message_context;
pub mod platform;
pub mod platform_agents;
pub mod platform_auth;
pub mod platform_endpoints;
pub mod process_entry;
pub mod run_activity;
pub mod scheduler;
pub mod server_access;
pub mod server_admin_settings;
pub mod server_config;
pub mod server_workspace;
pub(crate) mod scoped_env_slot;
pub mod secret_store;
pub mod session_ctx;
pub mod session_sandbox;
pub mod session_search;
pub mod session_user_env;
pub mod session_work_dir_env;
pub(crate) mod single_flight;
pub mod task_board;
pub mod text_diff;
pub mod text_util;
pub mod thinking_strategy;
pub mod token_usage_store;
pub mod turn_file_baseline;
pub mod user_ctx;
pub mod user_data_paths;
pub mod user_tree;
pub mod user_key;
pub mod user_rules;
pub mod user_storage;
pub mod webhook_attachment;
pub mod webhook_config;
pub mod webhook_ingress;
pub mod webhook_result;
pub mod workspace_delegation;
pub mod workspace_read;
pub mod workspace_resolve;
pub mod workspace_service;
pub mod worktree;

/// Deprecated re-export — use [`task_board::history_trim`] instead.
pub mod task_board_history_trim {
    pub use crate::task_board::history_trim::*;
}
pub(crate) mod json_interior_quote_escape;
pub mod json_tool_caller;
pub mod llm_prompt_dump;
pub mod llm_token_stats;
pub mod local_secret;
pub(crate) mod log_once;
pub mod logging;
pub mod media;
pub mod media_generation;
pub mod mode_llm;
pub mod models;
pub mod observability;
pub mod platform_config;
pub mod plugins;
pub mod provider;
pub mod shell_env;
pub mod skills;
pub mod share_settings;
pub mod storage;
pub mod storage_migration;
pub mod stream_broadcast;
pub mod tls;
pub mod tool_envelope;
pub mod tools;
pub mod tools_system_appendix;
mod unix_locale;
pub mod web_request_auth;
mod windows_shell_encoding;

/// Shared process-global isolation guards for unit tests (env vars, etc.).
#[cfg(test)]
mod test_support;
