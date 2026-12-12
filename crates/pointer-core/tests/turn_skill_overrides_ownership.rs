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

use std::collections::{BTreeMap, HashMap};

use pointer_core::chat_service::{resolve_turn_agent_skill_state, AppState};
use pointer_core::models::{SkillToggle, UserSettings};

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
    alice.agent_skill_state.insert(
        "general".to_string(),
        ids.iter()
            .map(|id| (id.clone(), SkillToggle::On))
            .collect(),
    );
    pointer_core::storage::save_user_settings_for("alice", &alice).expect("save alice");

    // 交互聊天请求不带开关表 → 必须读到 alice 的 12 个，而不是空表。
    let resolved = resolve_turn_agent_skill_state(&state, "alice", &HashMap::new());
    let alice_toggles = resolved.get("general").cloned().unwrap_or_default();
    assert_eq!(alice_toggles.len(), 12, "应读到 alice 的 12 个技能开关");
    assert!(
        ids.iter()
            .all(|id| alice_toggles.get(id) == Some(&SkillToggle::On)),
        "无回合身份时未按会话行 uid 读到用户的 agentSkillState：{alice_toggles:?}"
    );

    // bob 没配过 → 不得串到 alice。
    let resolved_bob = resolve_turn_agent_skill_state(&state, "bob", &HashMap::new());
    assert!(
        !resolved_bob.contains_key("general"),
        "不同用户之间串号：bob 读到了 {:?}",
        resolved_bob.get("general")
    );

    // 请求显式带开关表（接口 / 测试注入）→ 以请求为准。
    let mut request = HashMap::new();
    request.insert(
        "general".to_string(),
        BTreeMap::from([("only-one".to_string(), SkillToggle::On)]),
    );
    let resolved_req = resolve_turn_agent_skill_state(&state, "alice", &request);
    assert_eq!(
        resolved_req.get("general").and_then(|t| t.get("only-one")),
        Some(&SkillToggle::On),
        "请求显式带开关表时应以请求为准"
    );

    // 端到端：同一份开关表进 build_plan，12 个必须全部出现在注入列表里。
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
    // 开关只加不减：12 个配置的技能必须在注入列表里，general 自带的默认技能也保留。
    assert!(
        expected.iter().all(|id| plan.resolved_skill_ids.contains(id)),
        "配置 12 个技能，build_plan 必须解析出这 12 个：{:?}",
        plan.resolved_skill_ids
    );
    assert!(
        plan.resolved_skill_ids.iter().any(|id| id == "skill-manager"),
        "默认技能不应被开关表挤掉：{:?}",
        plan.resolved_skill_ids
    );
}
