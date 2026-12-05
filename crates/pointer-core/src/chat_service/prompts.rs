use crate::agents::computer::ComputerState;
use crate::agents::{
    expand_agent_prompt_placeholders, rendered_charts_inject, rendered_html_tables_inject,
    rendered_media_delivery_inject, rendered_mermaid_diagrams_inject,
    rendered_svg_diagrams_inject, AgentProfile, SessionInjectVars,
};

/// `MEDIA_DELIVERY` — general / coder / computer.
fn wants_reply_media_prompts(profile: &AgentProfile) -> bool {
    matches!(
        profile,
        AgentProfile::General | AgentProfile::Coder | AgentProfile::Computer
    )
}

/// Charts, Mermaid, SVG, and HTML tables — general / coder only.
fn wants_diagram_prompts(profile: &AgentProfile) -> bool {
    matches!(profile, AgentProfile::General | AgentProfile::Coder)
}

/// Cacheable lead role prompts, in reading order: the agent's own role prompt
/// (which already carries `COMMUNICATION_PUBLIC` between its `AGENT.md` body and
/// its `COMMUNICATION.md`), then the output-format slices.
///
/// The format slices come last because they are delivery mechanics — how to
/// render a chart, a diagram, a file — not how to behave. They used to sit
/// ahead of the role prompt, so the model met `chartjs` fence syntax before it
/// knew what job it was doing.
///
/// Shared by direct single-agent and sub-agent rounds (computer uses the same
/// tier path in both).
pub(crate) fn push_agent_role_cacheable_prompts(
    cacheable: &mut Vec<String>,
    profile: &AgentProfile,
    _computer_state: Option<&ComputerState>,
    _conversation_id: &str,
    session_vars: &SessionInjectVars,
    non_computer_system_prompts: &[String],
) {
    cacheable.extend(
        non_computer_system_prompts
            .iter()
            .map(|p| expand_agent_prompt_placeholders(p, session_vars)),
    );
    if wants_reply_media_prompts(profile) {
        if let Some(block) = rendered_media_delivery_inject() {
            cacheable.push(block);
        }
    }
    if wants_diagram_prompts(profile) {
        if let Some(block) = rendered_charts_inject() {
            cacheable.push(block);
        }
        if let Some(block) = rendered_mermaid_diagrams_inject() {
            cacheable.push(block);
        }
        if let Some(block) = rendered_svg_diagrams_inject() {
            cacheable.push(block);
        }
        if let Some(block) = rendered_html_tables_inject() {
            cacheable.push(block);
        }
    }
}

/// Appends `[Environment]` + **calendar date only** to cacheable system slices.
///
/// `env` 是本会话的执行环境：沙箱档位下它决定「命令环境」那一行报 guest 还是宿主。
pub(crate) fn push_env_to_cacheable(
    system_cacheable: &mut Vec<String>,
    env: Option<&dyn crate::env::Environment>,
) {
    system_cacheable.push(format!(
        "[Environment]\n{}",
        crate::env_prompt::build_environment_system_prompt_slice(env)
    ));
}

/// Computer 的 OS 段：按**本会话执行环境**选 guest 还是宿主那份。
///
/// 注册时只烘焙平台无关段（见 `agents::builtin_computer_communication`），OS 段
/// 在这里按会话追加：local 档位控制宿主桌面 → 宿主那份；Docker / envd 档位控制
/// 容器 / 远端桌面 → guest 那份。取值在会话内稳定（Docker 常量、envd 探测一次
/// 缓存），不会让 prompt cache 每轮失效。
pub(crate) fn push_computer_os_to_cacheable(
    system_cacheable: &mut Vec<String>,
    profile: &AgentProfile,
    conversation_id: &str,
) {
    if !matches!(profile, AgentProfile::Computer) {
        return;
    }
    let env = crate::env::prompt_session_env(conversation_id);
    let os_md = crate::agents::computer_os_prompt_md_for_env(env.as_deref()).trim();
    if !os_md.is_empty() {
        system_cacheable.push(os_md.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_prompt_precedes_output_format_slices() {
        // Format slices (charts, diagrams, media) are delivery mechanics. They
        // used to be pushed ahead of the role prompt, so the model met fence
        // syntax before it knew what job it was doing.
        let mut cacheable = Vec::new();
        push_agent_role_cacheable_prompts(
            &mut cacheable,
            &AgentProfile::General,
            None,
            "",
            &SessionInjectVars {
                workspace_root: "/tmp/ws",
            },
            &["ROLE_PROMPT_SENTINEL".to_string()],
        );
        let role_at = cacheable
            .iter()
            .position(|s| s.contains("ROLE_PROMPT_SENTINEL"))
            .expect("role prompt pushed");
        assert_eq!(role_at, 0, "role prompt must be the first slice");
        assert!(
            cacheable.len() > 1,
            "format slices should follow the role prompt, not vanish"
        );
    }

    #[test]
    fn computer_os_slice_is_appended_for_the_computer_profile_only() {
        let mut cacheable = Vec::new();
        push_computer_os_to_cacheable(&mut cacheable, &AgentProfile::General, "no-such-conv");
        assert!(cacheable.is_empty(), "只有 computer 需要 OS 段");

        push_computer_os_to_cacheable(&mut cacheable, &AgentProfile::Computer, "no-such-conv");
        assert_eq!(cacheable.len(), 1);
        // 没有会话环境（local 档位）= 控制宿主桌面 → 宿主那份。
        assert_eq!(
            cacheable[0],
            crate::agents::computer_os_prompt_md_for_env(None).trim()
        );
    }

    #[test]
    fn env_slice_is_pushed_with_the_environment_header() {
        let mut cacheable = Vec::new();
        push_env_to_cacheable(&mut cacheable, None);
        assert_eq!(cacheable.len(), 1);
        assert!(cacheable[0].starts_with("[Environment]\n"));
        assert!(cacheable[0].contains("Local date:"));
    }
}
