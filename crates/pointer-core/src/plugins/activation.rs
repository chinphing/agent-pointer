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
    activate_plugin_tools(tools, record, env)?;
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
/// 不改全局注册表，也不装配 rules / hooks —— 插件的全局启用状态不受影响。
///
/// 返回本回合应作为 lead 的 agent id：
/// - 专家插件且 base 继承成功 → **base agent id**（`general` / `coder` / `computer`）；
///   调用方注册表里该 id 下是「base + 专家层」合成的 lead 视图（覆盖 fork 的内置 base）；
/// - 专家插件但 base 不可用（回退旧行为）→ 专家自己的 lead agent id；
/// - 非专家 / 无有效 lead → `None`。
pub fn activate_plugin_catalog(
    skills: &SkillRegistry,
    agents: &AgentRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Result<Option<String>> {
    activate_skills(skills, record, env)?;
    activate_agents_with(agents, record, env, true)
}

/// 注册 `[[tools.tool]]` 声明的 sidecar 工具（插件启用装配 / 会话召唤共用）。
pub(crate) fn activate_plugin_tools(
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
    activate_agents_with(agents, record, env, false).map(|_| ())
}

/// 专家插件默认工具基线（空 accessPolicy 时套用）：lead 版。
///
/// 专家包通常只写提示词 / 技能，不声明 `allowTools`；没有基线时这些 agent
/// 连读写文件、跑命令都做不到。
const EXPERT_LEAD_BASE_TOOLS: &[&str] = &[
    "file_read",
    "file_write",
    "file_edit",
    "file_grep",
    "file_glob",
    "file_list",
    "terminal",
    "web_search",
    "web_fetch",
    "skill_read",
    "skill_import",
    "ask_user",
    "media_understand",
    "image_generate",
    "run_subagent",
    "job",
];

/// 专家团成员版基线：lead 版去掉 `run_subagent` / `job` / `ask_user`。
const EXPERT_MEMBER_BASE_TOOLS: &[&str] = &[
    "file_read",
    "file_write",
    "file_edit",
    "file_grep",
    "file_glob",
    "file_list",
    "terminal",
    "web_search",
    "web_fetch",
    "skill_read",
    "skill_import",
    "media_understand",
    "image_generate",
];

/// 同上；`session_catalog = true` 时（会话级召唤）把未声明 skillsPolicy 的
/// 插件 agent 放开为 `UserConfigurable`，好让召唤选中的技能能被 `build_plan` 注入。
/// 只作用于调用方给的回合专用注册表，不影响全局注册表里的同一插件。
///
/// 专家插件额外应用专家策略（见 [`apply_expert_policy`]）并继承 base agent
/// （见 [`inherit_expert_bases`]），返回 lead agent id：base 继承成功时是 base id
/// （`session_catalog` 时另以该 id 注册合成 lead 视图），否则是专家自己的 lead id。
fn activate_agents_with(
    agents: &AgentRegistry,
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
    session_catalog: bool,
) -> Result<Option<String>> {
    let Some(dir_ref) = &record.manifest.agents else {
        return Ok(None);
    };
    let root = crate::plugins::plugin_dir_in_env(env.as_ref(), record, &dir_ref.path);
    if !env.exists(&root) {
        log::warn!(
            "plugin {}: agents 目录不存在: {}",
            record.id,
            root.display()
        );
        return Ok(None);
    }
    let mut loaded: Vec<crate::agents::BaseAgent> = Vec::new();
    for entry in env.list_dir(&root)? {
        let path = entry.path;
        let agent_result = if entry.is_dir {
            crate::agents::load_agent_from_dir(env.as_ref(), &path)
        } else if !entry.is_dir && crate::agents::is_single_agent_md_file(&entry.name) {
            crate::agents::load_agent_from_file(env.as_ref(), &path)
        } else {
            continue;
        };
        match agent_result {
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
                loaded.push(agent);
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
    let expert_lead = if record.is_expert() {
        apply_expert_policy(&mut loaded, record, env)
    } else {
        None
    };
    let mut lead_agent_id = expert_lead.clone();
    let mut lead_view: Option<crate::agents::BaseAgent> = None;
    if record.is_expert() {
        // 专家继承 base agent（缺省 general）。base 缺失 / 被禁用 → 不继承，保持旧
        // 行为（lead 仍是专家自己的 agent id）。
        let inherited_bases = inherit_expert_bases(&mut loaded, agents);
        if session_catalog {
            if let Some(expert_id) = expert_lead.as_deref() {
                if let Some(base_id) = inherited_bases.get(expert_id) {
                    if let Some(expert) = loaded.iter().find(|a| a.def.id == expert_id) {
                        if let Some(base) = agents.get(base_id) {
                            lead_view = Some(build_expert_lead_view(&base.def(), expert));
                            lead_agent_id = Some(base_id.clone());
                        }
                    }
                }
            }
        }
    }
    for agent in loaded {
        agents.register(agent);
    }
    if let Some(view) = lead_view {
        // 仅会话 overlay：以 base id 注册「base + 专家层」lead 视图（覆盖 fork 里的
        // 内置 base）。全局激活绝不写 base id，避免污染所有会话。
        agents.register(view);
    }
    Ok(lead_agent_id)
}

/// 让专家插件加载出的每个 agent 继承它声明的 base agent（缺省 `general`）。
///
/// 返回「继承成功（profile / 工具 / 技能策略等已被 base 覆盖）的专家 agent id →
/// base id」映射。base 不在注册表 / 已禁用 → warn 并跳过该 agent（不继承）。
fn inherit_expert_bases(
    loaded: &mut [crate::agents::BaseAgent],
    agents: &AgentRegistry,
) -> std::collections::HashMap<String, String> {
    let mut inherited = std::collections::HashMap::new();
    for agent in loaded.iter_mut() {
        let base_id =
            crate::agents::resolve_expert_base_agent_id(agent.def.base_agent_id.as_deref());
        let Some(base) = agents.get(&base_id) else {
            log::warn!(
                "plugin agent {}: base agent `{base_id}` 不在注册表，保持旧行为（不继承）",
                agent.def.id
            );
            continue;
        };
        let base_def = base.def();
        if !base_def.enabled {
            log::warn!(
                "plugin agent {}: base agent `{base_id}` 已禁用，保持旧行为（不继承）",
                agent.def.id
            );
            continue;
        }
        inherit_from_base(
            agent,
            &base_id,
            &base_def,
            &base.raw_body(),
            &base.raw_communication(),
        );
        inherited.insert(agent.def.id.clone(), base_id);
    }
    inherited
}

/// 把 base agent 的能力合并进专家 def（一切以 base 为准；专家的技能 / 成员 /
/// config / UI 显式设置保留并叠加），并合成继承提示词。
fn inherit_from_base(
    expert: &mut crate::agents::BaseAgent,
    base_id: &str,
    base_def: &crate::agents::AgentDef,
    base_body: &str,
    base_communication: &str,
) {
    let expert_def = &mut expert.def;
    expert_def.profile = base_def.profile.clone();
    expert_def.access_policy = base_def.access_policy.clone();
    expert_def.tool_names = base_def.tool_names.clone();
    expert_def.default_skill_ids =
        merge_sorted_ids(&base_def.default_skill_ids, &expert_def.default_skill_ids);
    expert_def.skills_policy = base_def.skills_policy.clone();
    expert_def.allow_agents = merge_sorted_ids(&base_def.allow_agents, &expert_def.allow_agents);
    expert_def.config = merge_config(&base_def.config, &expert_def.config);
    let expert_label = expert_def
        .ui
        .composer_label
        .clone()
        .filter(|label| !label.trim().is_empty());
    let mut ui = base_def.ui.merge_over(&expert_def.ui);
    // UI 上的名字恒为专家名（专家显式 composerLabel 优先）。
    ui.composer_label = Some(expert_label.unwrap_or_else(|| expert_def.name.clone()));
    expert_def.ui = ui;
    expert_def.base_agent_id = Some(base_id.to_string());

    let (body, communication, system_prompt) = crate::agents::inherited_base_prompt_parts(
        &expert.body,
        base_id,
        &base_def.name,
        base_body,
        base_communication,
        &expert.communication,
    );
    expert.body = body;
    expert.communication = communication;
    expert.system_prompt = system_prompt;
}

/// 会话 overlay 的 lead 视图：`id` 用 base id，其余能力字段沿用「已继承 base 的
/// 专家 def」（profile / 工具 / 技能 / allow_agents / config / ui / plugin_id），
/// 提示词用同一份继承拼接结果。
fn build_expert_lead_view(
    base_def: &crate::agents::AgentDef,
    expert: &crate::agents::BaseAgent,
) -> crate::agents::BaseAgent {
    let mut def = expert.def.clone();
    def.id = base_def.id.clone();
    def.profile = base_def.profile.clone();
    def.builtin = base_def.builtin;
    def.enabled = base_def.enabled;
    def.base_agent_id = None;
    crate::agents::BaseAgent {
        def,
        system_prompt: expert.system_prompt.clone(),
        body: expert.body.clone(),
        communication: expert.communication.clone(),
    }
}

fn merge_sorted_ids(base: &[String], extra: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = base.iter().chain(extra.iter()).cloned().collect();
    ids.sort();
    ids.dedup();
    ids
}

fn merge_config(
    base: &std::collections::HashMap<String, String>,
    expert: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, String> {
    let mut merged = base.clone();
    for (key, value) in expert {
        merged.insert(key.clone(), value.clone());
    }
    merged
}

/// 从 manifest 的 metadata 取字符串（兼容手写 TOML 裸字符串与转换器写入的 JSON 字符串）。
fn metadata_string(manifest: &crate::plugins::manifest::PluginManifest, key: &str) -> Option<String> {
    if let Some(serde_json::Value::String(s)) =
        crate::plugins::registry::metadata_value(manifest, key)
    {
        let s = s.trim();
        if !s.is_empty() {
            return Some(s.to_string());
        }
    }
    manifest
        .metadata
        .as_ref()?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 从 manifest 的 metadata 取对象/JSON（`teamInfo` 可能是 JSON 字符串或对象）。
fn metadata_json(
    manifest: &crate::plugins::manifest::PluginManifest,
    key: &str,
) -> Option<serde_json::Value> {
    let parsed = crate::plugins::registry::metadata_value(manifest, key)?;
    if parsed.is_null() {
        // 手写 TOML 的裸字符串不是合法 JSON：直接返回原始值。
        return manifest.metadata.as_ref()?.get(key).cloned();
    }
    Some(parsed)
}

/// 解析专家插件的显式 lead id，按优先级：
/// 1. `[agents] lead`；2. `metadata.teamInfo.leadAgent`；3. 插件目录 `settings.json` 的 `.agent`；
/// 4. `metadata.leadAgent`；5. `metadata.agentName`。空白 / 空串忽略。
fn explicit_expert_lead(
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Option<String> {
    let manifest = &record.manifest;
    if let Some(lead) = manifest
        .agents
        .as_ref()
        .and_then(|dir| dir.lead.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(lead.to_string());
    }
    if let Some(team) = metadata_json(manifest, "teamInfo") {
        if let Some(lead) = team
            .get("leadAgent")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(lead.to_string());
        }
    }
    let settings_path = crate::plugins::plugin_dir_in_env(env.as_ref(), record, "settings.json");
    if env.exists(&settings_path) {
        if let Ok(text) = env.read_to_string(&settings_path) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(lead) = value
                    .get("agent")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(lead.to_string());
                }
            }
        }
    }
    for key in ["leadAgent", "agentName"] {
        if let Some(lead) = metadata_string(manifest, key) {
            return Some(lead);
        }
    }
    None
}

/// 专家策略：确定 lead、补全专家团成员 `allowAgents`、空策略套默认工具基线。
///
/// - 显式 lead 必须存在于本插件加载出的 agent 中、`enabled == true`、`role == "worker"`；
///   不满足则告警并回退。
/// - 回退：恰好 1 个 enabled worker → 用它；0 个 / 多个且无有效显式 lead → 告警，
///   不猜 lead（返回 `None`，不替换父级 lead）。
/// - lead 确定时，把同插件其余 enabled worker 追加进 lead 的 `allow_agents`。
/// - `access_policy.allow_tools` 与 `tool_names` 均为空时套默认基线（lead / 成员两版）；
///   显式写了 `allowTools` 或 `toolNames` 则尊重，不覆盖；`deny_tools` 保留。
///   该基线只是**兜底**：base agent 继承成功时（见 [`inherit_expert_bases`]）专家的
///   工具策略会被 base 的 `access_policy` 覆盖。
fn apply_expert_policy(
    loaded: &mut [crate::agents::BaseAgent],
    record: &PluginRecord,
    env: &Arc<dyn crate::env::Environment>,
) -> Option<String> {
    let plugin_id = record.id.as_str();
    let explicit = explicit_expert_lead(record, env);
    let mut lead_idx: Option<usize> = None;
    if let Some(lead) = explicit.as_deref() {
        match loaded.iter().position(|a| a.def.id == lead) {
            Some(idx) => {
                let def = &loaded[idx].def;
                if def.enabled && def.role == "worker" {
                    lead_idx = Some(idx);
                } else {
                    log::warn!(
                        "plugin {plugin_id}: 显式 lead `{lead}` 不可用（enabled={} role={}），回退",
                        def.enabled,
                        def.role
                    );
                }
            }
            None => {
                let candidates: Vec<String> =
                    loaded.iter().map(|a| a.def.id.clone()).collect();
                log::warn!(
                    "plugin {plugin_id}: 显式 lead `{lead}` 不在本插件 agent 中（候选: {candidates:?}），回退"
                );
            }
        }
    }
    if lead_idx.is_none() {
        let workers: Vec<usize> = loaded
            .iter()
            .enumerate()
            .filter(|(_, a)| a.def.enabled && a.def.role == "worker")
            .map(|(i, _)| i)
            .collect();
        match workers.len() {
            1 => lead_idx = Some(workers[0]),
            0 => log::warn!(
                "plugin {plugin_id}: 专家没有可用的 enabled worker agent，不替换 lead"
            ),
            n => log::warn!(
                "plugin {plugin_id}: 专家有 {n} 个 worker 但没有有效 lead，不猜 lead（不替换父级）"
            ),
        }
    }
    let lead_id = lead_idx.map(|idx| loaded[idx].def.id.clone());
    if let Some(idx) = lead_idx {
        let member_ids: Vec<String> = loaded
            .iter()
            .enumerate()
            .filter(|(i, a)| *i != idx && a.def.enabled && a.def.role == "worker")
            .map(|(_, a)| a.def.id.clone())
            .collect();
        let lead = &mut loaded[idx];
        lead.def.allow_agents.extend(member_ids);
        lead.def.allow_agents.sort();
        lead.def.allow_agents.dedup();
    }
    for (idx, agent) in loaded.iter_mut().enumerate() {
        if agent.def.plugin_id.as_deref() != Some(plugin_id) {
            continue;
        }
        let empty_policy =
            agent.def.access_policy.allow_tools.is_empty() && agent.def.tool_names.is_empty();
        if !empty_policy {
            continue;
        }
        let baseline: Vec<String> = if Some(idx) == lead_idx {
            EXPERT_LEAD_BASE_TOOLS
        } else {
            EXPERT_MEMBER_BASE_TOOLS
        }
        .iter()
        .map(|s| s.to_string())
        .collect();
        agent.def.access_policy.allow_tools = baseline.clone();
        agent.def.tool_names = baseline;
    }
    lead_id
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

    /// 成员基线 = lead 基线去掉编排 / 询问工具；两条基线都要带 `image_generate`
    /// （专家出概念图不再靠外部通道）。
    #[test]
    fn expert_baselines_include_image_generate() {
        assert!(EXPERT_LEAD_BASE_TOOLS.contains(&"image_generate"));
        assert!(EXPERT_MEMBER_BASE_TOOLS.contains(&"image_generate"));
        let lead_only: Vec<&str> = EXPERT_LEAD_BASE_TOOLS
            .iter()
            .copied()
            .filter(|t| !matches!(*t, "run_subagent" | "job" | "ask_user"))
            .collect();
        assert_eq!(lead_only, EXPERT_MEMBER_BASE_TOOLS.to_vec());
    }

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

    // ── 专家策略（显式 lead / 专家团成员 / 默认工具基线） ─────────────────

    /// 写一个最小专家插件：`agents` 里每个 `(id, enabled)` 生成一个 worker agent。
    /// `extra_metadata_toml` 追加进 `[metadata]` 段（如 `teamInfo = "{...}"`）。
    fn write_expert_plugin(
        plugins_root: &std::path::Path,
        plugin_id: &str,
        agents: &[(&str, bool)],
        agents_lead: Option<&str>,
        extra_metadata_toml: &str,
    ) -> PathBuf {
        let dir = plugins_root.join(plugin_id);
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        let lead_line = agents_lead
            .map(|lead| format!("lead = \"{lead}\"\n"))
            .unwrap_or_default();
        let manifest = format!(
            r#"[plugin]
id = "{plugin_id}"
name = "专家插件"
version = "1.0.0"
api_version = "v1"
description = "专家插件测试"

[agents]
path = "agents/"
{lead_line}
[metadata]
source = "workbuddy-expert"
{extra_metadata_toml}
"#
        );
        std::fs::write(dir.join("pointer-plugin.toml"), manifest).unwrap();
        for (id, enabled) in agents {
            let agent_dir = dir.join("agents").join(id);
            std::fs::create_dir_all(&agent_dir).unwrap();
            std::fs::write(
                agent_dir.join("AGENT.md"),
                format!(
                    "---\nid: {id}\nname: {id}\ndescription: 专家成员\nrole: worker\nenabled: {enabled}\n---\n\nYou are {id}.\n"
                ),
            )
            .unwrap();
        }
        dir
    }

    fn scan_expert_record(
        reg: &PluginRegistry,
        plugin_dir: &std::path::Path,
        plugin_id: &str,
    ) -> PluginRecord {
        reg.scan_roots(&scope(), &[(plugin_dir.to_path_buf(), PluginScope::User)])
            .unwrap();
        reg.get(&scope(), plugin_id).expect("record scanned")
    }

    #[test]
    fn expert_single_worker_becomes_lead_with_lead_baseline() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.single-expert";
        let dir = write_expert_plugin(&base.join("plugins"), plugin_id, &[("solo", true)], None, "");
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);
        assert!(record.is_expert());

        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("solo"));

        let def = session_agents.get("solo").unwrap().def();
        // lead 版基线：含 run_subagent / job / ask_user / image_generate
        assert!(def.access_policy.allow_tools.contains(&"run_subagent".to_string()));
        assert!(def.access_policy.allow_tools.contains(&"job".to_string()));
        assert!(def.access_policy.allow_tools.contains(&"ask_user".to_string()));
        assert!(def.access_policy.allow_tools.contains(&"image_generate".to_string()));
        assert_eq!(def.access_policy.allow_tools, def.tool_names);
    }

    #[test]
    fn expert_team_uses_explicit_lead_and_wires_members() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.team-expert";
        let dir = write_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("team-lead", true), ("member-a", true), ("member-b", true)],
            None,
            "teamInfo = \"{\\\"leadAgent\\\":\\\"team-lead\\\"}\"",
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("team-lead"));

        let lead_def = session_agents.get("team-lead").unwrap().def();
        assert_eq!(
            lead_def.allow_agents,
            vec!["member-a".to_string(), "member-b".to_string()]
        );
        assert!(lead_def.access_policy.allow_tools.contains(&"run_subagent".to_string()));

        let member_def = session_agents.get("member-a").unwrap().def();
        assert!(!member_def.access_policy.allow_tools.contains(&"run_subagent".to_string()));
        assert!(!member_def.access_policy.allow_tools.contains(&"job".to_string()));
        assert!(!member_def.access_policy.allow_tools.contains(&"ask_user".to_string()));
        assert!(member_def.access_policy.allow_tools.contains(&"file_read".to_string()));
        assert!(member_def.access_policy.allow_tools.contains(&"image_generate".to_string()));
        assert_eq!(member_def.access_policy.allow_tools, member_def.tool_names);
    }

    #[test]
    fn expert_agents_lead_field_beats_team_info() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.lead-priority";
        let dir = write_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("alpha", true), ("beta", true)],
            Some("beta"),
            "teamInfo = \"{\\\"leadAgent\\\":\\\"alpha\\\"}\"",
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("beta"));
        assert_eq!(
            session_agents.get("beta").unwrap().def().allow_agents,
            vec!["alpha".to_string()]
        );
    }

    #[test]
    fn expert_invalid_or_disabled_explicit_lead_falls_back_without_guessing() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));

        // 显式 lead 被禁用 → 回退到唯一 enabled worker。
        let plugin_id = "com.example.disabled-lead";
        let dir = write_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("off-lead", false), ("solo", true)],
            Some("off-lead"),
            "",
        );
        let record = scan_expert_record(&reg, &dir, plugin_id);
        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("solo"));

        // 显式 lead 不存在 + 多个 worker → 不猜 lead（None）。
        let plugin_id = "com.example.missing-lead";
        let dir = write_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("one", true), ("two", true)],
            Some("ghost"),
            "",
        );
        let record = scan_expert_record(&reg, &dir, plugin_id);
        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead, None);
        // 没有 lead → 所有 agent 套成员版基线。
        let def = session_agents.get("one").unwrap().def();
        assert!(!def.access_policy.allow_tools.contains(&"run_subagent".to_string()));

        // 0 个 enabled worker → None。
        let plugin_id = "com.example.no-worker";
        let dir = write_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("off-a", false), ("off-b", false)],
            None,
            "",
        );
        let record = scan_expert_record(&reg, &dir, plugin_id);
        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead, None);
    }

    #[test]
    fn expert_explicit_allow_tools_is_not_overridden() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.explicit-tools";
        let dir = write_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("solo", true)],
            None,
            "",
        );
        // 在 AGENT.md 里显式声明 accessPolicy.allowTools。
        std::fs::write(
            dir.join("agents/solo/AGENT.md"),
            "---\nid: solo\nname: solo\ndescription: 专家成员\nrole: worker\nenabled: true\naccessPolicy:\n  allowTools:\n    - file_read\n    - terminal\n---\n\nYou are solo.\n",
        )
        .unwrap();
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("solo"));
        let def = session_agents.get("solo").unwrap().def();
        assert_eq!(def.access_policy.allow_tools, vec!["file_read", "terminal"]);
    }

    // ── WorkBuddy 单文件 agents/<name>.md ──────────────────────────────────

    /// 写一个单文件专家插件：`files` 是 `(文件名, 内容)`，写进 `agents/`；
    /// `settings_json` 若给出则写插件根 `settings.json`。无 `[agents] lead` / teamInfo。
    fn write_single_file_expert_plugin(
        plugins_root: &std::path::Path,
        plugin_id: &str,
        files: &[(&str, &str)],
        settings_json: Option<&str>,
    ) -> PathBuf {
        let dir = plugins_root.join(plugin_id);
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        let manifest = format!(
            r#"[plugin]
id = "{plugin_id}"
name = "单文件专家插件"
version = "1.0.0"
api_version = "v1"
description = "单文件专家插件测试"

[agents]
path = "agents/"

[metadata]
source = "workbuddy-expert"
"#
        );
        std::fs::write(dir.join("pointer-plugin.toml"), manifest).unwrap();
        for (name, content) in files {
            std::fs::write(dir.join("agents").join(name), content).unwrap();
        }
        if let Some(settings) = settings_json {
            std::fs::write(dir.join("settings.json"), settings).unwrap();
        }
        dir
    }

    #[test]
    fn expert_single_file_agent_loads_without_frontmatter_id() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.solo-file";
        let dir = write_single_file_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[(
                "solo.md",
                "---\nname: 单人专家\ndescription: 单文件专家\nskills:\n  - demo-skill-a\n  - demo-skill-b\n---\n\nYou are solo.\n",
            )],
            None,
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);
        assert!(record.is_expert());

        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("solo"), "单文件专家应被识别为 lead");

        let agent = session_agents.get("solo").expect("solo agent loaded");
        let def = agent.def();
        assert_eq!(def.id, "solo");
        assert_eq!(def.name, "单人专家");
        assert_eq!(def.description, "单文件专家");
        assert_eq!(
            def.default_skill_ids,
            vec!["demo-skill-a".to_string(), "demo-skill-b".to_string()],
            "WorkBuddy skills 应映射到 defaultSkillIds"
        );
        assert_eq!(def.plugin_id.as_deref(), Some(plugin_id));
        // lead 基线：含 run_subagent / job / ask_user
        assert!(def.access_policy.allow_tools.contains(&"run_subagent".to_string()));
        assert!(def.access_policy.allow_tools.contains(&"job".to_string()));
        assert!(def.access_policy.allow_tools.contains(&"ask_user".to_string()));
        assert_eq!(def.access_policy.allow_tools, def.tool_names);
    }

    #[test]
    fn expert_single_file_team_uses_settings_json_lead() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.team-file";
        let dir = write_single_file_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[
                (
                    "lead.md",
                    "---\ndisplayName: 团队 lead\nprofession: 团队负责人\nskills:\n  - demo-skill-a\n---\n\nYou are lead.\n",
                ),
                (
                    "member.md",
                    "---\nname: member\ndescription: 团队成员\n---\n\nYou are member.\n",
                ),
            ],
            Some("{\"agent\":\"lead\"}"),
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("lead"), "settings.json .agent 应作为 lead");

        let lead_def = session_agents.get("lead").unwrap().def();
        assert_eq!(lead_def.name, "团队 lead", "displayName 应补 name");
        assert_eq!(lead_def.description, "团队负责人", "profession 应补 description");
        assert_eq!(lead_def.default_skill_ids, vec!["demo-skill-a".to_string()]);
        assert_eq!(lead_def.allow_agents, vec!["member".to_string()]);
        assert!(lead_def.access_policy.allow_tools.contains(&"run_subagent".to_string()));

        let member_def = session_agents.get("member").unwrap().def();
        assert!(!member_def.access_policy.allow_tools.contains(&"run_subagent".to_string()));
        assert!(!member_def.access_policy.allow_tools.contains(&"job".to_string()));
        assert!(!member_def.access_policy.allow_tools.contains(&"ask_user".to_string()));
        assert!(member_def.access_policy.allow_tools.contains(&"file_read".to_string()));
        assert_eq!(member_def.access_policy.allow_tools, member_def.tool_names);
    }

    /// 目录根下非 `.md` 文件与 `AGENT.md` 单文件不应被当成 agent 加载。
    #[test]
    fn expert_agents_root_ignores_non_md_and_agent_md_files() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.ignore-files";
        let dir = write_single_file_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[
                ("AGENT.md", "---\nname: 顶层\n---\n\nnope\n"),
                ("notes.txt", "not an agent\n"),
                (
                    "real.md",
                    "---\nname: 真专家\ndescription: 有效单文件\n---\n\nYou are real.\n",
                ),
            ],
            None,
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);
        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("real"));
        assert!(session_agents.get("real").is_some());
        assert_eq!(session_agents.list().len(), 1, "只应加载 real.md");
    }

    // ── 专家继承 base agent ────────────────────────────────────────────────

    /// 注册了内置 base agent（general / coder / explore / computer）的注册表。
    fn registry_with_builtins() -> AgentRegistry {
        let agents = AgentRegistry::new();
        crate::agents::register_builtin_agents(&agents);
        agents
    }

    const INHERIT_ARTIST_MD: &str = "---\nid: artist\nname: 三维造物师\ndescription: 3D 专家\nrole: worker\nbaseAgent: computer\ndefaultSkillIds:\n  - artist-kb\nui:\n  composerLabel: 三维造物师\n  avatar: avatars/expert.png\nallowAgents:\n  - helper\n---\n\nEXPERT_BODY\n";
    const INHERIT_HELPER_MD: &str = "---\nid: helper\nname: helper\ndescription: 助手\nrole: worker\n---\n\nHELPER_BODY\n";

    #[test]
    fn expert_inherits_base_agent_and_session_lead_is_base_id() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.base-inherit";
        let dir = write_single_file_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("artist.md", INHERIT_ARTIST_MD), ("helper.md", INHERIT_HELPER_MD)],
            Some("{\"agent\":\"artist\"}"),
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        let session_skills = SkillRegistry::new();
        let session_agents = registry_with_builtins();
        let base_computer_agent = session_agents.get("computer").expect("builtin computer");
        let base_computer = base_computer_agent.def();
        let base_body = base_computer_agent.raw_body();
        let base_comm = base_computer_agent.raw_communication();

        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("computer"), "会话 lead 应为 base id");

        // overlay：base id 下是「base + 专家层」lead 视图。
        let lead_view = session_agents.get("computer").expect("lead view under base id");
        let lead_def = lead_view.def();
        assert_eq!(lead_def.id, "computer");
        assert_eq!(lead_def.name, "三维造物师");
        assert_eq!(lead_def.description, "3D 专家");
        assert_eq!(lead_def.profile, crate::agents::AgentProfile::Computer);
        assert_eq!(lead_def.builtin, base_computer.builtin);
        assert_eq!(lead_def.plugin_id.as_deref(), Some(plugin_id));
        assert!(lead_def.base_agent_id.is_none());
        assert_eq!(lead_def.ui.composer_label.as_deref(), Some("三维造物师"));
        assert_eq!(lead_def.ui.avatar.as_deref(), Some("avatars/expert.png"));
        assert_eq!(
            lead_def.ui.show_computer_monitor_picker,
            base_computer.ui.show_computer_monitor_picker,
            "未显式设置的 UI 字段沿用 base"
        );
        assert_eq!(lead_def.access_policy.allow_tools, base_computer.access_policy.allow_tools);
        assert_eq!(lead_def.tool_names, base_computer.tool_names);
        assert_eq!(lead_def.skills_policy, base_computer.skills_policy);
        let mut expected_skills = base_computer.default_skill_ids.clone();
        expected_skills.push("artist-kb".to_string());
        expected_skills.sort();
        expected_skills.dedup();
        assert_eq!(lead_def.default_skill_ids, expected_skills);
        let mut expected_allow = base_computer.allow_agents.clone();
        expected_allow.push("helper".to_string());
        expected_allow.sort();
        expected_allow.dedup();
        assert_eq!(lead_def.allow_agents, expected_allow);

        // 提示词顺序：专家正文 → 桥接段 → base 正文 → 公共规则 → base communication。
        let prompt = lead_view.system_prompt();
        let pos = |needle: &str| {
            prompt
                .find(needle)
                .unwrap_or_else(|| panic!("missing `{needle}` in prompt"))
        };
        let public_head = crate::agents::communication_public_md()
            .lines()
            .next()
            .unwrap()
            .trim();
        assert!(prompt.contains(base_body.trim()));
        assert!(prompt.contains(base_comm.trim()));
        assert!(pos("EXPERT_BODY") < pos("Inherited base agent: `computer`"));
        assert!(pos("Inherited base agent: `computer`") < pos(base_body.trim()));
        assert!(pos(base_body.trim()) < pos(public_head));
        assert!(pos(public_head) < pos(base_comm.trim()));
        assert!(prompt.ends_with(base_comm.trim()), "无专家 communication 时以 base comm 结尾");

        // 专家自身 def 仍以专家 id 注册，并带上继承结果。
        let expert_def = session_agents.get("artist").expect("expert def").def();
        assert_eq!(expert_def.base_agent_id.as_deref(), Some("computer"));
        assert_eq!(expert_def.profile, crate::agents::AgentProfile::Computer);
        assert!(!expert_def.builtin);
        assert_eq!(expert_def.plugin_id.as_deref(), Some(plugin_id));
        assert_eq!(expert_def.access_policy.allow_tools, base_computer.access_policy.allow_tools);
        assert_eq!(expert_def.name, "三维造物师");
        // 成员（未声明 baseAgent）默认继承 general。
        let member_def = session_agents.get("helper").expect("member def").def();
        assert_eq!(member_def.base_agent_id.as_deref(), Some("general"));
        assert_eq!(member_def.profile, crate::agents::AgentProfile::General);
    }

    #[test]
    fn expert_global_activation_keeps_builtin_base_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.base-inherit-global";
        let dir = write_single_file_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("artist.md", INHERIT_ARTIST_MD)],
            None,
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        let (tools, skills, agents, extensions, hook_registry) = build_registries();
        crate::agents::register_builtin_agents(&agents);
        let base_computer = agents.get("computer").unwrap().def();
        activate_plugin(
            &tools,
            &skills,
            &agents,
            &extensions,
            &hook_registry,
            &record,
            &env_handle,
        )
        .unwrap();

        // 全局激活绝不写 base id：内置 computer 原样保留。
        let computer = agents.get("computer").expect("builtin computer");
        assert_eq!(computer.def().name, base_computer.name);
        assert_eq!(computer.def().builtin, base_computer.builtin);
        assert!(computer.def().base_agent_id.is_none());
        assert_eq!(computer.def().plugin_id, None);
        assert!(!computer.system_prompt().contains("EXPERT_BODY"));

        // 专家 def 自身带 base_agent_id 且 profile 已继承。
        let expert = agents.get("artist").expect("expert def").def();
        assert_eq!(expert.base_agent_id.as_deref(), Some("computer"));
        assert_eq!(expert.profile, crate::agents::AgentProfile::Computer);
        assert_eq!(expert.ui.composer_label.as_deref(), Some("三维造物师"));
        assert_eq!(expert.plugin_id.as_deref(), Some(plugin_id));
    }

    #[test]
    fn expert_missing_or_disabled_base_falls_back_to_old_behavior() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.base-missing";
        let dir = write_single_file_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[("artist.md", INHERIT_ARTIST_MD)],
            None,
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        // base 不存在（空注册表）→ 不继承，lead 仍是专家 id，仍套专家 lead 基线。
        let session_skills = SkillRegistry::new();
        let session_agents = AgentRegistry::new();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("artist"));
        let def = session_agents.get("artist").unwrap().def();
        assert_eq!(def.base_agent_id.as_deref(), Some("computer"), "声明值保留");
        assert_eq!(
            def.profile,
            crate::agents::AgentProfile::Custom("external".into())
        );
        assert!(def.access_policy.allow_tools.contains(&"run_subagent".to_string()));
        assert!(session_agents.get("computer").is_none(), "不注册 base id");
        assert!(!session_agents
            .get("artist")
            .unwrap()
            .system_prompt()
            .contains("Inherited base agent"));

        // base 被禁用 → 同样回退旧行为。
        let session_skills = SkillRegistry::new();
        let session_agents = registry_with_builtins();
        let mut disabled = session_agents.get("computer").unwrap().def();
        disabled.enabled = false;
        let disabled_body = session_agents.get("computer").unwrap().raw_body();
        let disabled_comm = session_agents.get("computer").unwrap().raw_communication();
        session_agents.register(crate::agents::BaseAgent {
            def: disabled,
            system_prompt: String::new(),
            body: disabled_body,
            communication: disabled_comm,
        });
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("artist"), "base 禁用 → 回退专家 id");
        let def = session_agents.get("artist").unwrap().def();
        assert_eq!(
            def.profile,
            crate::agents::AgentProfile::Custom("external".into())
        );
    }

    #[test]
    fn expert_unknown_base_agent_falls_back_to_general() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let session =
            crate::env::SessionEnv::open_roots("plugin-activation-test", &base, &base, &base)
                .expect("session");
        let env_handle = session.environment();
        let _env = crate::env::EnvironmentGuard::enter(session);
        let plugin_id = "com.example.base-unknown";
        let dir = write_single_file_expert_plugin(
            &base.join("plugins"),
            plugin_id,
            &[(
                "solo.md",
                "---\nid: solo\nname: 单人专家\ndescription: 描述\nrole: worker\nbaseAgent: explore\n---\n\nSOLO_BODY\n",
            )],
            None,
        );
        let reg = PluginRegistry::with_auth_path(base.join("auth.json"));
        let record = scan_expert_record(&reg, &dir, plugin_id);

        let session_skills = SkillRegistry::new();
        let session_agents = registry_with_builtins();
        let lead = activate_plugin_catalog(&session_skills, &session_agents, &record, &env_handle)
            .unwrap();
        assert_eq!(lead.as_deref(), Some("general"), "非法 baseAgent 回落 general");
        let lead_def = session_agents.get("general").unwrap().def();
        assert_eq!(lead_def.name, "单人专家");
        assert_eq!(lead_def.profile, crate::agents::AgentProfile::General);
        assert_eq!(
            session_agents.get("solo").unwrap().def().base_agent_id.as_deref(),
            Some("general")
        );
    }
}
