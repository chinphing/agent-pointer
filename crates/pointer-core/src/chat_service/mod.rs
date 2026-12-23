//! Chat session orchestration (`run_chat`), tool loops, and sub-agents.
//!
//! Small helpers live in sibling modules; entrypoint `session::run_chat`, orchestration `session_inner`,
//! single-agent `single_agent` (+ `_prompt` / `_stream` / `_post_stream` / `_tools` thin wrappers),
//! sub-agent `sub_agent` (+ `_prompt` / `_stream`),
//! shared `agent_stream_round` / `agent_post_stream` / `agent_round_lifecycle` / `agent_tool_pass` / `run_subagent_delegation`.

mod agent_post_stream;
mod agent_round_lifecycle;
mod agent_stream_round;
mod agent_tool_allowlist;
mod agent_tool_pass;
pub(crate) mod app_state;
mod computer_monitor_follow;
mod computer_monitor_pick;
mod computer_pipeline_loop;
// 评测器（`tests/verify_action_eval.rs`）要拿生产换算函数量「该给多少 notches」。
// 重新实现一份会让评测证明不了生产行为 —— 见 `pointer-eval/README.md`。
pub use computer_pipeline_loop::{
    scroll_scale_line, SCROLL_BAND_MAX, SCROLL_BAND_MIN, SCROLL_TARGET_FRACTION,
};
mod content_extract;
mod context;
mod conversation_persist;
pub(crate) mod deferred_token_finalize;
mod emit;
pub(crate) mod idle_job_push;
pub(crate) mod job_supervisor;
mod json_tool_retries;
mod prompts;
mod provider_stream;
mod run_subagent_delegation;
mod self_fork;
mod session;
mod session_budget;
mod session_inner;
pub(crate) mod session_model;
mod single_agent;
mod single_agent_post_stream;
mod single_agent_prompt;
mod single_agent_stream;
mod single_agent_tools;
mod sub_agent;
mod sub_agent_prompt;
mod sub_agent_stream;
mod sub_agent_task_prompt;
pub(crate) mod sub_message;
pub use crate::task_board::sub_agent_task_board_store_key;
pub use session_inner::resolve_turn_agent_skill_state;
mod util;
mod worker_followup;

pub type StreamTx = crate::models::ChatStreamSender;

pub use app_state::AppState;
pub use app_state::EffectiveSkillIds;
pub use app_state::GlobalMcpView;
pub use app_state::SessionSummons;
pub use session::{run_chat, ChatRunOutcome};
