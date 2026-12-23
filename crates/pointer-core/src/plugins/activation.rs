//! 插件启用装配：把插件的 skills / agents / rules / tools 接入现有 Registry。
//!
//! 设计稿 §4.4 能力单元 → 现有代码映射。`activate` 在插件授权启用后调用；
//! `deactivate` 在禁用 / 卸载时调用（按 `plugin_id` 精确注销，幂等）。

use crate::agents::AgentRegistry;
use crate::dispatcher::HookRegistry;
use crate::extensions::{
    new_extension_message_id, now_ms, ExtensionRegistry, MessageLoopPromptsAfterContext,
    MessageLoopPromptsAfterHook,
};
use crate::models::{ChatMessage, Role};
use crate::plugins::registry::PluginRecord;
use crate::plugins::tool_provider::build_sidecar_tool_entry;
use crate::skills::{external::load_skill_from_dir, SkillRegistry};
use crate::tools::ToolRegistry;
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::path::Path;
use std::sync::Arc;

/// 插件规则注入 hook 的 override_key 前缀（每插件一个，可被重复注册替换）。
fn plugin_rules_hook_key(plugin_id: &str) -> String {
    format!("plugin:{plugin_id}:rules")
}

/// 激活一个插件：注册其声明的工具 / skill / agent / rule / hooks 到现有 Registry。
/// 幂等：先按 plugin_id 注销再注册，重复调用安全。
///
/// `env` 是**调用方显式给出**的执行环境：插件目录的文件读写与 sidecar 可执行文件
/// 判定都走它，不再用宿主 `std::fs`（容器档位下宿主视图看不到插件目录）。
pub fn activate_plugin(
    tools: &ToolRegistry,
    skills: &SkillRegistry,
    agents: &AgentRegistry,
    extensions: &ExtensionRegistry,
    hook_registry: &HookRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<()> {
    deactivate_plugin(tools, skills, agents, extensions, hook_registry, &record.id);
    activate_tools(tools, record, env)?;
    // 专家自带技能不进入全局常规技能集合：只在会话召唤时由
    // `activate_plugin_catalog` 加载进回合 overlay。普通插件仍保持全局装配。
    if !record.is_expert() {
        activate_skills(skills, record, env)?;
    }
    activate_agents(agents, record, env)?;
    activate_rules(extensions, record, env)?;
    crate::plugins::hooks::register_plugin_hooks(Some(env.as_ref()), hook_registry, record)?;
    log::info!(
        "plugin activated: {} (dir={})",
        record.id,
        record.dir.display()
    );
    Ok(())
}

/// 注销一个插件：按 plugin_id 移除全部已注册能力（含 hooks）。
pub fn deactivate_plugin(
    tools: &ToolRegistry,
    skills: &SkillRegistry,
    agents: &AgentRegistry,
    extensions: &ExtensionRegistry,
    hook_registry: &HookRegistry,
    plugin_id: &str,
) {
    let n_tools = tools.unregister_by_plugin(plugin_id);
    let n_skills = skills.unregister_by_plugin(plugin_id);
    let n_agents = agents.unregister_by_plugin(plugin_id);
    let removed_rule =
        extensions.remove_message_loop_prompts_after(&plugin_rules_hook_key(plugin_id));
    crate::plugins::hooks::unregister_plugin_hooks(hook_registry, plugin_id);
    log::info!(
        "plugin deactivated: {} (tools={n_tools} skills={n_skills} agents={n_agents} rules={removed_rule})",
        plugin_id
    );
}

/// 会话级召唤用：只把插件的 skills / agents 加载进**调用方给的**注册表。
///
/// 不改全局注册表，也不装配 tools / rules / hooks —— 插件的全局启用状态不受影响。
pub fn activate_plugin_catalog(
    skills: &SkillRegistry,
    agents: &AgentRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<()> {
    activate_skills(skills, record, env)?;
    activate_agents_with(agents, record, env, true)?;
    Ok(())
}

/// 注册 `[[tools.tool]]` 声明的 sidecar 工具。
fn activate_tools(
    tools: &ToolRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<()> {
    for decl in &record.manifest.tools.tool {
        let entry = build_sidecar_tool_entry(&record.id, &record.dir, decl, env)
            .with_context(|| format!("插件工具注册失败: {}", decl.name))?;
        tools.register(entry);
    }
    Ok(())
}

/// 注册 `[skills] path` 目录下的每个 skill 子目录（含 SKILL.md）。
fn activate_skills(
    skills: &SkillRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<()> {
    let Some(dir_ref) = &record.manifest.skills else {
        return Ok(());
    };
    let root = crate::plugins::plugin_dir_in_env(env.as_ref(), record, &dir_ref.path);
    if !env.exists(&root) {
        log::warn!(
            "plugin {}: skills 目录不存在: {}",
            record.id,
            root.display()
        );
        return Ok(());
    }
    for entry in env.list_dir(&root)? {
        if !entry.is_dir {
            continue;
        }
        let path = entry.path;
        match load_skill_from_dir(env.as_ref(), &path) {
            Ok(mut def) => {
                def.plugin_id = Some(record.id.clone());
                def.provenance = "external".to_string();
                skills.register(def);
            }
            Err(err) => {
                log::warn!(
                    "plugin {}: skill 加载失败 {}: {err:#}",
                    record.id,
                    path.display()
                );
            }
        }
    }
    Ok(())
}

/// 注册 `[agents] path` 目录下的每个 agent 子目录（含 AGENT.md）。
fn activate_agents(
    agents: &AgentRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<()> {
    activate_agents_with(agents, record, env, false)
}

/// 同上；`session_catalog = true` 时（会话级召唤）把未声明 skillsPolicy 的
/// 插件 agent 放开为 `UserConfigurable`，好让召唤选中的技能能被 `build_plan` 注入。
/// 只作用于调用方给的回合专用注册表，不影响全局注册表里的同一插件。
fn activate_agents_with(
    agents: &AgentRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
    session_catalog: bool,
) -> Result<()> {
    let Some(dir_ref) = &record.manifest.agents else {
        return Ok(());
    };
    let root = crate::plugins::plugin_dir_in_env(env.as_ref(), record, &dir_ref.path);
    if !env.exists(&root) {
        log::warn!(
            "plugin {}: agents 目录不存在: {}",
            record.id,
            root.display()
        );
        return Ok(());
    }
    for entry in env.list_dir(&root)? {
        if !entry.is_dir {
            continue;
        }
        let path = entry.path;
        match crate::agents::load_agent_from_dir(env.as_ref(), &path) {
            Ok(mut agent) => {
                agent.def.plugin_id = Some(record.id.clone());
                if session_catalog
                    && matches!(
                        agent.def.skills_policy,
                        crate::agents::SkillsPolicy::Disabled
                    )
                {
                    agent.def.skills_policy = crate::agents::SkillsPolicy::UserConfigurable;
                }
                agents.register(agent);
            }
            Err(err) => {
                log::warn!(
                    "plugin {}: agent 加载失败 {}: {err:#}",
                    record.id,
                    path.display()
                );
            }
        }
    }
    Ok(())
}

/// 注册 `[rules] path` 目录下的规则文件（.md / .mdc）为 MessageLoopPromptsAfter hook。
fn activate_rules(
    extensions: &ExtensionRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<()> {
    let Some(dir_ref) = &record.manifest.rules else {
        return Ok(());
    };
    let root = crate::plugins::plugin_dir_in_env(env.as_ref(), record, &dir_ref.path);
    if !env.exists(&root) {
        log::warn!("plugin {}: rules 目录不存在: {}", record.id, root.display());
        return Ok(());
    }
    let mut contents = Vec::new();
    collect_rule_files(env, &root, &mut contents)?;
    if contents.is_empty() {
        return Ok(());
    }
    let hook = PluginRulesHook {
        plugin_id: record.id.clone(),
        plugin_name: record.manifest.plugin.name.clone(),
        rules: contents,
    };
    extensions.register_message_loop_prompts_after(Arc::new(hook));
    Ok(())
}

fn collect_rule_files(
    env: &Arc<dyn crate::env::Environment>,
    root: &Path,
    out: &mut Vec<RuleFile>,
) -> Result<()> {
    for entry in env.list_dir(root)? {
        let path = entry.path;
        if entry.is_dir {
            collect_rule_files(env, &path, out)?;
        } else {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let lower = name.to_ascii_lowercase();
            if !(lower.ends_with(".md") || lower.ends_with(".mdc")) {
                continue;
            }
            let content = env
                .read_to_string(&path)
                .with_context(|| format!("读取规则文件失败: {}", path.display()))?;
            out.push(RuleFile { name, content });
        }
    }
    Ok(())
}

struct RuleFile {
    name: String,
    content: String,
}

/// 插件规则注入 hook：把插件规则文本追加为每轮最后的 user 消息。
struct PluginRulesHook {
    plugin_id: String,
    plugin_name: String,
    rules: Vec<RuleFile>,
}

#[async_trait]
impl MessageLoopPromptsAfterHook for PluginRulesHook {
    fn override_key(&self) -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Owned(plugin_rules_hook_key(&self.plugin_id))
    }

    fn sort_key(&self) -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Owned(format!("_70_plugin_rules:{}", self.plugin_id))
    }

    async fn execute(&self, ctx: &mut MessageLoopPromptsAfterContext<'_>) -> Result<()> {
        if self.rules.is_empty() {
            return Ok(());
        }
        let body = self
            .rules
            .iter()
            .map(|r| format!("### {}\n{}", r.name, r.content.trim()))
            .collect::<Vec<_>>()
            .join("\n\n");
        let content = format!(
            "【插件规则：{}（{}）】\n{}",
            self.plugin_name, self.plugin_id, body
        );
        ctx.injected_tail.push(ChatMessage {
            turn_elapsed_ms: None,
            id: new_extension_message_id("plugin_rules"),
            role: Role::User,
            content,
            status: "done".into(),
            created_at: now_ms(),
            tool_calls: None,
            tool_call_id: None,
            tool_name: None,
            error_message: None,
            reasoning: None,
            thoughts: None,
            headline: None,
            raw_content: None,
            tool_raw_output: None,
            agent_id: None,
            agent_instance_id: None,
            agent_name: None,
            agent_trace: None,
            image_slot_labels: None,
            images_base64: None,
            computer_round_screen_rel_path: None,
            ui_bindings: None,
            context_state: None,
            attachments: None,
            anchor_message_id: None,
            trace_id: None,
            task_id: None,
            spawn_depth: None,
            agent_chain: None,
        });
        Ok(())
    }
}

/// 便捷函数：根据 manifest 构建示例插件目录结构（测试用）。
// 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
#[cfg(test)]
pub(crate) fn write_example_plugin(root: &Path, plugin_id: &str) -> Result<std::path::PathBuf> {
    use std::fs;
    let dir = root.join(plugin_id);
    fs::create_dir_all(dir.join("skills/demo-skill"))?;
    fs::create_dir_all(dir.join("agents/demo-agent"))?;
    fs::create_dir_all(dir.join("rules"))?;
    fs::create_dir_all(dir.join("bin"))?;

    let manifest = format!(
        r#"[plugin]
id = "{plugin_id}"
name = "示例插件"
version = "1.0.0"
api_version = "v1"
description = "P1 验收示例插件"

[skills]
path = "skills/"

[agents]
path = "agents/"

[rules]
path = "rules/"

[[tools.tool]]
name = "demo_hello"
risk_level = "low"
requires_approval = false
description = "问候演示工具"
exec = {{ command = "bin/demo-tool", transport = "sidecar" }}
"#
    );
    fs::write(dir.join("pointer-plugin.toml"), manifest)?;

    fs::write(
        dir.join("skills/demo-skill/SKILL.md"),
        "---\nname: demo-skill\ndescription: 演示技能\n---\n\n演示内容。\n",
    )?;
    fs::write(
        dir.join("agents/demo-agent/AGENT.md"),
        "---\nid: demo-agent\nname: Demo Agent\ndescription: 演示子代理\nrole: worker\nenabled: true\n---\n\nYou are a demo agent.\n",
    )?;
    fs::write(dir.join("rules/guardrail.md"), "# 规则\n\n插件规则正文。\n")?;
    let tool_path = dir.join("bin/demo-tool");
    fs::write(
        &tool_path,
        "#!/bin/sh\nprintf '{\"ok\": true, \"result\": \"hello\"}\\n'\n",
    )?;
    // 赋予可执行权限（Unix）
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&tool_path)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&tool_path, perms)?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    // 测试代码在宿主临时目录（`tempfile::tempdir`）里造夹具，不进入会话环境。
    #![allow(clippy::disallowed_methods, clippy::disallowed_types)]
    use super::*;
    use crate::agents::computer::ComputerState;
    use crate::agents::AgentProfile;
    use crate::extensions::{MessageLoopPromptsAfterContext, MessageLoopPromptsAfterHook};
    use crate::models::ChatMessage;
    use crate::plugins::registry::{PluginRegistry, PluginStatus};
    use crate::plugins::PluginScope;
    use std::path::PathBuf;

    fn build_registries() -> (
        ToolRegistry,
        SkillRegistry,
        AgentRegistry,
        ExtensionRegistry,
        crate::dispatcher::HookRegistry,
    ) {
        (
            ToolRegistry::new(),
            SkillRegistry::new(),
            AgentRegistry::new(),
            ExtensionRegistry::new(),
            crate::dispatcher::HookRegistry::new(),
        )
    }

    /// 插件注册表要求「当前用户的执行环境」才允许扫描/授权（阶段 2 fail-closed），
    /// 而且授权文件是**新建**的——`PathMap::to_host` 只 canonicalize 已存在路径，
    /// 所以用户树必须用规范化后的临时目录。
    ///
    /// 返回值里的 `Arc<dyn Environment>` 就是刚绑定的那份环境：装配层现在**显式**收
    /// 环境，不再自己查线程绑定。
    #[allow(clippy::type_complexity)]
    fn registry_fixture(
        tmp: &tempfile::TempDir,
    ) -> (
        PluginRegistry,
        PathBuf,
        crate::env::EnvironmentGuard,
        Arc<dyn crate::env::Environment>,
    ) {
        let base = tmp.path().canonicalize().expect("canonical temp dir");
        let session = crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
            .expect("session");
        let env_handle = session.environment();
        let env = crate::env::EnvironmentGuard::enter(session);
        let plugin_dir = write_example_plugin(&base.join("plugins"), "com.example.demo")
            .expect("write example plugin");
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        (reg, plugin_dir, env, env_handle)
    }

    /// 注册表要显式作用域：测试从当前线程绑定里取（与原 `current_plugin_scope` 同源）。
    fn scope() -> String {
        crate::env::current_session()
            .map(|session| session.scope().id.clone())
            .unwrap_or_default()
    }

    #[test]
    fn activate_plugin_registers_all_capabilities_with_plugin_id() {
        // sidecar 工具要真跑脚本；Windows 上没有 POSIX shell，跳过。
        if crate::env::skip_test_without_posix_shell(
            "activate_plugin_registers_all_capabilities_with_plugin_id",
        ) {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (reg, plugin_dir, _env, env) = registry_fixture(&tmp);

        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.demo").unwrap();
        assert_eq!(record.status, PluginStatus::Enabled);

        let (tools, skills, agents, extensions, hook_registry) = build_registries();
        activate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            &record,
            &env,
        )
        .unwrap();

        // 工具：demo_hello 注册且带 plugin_id
        let def = tools.get_def("demo_hello").expect("tool registered");
        assert_eq!(def.name, "demo_hello");
        assert_eq!(tools.tool_risk_level("demo_hello").as_deref(), Some("low"));
        assert!(tools
            .tool_names_by_plugin("com.example.demo")
            .contains(&"demo_hello".to_string()));
        // 工具可执行：sidecar 进程 + JSON 协议
        // 上下文必须带**本测试**的会话环境：`local_default()` 会换成另一个 home，
        // 插件脚本落在它的沙箱范围外，exec 直接被拒（退出码 126）。
        let tool_ctx = crate::tools::context::ToolContext::new(
            "plugin-activation-test",
            crate::platform_auth::LOCAL_USER_ID,
            crate::env::require_session().expect("bound session"),
            record.dir.clone(),
        );
        let out = tools
            .invoke(&tool_ctx, "demo_hello", serde_json::json!({}))
            .unwrap();
        assert_eq!(out, "hello");

        // skill：demo-skill 注册且带 plugin_id
        let skill = skills.get("demo-skill").expect("skill registered");
        assert_eq!(skill.plugin_id.as_deref(), Some("com.example.demo"));
        assert_eq!(skill.provenance, "external");

        // agent：demo-agent 注册且带 plugin_id
        let agent = agents.get("demo-agent").expect("agent registered");
        let def = agent.def();
        assert_eq!(def.id, "demo-agent");
        assert_eq!(def.plugin_id.as_deref(), Some("com.example.demo"));
        assert_eq!(def.role, "worker");

        // rule：MessageLoopPromptsAfter hook 注册
        let key = plugin_rules_hook_key("com.example.demo");
        let removed = extensions.remove_message_loop_prompts_after(&key);
        assert!(removed, "rules hook should be registered");
        // 再次移除应为 false（幂等）
        assert!(!extensions.remove_message_loop_prompts_after(&key));
    }

    #[test]
    fn expert_plugin_skills_are_loaded_only_into_session_catalog() {
        let tmp = tempfile::tempdir().unwrap();
        let (reg, plugin_dir, _env, env) = registry_fixture(&tmp);
        let manifest_path = plugin_dir.join("pointer-plugin.toml");
        let manifest = std::fs::read_to_string(&manifest_path).unwrap().replace(
            "description = \"P1 验收示例插件\"",
            "description = \"P1 验收示例插件\"\n\n[metadata]\nsource = \"workbuddy-expert\"",
        );
        std::fs::write(&manifest_path, manifest).unwrap();

        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.demo").unwrap();
        assert!(record.is_expert());

        let (tools, skills, agents, extensions, hook_registry) = build_registries();
        activate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            &record,
            &env,
        )
        .unwrap();
        assert!(
            skills.get("demo-skill").is_none(),
            "专家技能不能进入全局常规技能注册表"
        );

        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        activate_plugin_catalog(&session_skills, &session_agents, &record, &env).unwrap();
        let skill = session_skills
            .get("demo-skill")
            .expect("召唤目录仍应加载专家技能");
        assert_eq!(skill.plugin_id.as_deref(), Some("com.example.demo"));
    }

    #[test]
    fn deactivate_plugin_removes_all_capabilities() {
        let tmp = tempfile::tempdir().unwrap();
        let (reg, plugin_dir, _env, env) = registry_fixture(&tmp);

        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.demo").unwrap();

        let (tools, skills, agents, extensions, hook_registry) = build_registries();
        activate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            &record,
            &env,
        )
        .unwrap();
        assert!(tools.get_def("demo_hello").is_some());
        assert!(skills.get("demo-skill").is_some());
        assert!(agents.get("demo-agent").is_some());

        deactivate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            "com.example.demo",
        );
        assert!(tools.get_def("demo_hello").is_none());
        assert!(skills.get("demo-skill").is_none());
        assert!(agents.get("demo-agent").is_none());
        assert!(!extensions
            .remove_message_loop_prompts_after(&plugin_rules_hook_key("com.example.demo")));
    }

    #[test]
    fn activate_plugin_is_idempotent() {
        let tmp = tempfile::tempdir().unwrap();
        let (reg, plugin_dir, _env, env) = registry_fixture(&tmp);
        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.demo").unwrap();

        let (tools, skills, agents, extensions, hook_registry) = build_registries();
        activate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            &record,
            &env,
        )
        .unwrap();
        activate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            &record,
            &env,
        )
        .unwrap();
        assert!(tools.get_def("demo_hello").is_some());
        assert!(skills.get("demo-skill").is_some());
        assert!(agents.get("demo-agent").is_some());
        assert_eq!(tools.tool_names_by_plugin("com.example.demo").len(), 1);
    }

    #[tokio::test]
    async fn rules_hook_injects_content() {
        let tmp = tempfile::tempdir().unwrap();
        let (reg, plugin_dir, _env, env) = registry_fixture(&tmp);
        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        reg.authorize(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.enable(crate::env::process_io().as_ref(), &scope(), "com.example.demo").unwrap();
        reg.scan_roots(&scope(), &[(plugin_dir.clone(), PluginScope::User)]).unwrap();
        let record = reg.get(&scope(), "com.example.demo").unwrap();

        let (tools, skills, agents, extensions, hook_registry) = build_registries();
        activate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            &record,
            &env,
        )
        .unwrap();

        let computer = ComputerState::default_for_test();
        let base: &[ChatMessage] = &[];
        let mut tail = Vec::new();
        let mut ctx = MessageLoopPromptsAfterContext {
            computer_state: &computer,
            lead_agent_profile: AgentProfile::General,
            base_messages: base,
            injected_tail: &mut tail,
            conversation_id: "test",
            stream: None,
            round_assistant_message_id: None,
            round_screen_dump_prefix: None,
            task_board_store: Arc::new(crate::task_board::TaskBoardStore::new()),
            task_board_store_key: "test",
            user_dynamic_inject_enabled: true,
            workspace_root: "",
        };

        // 取出 rules hook 手动执行（模拟 run_message_loop_prompts_after）
        let hooks: Vec<Arc<dyn MessageLoopPromptsAfterHook>> = extensions.hooks_snapshot();
        assert!(!hooks.is_empty());
        for h in hooks {
            h.execute(&mut ctx).await.unwrap();
        }
        let injected = tail
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(injected.contains("插件规则"), "injected: {injected}");
        assert!(injected.contains("guardrail.md"));
    }
}
