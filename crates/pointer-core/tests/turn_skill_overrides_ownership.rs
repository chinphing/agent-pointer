//! 回合级技能启用解析的归属回归测试。
//!
//! 现场故障：交互聊天请求不带 `agentSkillOverrides`，`run_chat` 入口在拿到会话行
//! `session_user_id` 之前读设置 —— 线程槽和回合快照都还没有身份，
//! `load_user_settings_for(None)` 返回默认值（空表），随后 `resolve_skill_ids` 落到
//! agent 的 `defaultSkillIds`（general = 5 个 bundled）。用户配的 12 个技能一个都
//! 没注入，UI 却按前端内存里的 override 显示 12/16。
//!
//! 契约：解析必须按**会话行 uid** 读设置；请求显式带 overrides 时以请求为准；
//! 不同用户之间不得串号。
//!
//! 单独一个测试二进制：`POINTER_DEPLOYMENT_MODE` / `POINTER_APP_DATA_DIR` /
//! `POINTER_HOME` 必须在 `OnceLock` 首次初始化前设置，且同一进程内 env 是全局的。

use std::collections::HashMap;

use pointer_core::chat_service::{resolve_turn_agent_skill_overrides, AppState};
use pointer_core::models::UserSettings;

#[test]
fn turn_overrides_come_from_conversation_owner_without_thread_identity() {
    // 先设好隔离目录，再显式定型档位。用 platform 档位：standalone/local 是
    // 「单机单用户共用宿主目录」，所有 uid 读同一份 settings.json，无法验证跨用户隔离。
    let data_dir = tempfile::tempdir().expect("temp app data dir");
    let pointer_home = data_dir.path().join("pointer-home");
    std::env::set_var("POINTER_DEPLOYMENT_MODE", "platform");
    std::env::set_var("POINTER_APP_DATA_DIR", data_dir.path());
    std::env::set_var("POINTER_HOME", &pointer_home);
    pointer_core::deployment_mode::init_from_env();
    assert!(
        pointer_core::deployment_mode::is_platform(),
        "本用例需要 platform 档位（按 uid 隔离的用户树）；实际 {}",
        pointer_core::deployment_mode::deployment_mode()
    );

    let state = AppState::new();
    // 前提：本线程没有回合身份（等价于 spawn 出来的回合刚开始的那一刻）。
    assert_eq!(
        pointer_core::session_user_env::current_session_user_id(),
        None,
        "前提：本线程没有回合身份"
    );

    // alice 配了 12 个技能。
    let ids: Vec<String> = (0..12).map(|i| format!("skill-{i}")).collect();
    let mut alice = UserSettings::default();
    alice
        .agent_skill_overrides
        .insert("general".to_string(), ids.clone());
    pointer_core::storage::save_user_settings_for("alice", &alice).expect("save alice");

    // 交互聊天请求不带 overrides → 必须读到 alice 的 12 个，而不是空表。
    let resolved = resolve_turn_agent_skill_overrides(&state, "alice", &HashMap::new());
    assert_eq!(
        resolved.get("general"),
        Some(&ids),
        "无回合身份时未按会话行 uid 读到用户的 agentSkillOverrides"
    );

    // bob 没配过 → 不得串到 alice。
    let resolved_bob = resolve_turn_agent_skill_overrides(&state, "bob", &HashMap::new());
    assert!(
        resolved_bob.get("general").is_none(),
        "不同用户之间串号：bob 读到了 {:?}",
        resolved_bob.get("general")
    );

    // 请求显式带 overrides（接口 / 测试注入）→ 以请求为准。
    let mut request = HashMap::new();
    request.insert("general".to_string(), vec!["only-one".to_string()]);
    let resolved_req = resolve_turn_agent_skill_overrides(&state, "alice", &request);
    assert_eq!(
        resolved_req.get("general"),
        Some(&vec!["only-one".to_string()]),
        "请求显式带 overrides 时应以请求为准"
    );

    // 端到端：同一份 overrides 进 build_plan，12 个必须全部出现在注入列表里。
    let skills = state.skills_for("alice");
    let agents = state.agents_for("alice");
    let tools = pointer_core::tools::ToolRegistry::new();
    let plan = pointer_core::agents::AgentOrchestrator::build_plan(
        &agents,
        &skills,
        pointer_core::env::process_io().as_ref(),
        &tools,
        &[],
        &resolved,
        Some("general"),
        pointer_core::models::ComputerDelegation::Confirm,
    );
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(
        plan.resolved_skill_ids, expected,
        "配置 12 个技能，build_plan 必须解析出 12 个"
    );
}
