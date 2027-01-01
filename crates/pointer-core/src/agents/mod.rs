use crate::models::{AgentSkillState, ComputerDelegation, SkillToggle};
use crate::skills::SkillRegistry;
use crate::tools::ToolRegistry;
use anyhow::{anyhow, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Computer agent: `state` / `input` / `vision` / `tier`, tools, prompts (`AGENT.md` + `prompts/*`).
pub mod computer;

/// Coder agent: embedded policy (`AGENT.md`); tools used only by the coder lead (e.g. `read_lints`).
pub mod coder;

/// Read-only explore sub-agent for delegated breadth reconnaissance.
pub mod explore;

pub mod agent_ui;
pub use agent_ui::{
    agent_display_label, agent_display_label_for, resolve_agent_ui, resolve_agent_ui_for,
    AgentUiConfig, ResolvedAgentUi,
};

/// Lead system-prompt override (`default` / `minimal` profile) for headless runs.
pub mod prompt_profile;
pub use prompt_profile::{LeadPromptOverride, PromptProfile, MINIMAL_SYSTEM_PROMPT};

pub mod store;
pub use store::AgentRegistryStore;

pub const DEFAULT_AGENT_ID: &str = "general";
/// Default worker used as the lead when `leadAgentId` is unset.
pub const DEFAULT_LEAD_AGENT_ID: &str = "general";
/// Base agents an expert (`baseAgent` frontmatter) may inherit from.
///
/// `explore` is a read-only sub-agent and can never be a lead, so it is not allowed.
pub const ALLOWED_BASE_AGENT_IDS: &[&str] = &["general", "coder", "computer"];
const AGENTS_DIR: &str = "agents";
const AGENT_MANIFEST: &str = "AGENT.md";
const AGENT_COMMUNICATION: &str = "COMMUNICATION.md";
/// Legacy per-request block; if present, merged into `COMMUNICATION.md` content at load (placeholders expanded each request).
const AGENT_SESSION_INJECT: &str = "SESSION_INJECT.md";

/// Model-facing shared rules: host context, skills, **`thoughts`** meaning, and final-reply discipline (English).
const COMMUNICATION_PUBLIC: &str = include_str!("_shared/COMMUNICATION_PUBLIC.md");
/// Authoritative rules for assistant `MEDIA:` delivery (App, IM, final-reply tools, terminal output).
const MEDIA_DELIVERY: &str = include_str!("_shared/MEDIA_DELIVERY.md");
/// Chart.js fence guidance for numeric replies (assembled separately from agent bodies).
const CHARTS: &str = include_str!("_shared/CHARTS.md");
/// Mermaid diagram fence guidance (assembled separately from agent bodies).
const MERMAID_DIAGRAMS: &str = include_str!("_shared/MERMAID_DIAGRAMS.md");
/// SVG diagram fence guidance (assembled separately from agent bodies).
const SVG_DIAGRAMS: &str = include_str!("_shared/SVG_DIAGRAMS.md");
/// HTML table fence guidance for fixed column widths (assembled separately).
const HTML_TABLES: &str = include_str!("_shared/HTML_TABLES.md");
const COMPUTER_COMMUNICATION_PRIMARY: &str = include_str!("computer/prompts/communication.md");
const COMPUTER_UI_DISABLED_CONTROLS: &str =
    include_str!("computer/prompts/ui_disabled_controls.md");
const COMPUTER_OS_PROMPT_MACOS: &str = include_str!("computer/prompts/os/macos.md");
const COMPUTER_OS_PROMPT_WINDOWS: &str = include_str!("computer/prompts/os/windows.md");
const COMPUTER_OS_PROMPT_LINUX: &str = include_str!("computer/prompts/os/linux.md");
const COMPUTER_VERIFY_CORE: &str = include_str!("computer/prompts/modules/verify/core.md");
const COMPUTER_VERIFY_POINTER_CLICK: &str =
    include_str!("computer/prompts/modules/verify/pointer_click.md");
const COMPUTER_VERIFY_POINTER_HOVER: &str =
    include_str!("computer/prompts/modules/verify/pointer_hover.md");
const COMPUTER_VERIFY_SCROLL: &str = include_str!("computer/prompts/modules/verify/scroll.md");
const COMPUTER_VERIFY_DRAG: &str = include_str!("computer/prompts/modules/verify/drag.md");
const COMPUTER_VERIFY_INPUT: &str = include_str!("computer/prompts/modules/verify/input.md");
const COMPUTER_VERIFY_MODIFIED_CLICK: &str =
    include_str!("computer/prompts/modules/verify/modified_click.md");
const COMPUTER_VERIFY_HOTKEY: &str = include_str!("computer/prompts/modules/verify/hotkey.md");
const COMPUTER_VERIFY_WAIT: &str = include_str!("computer/prompts/modules/verify/wait.md");
const COMPUTER_VERIFY_CLIPBOARD: &str =
    include_str!("computer/prompts/modules/verify/clipboard.md");
const COMPUTER_VERIFY_APP_ACCESS: &str =
    include_str!("computer/prompts/modules/verify/app_access.md");
const COMPUTER_VERIFY_GENERIC: &str = include_str!("computer/prompts/modules/verify/generic.md");

/// Injected on **every** main-LLM and sub-agent round (see `chat_service`).
pub fn communication_public_md() -> &'static str {
    COMMUNICATION_PUBLIC.trim()
}

/// Authoritative assistant media delivery rules (injected on every main/sub-agent round).
pub fn media_delivery_md() -> &'static str {
    MEDIA_DELIVERY.trim()
}

pub fn rendered_media_delivery_inject() -> Option<String> {
    let md = media_delivery_md();
    (!md.is_empty()).then(|| md.to_string())
}

/// Chart.js reply fence rules (injected on every main/sub-agent round).
pub fn charts_md() -> &'static str {
    CHARTS.trim()
}

pub fn rendered_charts_inject() -> Option<String> {
    let md = charts_md();
    (!md.is_empty()).then(|| md.to_string())
}

/// Mermaid diagram reply fence rules (injected on every main/sub-agent round).
pub fn mermaid_diagrams_md() -> &'static str {
    MERMAID_DIAGRAMS.trim()
}

pub fn rendered_mermaid_diagrams_inject() -> Option<String> {
    let md = mermaid_diagrams_md();
    (!md.is_empty()).then(|| md.to_string())
}

/// SVG diagram reply fence rules (injected on every main/sub-agent round).
pub fn svg_diagrams_md() -> &'static str {
    SVG_DIAGRAMS.trim()
}

pub fn rendered_svg_diagrams_inject() -> Option<String> {
    let md = svg_diagrams_md();
    (!md.is_empty()).then(|| md.to_string())
}

/// HTML table fence rules (injected on every main/sub-agent round).
pub fn html_tables_md() -> &'static str {
    HTML_TABLES.trim()
}

pub fn rendered_html_tables_inject() -> Option<String> {
    let md = html_tables_md();
    (!md.is_empty()).then(|| md.to_string())
}

/// Join model-facing prompt slices with `\n\n---\n\n` between non-empty sections.
pub(crate) fn join_agent_prompt_sections(sections: &[&str]) -> String {
    let mut parts = Vec::new();
    for section in sections {
        let trimmed = section.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    parts.join("\n\n---\n\n")
}

/// Resolve an expert's declared `baseAgent` to the base agent id it inherits.
///
/// Missing / blank → [`DEFAULT_AGENT_ID`]; a value outside
/// [`ALLOWED_BASE_AGENT_IDS`] warns and falls back to [`DEFAULT_AGENT_ID`].
pub fn resolve_expert_base_agent_id(declared: Option<&str>) -> String {
    let Some(raw) = declared.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_AGENT_ID.to_string();
    };
    if ALLOWED_BASE_AGENT_IDS.contains(&raw) {
        raw.to_string()
    } else {
        log::warn!(
            "agent baseAgent `{raw}` is not one of {ALLOWED_BASE_AGENT_IDS:?}; falling back to `{DEFAULT_AGENT_ID}`"
        );
        DEFAULT_AGENT_ID.to_string()
    }
}

struct BuiltinAgentBundle {
    id: &'static str,
    manifest: &'static str,
    communication: &'static str,
}

const BUILTIN_AGENT_BUNDLES: &[BuiltinAgentBundle] = &[
    BuiltinAgentBundle {
        id: "general",
        manifest: include_str!("general/AGENT.md"),
        communication: include_str!("general/COMMUNICATION.md"),
    },
    BuiltinAgentBundle {
        id: "coder",
        manifest: include_str!("coder/AGENT.md"),
        communication: include_str!("coder/COMMUNICATION.md"),
    },
    BuiltinAgentBundle {
        id: "explore",
        manifest: include_str!("explore/AGENT.md"),
        communication: include_str!("explore/COMMUNICATION.md"),
    },
    BuiltinAgentBundle {
        id: "computer",
        manifest: include_str!("computer/AGENT.md"),
        communication: "",
    },
];

/// benchmark only — bakes the **host** OS. Production must use
/// `push_computer_os_to_cacheable` (per-session execution environment).
fn computer_os_prompt_md_for_platform() -> &'static str {
    computer_os_prompt_md_for_os(crate::env::host_os_label())
}

/// 被控制的那块桌面是什么 OS，就用那份 prompt。
///
/// local 档位控制宿主桌面 → 宿主那份；Docker / envd 档位控制容器 / 远端桌面
/// （`control/sandbox.rs` 用 `xdotool` 在容器里操作）→ guest 那份。
pub fn computer_os_prompt_md_for_env(env: Option<&dyn crate::env::Environment>) -> &'static str {
    computer_os_prompt_md_for_os(&crate::env_prompt::execution_os_label(env))
}

fn computer_os_prompt_md_for_os(os: &str) -> &'static str {
    match os {
        "macOS" => COMPUTER_OS_PROMPT_MACOS,
        "Windows" => COMPUTER_OS_PROMPT_WINDOWS,
        _ => COMPUTER_OS_PROMPT_LINUX,
    }
}

/// 注册用：只含平台无关段。
///
/// OS 段以前在注册时按宿主烘焙进 `AgentDef.system_prompt`，于是沙箱档位里
/// 「控制容器桌面」的 computer 拿着宿主的窗口 / 快捷键说明。现在 OS 段改到拼
/// prompt 时按会话执行环境追加（`chat_service::prompts::push_computer_os_to_cacheable`）。
fn builtin_computer_communication() -> String {
    computer_communication_core()
}

/// 平台无关段：communication + UI 禁用控件。
pub fn computer_communication_core() -> String {
    let mut parts: Vec<&str> = Vec::new();
    push_trimmed(&mut parts, COMPUTER_COMMUNICATION_PRIMARY);
    push_trimmed(&mut parts, COMPUTER_UI_DISABLED_CONTROLS);
    parts.join("\n\n---\n\n")
}

/// Merged communication + host OS slice for the computer agent.
///
/// benchmark 入口（`computer_agent_role_prompt` / `computer_agent_system_prompt`）
/// 用它保持输出与改动前等价：内部按宿主 OS 拼一次。
pub fn computer_communication() -> String {
    let mut parts = vec![computer_communication_core()];
    let os_md = computer_os_prompt_md_for_platform().trim();
    if !os_md.is_empty() {
        parts.push(os_md.to_string());
    }
    parts.join("\n\n---\n\n")
}

/// `AGENT.md` body — per-turn flow plus the tool-call field rules.
///
/// Single source for the computer agent's role prompt, same as general / coder /
/// explore. Previously this returned `prompts/tiers/primary/loop.md`, which held
/// only the per-turn flow; the field rules lived in `AGENT.md` and were never
/// injected on the lead path.
pub fn computer_agent_body() -> String {
    parse_agent_md(include_str!("computer/AGENT.md"))
        .map(|m| m.body.trim().to_string())
        .unwrap_or_default()
}

/// benchmark only — bakes the host OS; production must use
/// `push_computer_os_to_cacheable`.
///
/// The computer agent's role prompt, assembled exactly the way production does.
///
/// Benchmarks used to hand-build this by pushing `COMMUNICATION_PUBLIC`, then
/// `AGENT.md`, then `COMMUNICATION.md` into a `Vec<String>`. When the production
/// order changed to identity → shared rules → procedures, the harness kept the
/// old one, so the benchmark was measuring a prompt no user ever ran.
#[doc(hidden)]
pub fn computer_agent_role_prompt() -> String {
    compose_system_prompt(
        &computer_agent_body(),
        communication_public_md(),
        &computer_communication(),
    )
}

/// benchmark only — bakes the host OS; production must use
/// `push_computer_os_to_cacheable`.
///
/// The computer agent's full `system_prompts[0]`, `Active agent:` header included.
///
/// Production builds that slot with `agent_prompt()`, which prepends the identity
/// block (`id` / `name` / `role` / `profile` / `description`) to the role prompt.
/// A benchmark that assembles the role prompt alone measures a prompt the model
/// never sees.
#[doc(hidden)]
pub fn computer_agent_system_prompt() -> String {
    let raw = include_str!("computer/AGENT.md");
    let comm = computer_communication();
    match load_builtin_agent("computer", raw, &comm) {
        // `system_prompt` is `compose_system_prompt(body, public, communication)`.
        // Passing `None` here would fall back to `You are computer-use. <desc>`
        // and silently drop the whole role prompt.
        Ok(agent) => agent_prompt(&agent.def, Some(agent.system_prompt)),
        Err(_) => computer_agent_role_prompt(),
    }
}

/// Verify module prompt for an operation family (host post-execute pipeline).
pub fn computer_verify_prompt(family: computer::pipeline::operation::OperationFamily) -> String {
    let family_md = match family {
        computer::pipeline::operation::OperationFamily::PointerClick => {
            COMPUTER_VERIFY_POINTER_CLICK
        }
        computer::pipeline::operation::OperationFamily::PointerHover => {
            COMPUTER_VERIFY_POINTER_HOVER
        }
        computer::pipeline::operation::OperationFamily::Scroll => COMPUTER_VERIFY_SCROLL,
        computer::pipeline::operation::OperationFamily::Drag => COMPUTER_VERIFY_DRAG,
        computer::pipeline::operation::OperationFamily::Input => COMPUTER_VERIFY_INPUT,
        computer::pipeline::operation::OperationFamily::ModifiedClick => {
            COMPUTER_VERIFY_MODIFIED_CLICK
        }
        computer::pipeline::operation::OperationFamily::Hotkey => COMPUTER_VERIFY_HOTKEY,
        computer::pipeline::operation::OperationFamily::Wait => COMPUTER_VERIFY_WAIT,
        computer::pipeline::operation::OperationFamily::Clipboard => COMPUTER_VERIFY_CLIPBOARD,
        computer::pipeline::operation::OperationFamily::AppAccess => COMPUTER_VERIFY_APP_ACCESS,
        _ => COMPUTER_VERIFY_GENERIC,
    };
    join_agent_prompt_sections(&[COMPUTER_VERIFY_CORE, family_md])
}

fn push_trimmed(parts: &mut Vec<&str>, s: &'static str) {
    let t = s.trim();
    if !t.is_empty() {
        parts.push(t);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentProfile {
    General,
    Planner,
    Coder,
    Writer,
    Analyst,
    ToolUser,
    Computer,
    Explore,
    Custom(String),
}

thread_local! {
    static FILE_TOOL_LEAD_PROFILE: RefCell<Option<AgentProfile>> = const { RefCell::new(None) };
}

/// Thread-local lead profile for synchronous `file` tool handlers (set around `ToolRegistry::invoke`).
pub struct FileToolLeadProfileGuard {
    previous: Option<AgentProfile>,
}

impl FileToolLeadProfileGuard {
    pub fn enter(profile: AgentProfile) -> Self {
        let previous = FILE_TOOL_LEAD_PROFILE.with(|c| {
            let mut g = c.borrow_mut();
            (*g).replace(profile)
        });
        Self { previous }
    }
}

impl Drop for FileToolLeadProfileGuard {
    fn drop(&mut self) {
        FILE_TOOL_LEAD_PROFILE.with(|c| {
            *c.borrow_mut() = self.previous.take();
        });
    }
}

/// Current lead agent profile for the `file` tool on this thread, if any.
pub fn current_file_tool_lead_profile() -> Option<AgentProfile> {
    FILE_TOOL_LEAD_PROFILE.with(|c| c.borrow().clone())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AccessPolicy {
    #[serde(default, rename = "allowTools")]
    pub allow_tools: Vec<String>,
    #[serde(default, rename = "denyTools")]
    pub deny_tools: Vec<String>,
    /// Legacy field; ignored at runtime. Skill boundary is defaultSkillIds + override.
    #[serde(default, rename = "allowSkills")]
    pub allow_skills: Vec<String>,
    /// Legacy field; ignored at runtime. Skill boundary is defaultSkillIds + override.
    #[serde(default, rename = "denySkills")]
    pub deny_skills: Vec<String>,
}

/// How an agent resolves its skill set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[derive(Default)]
pub enum SkillsPolicy {
    /// Agent does not load any skills.
    #[serde(rename = "disabled")]
    #[default]
    Disabled,
    /// Agent only uses its `default_skill_ids` — user/conv cannot add.
    #[serde(rename = "defaultsOnly")]
    DefaultsOnly,
    /// Agent lets user configure skills (via `agentSkillState`); falls back to defaults.
    #[serde(rename = "userConfigurable")]
    UserConfigurable,
    /// Sub-agent inherits its parent's resolved skill list.
    #[serde(rename = "inheritsFromParent")]
    InheritsFromParent,
}


fn is_default_skills_policy(p: &SkillsPolicy) -> bool {
    *p == SkillsPolicy::Disabled
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDef {
    pub id: String,
    pub name: String,
    pub description: String,
    pub role: String,
    pub profile: AgentProfile,
    #[serde(default, rename = "defaultSkillIds")]
    pub default_skill_ids: Vec<String>,
    /// Rules for how this agent resolves its skills.
    #[serde(default, skip_serializing_if = "is_default_skills_policy")]
    pub skills_policy: SkillsPolicy,
    #[serde(default, rename = "accessPolicy")]
    pub access_policy: AccessPolicy,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default, rename = "toolNames")]
    pub tool_names: Vec<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default, rename = "resourceFiles")]
    pub resource_files: Vec<String>,
    /// Worker ids this lead may pass to `run_subagent`; metadata for these ids is injected at runtime.
    #[serde(default, rename = "allowAgents")]
    pub allow_agents: Vec<String>,
    /// Agent-specific configuration key-value pairs.
    #[serde(default)]
    pub config: HashMap<String, String>,
    /// Optional chat UI visibility overrides.
    #[serde(default)]
    pub ui: AgentUiConfig,
    /// Plugin provenance: set when the agent is provided by a plugin (P1).
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "pluginId")]
    pub plugin_id: Option<String>,
    /// Base agent an expert inherits from (set at activation; `None` for base agents
    /// and for experts whose base could not be resolved).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "baseAgentId"
    )]
    pub base_agent_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AgentPlan {
    pub lead_agent_id: String,
    pub lead_agent_name: String,
    pub system_prompts: Vec<String>,
    pub active_def: AgentDef,
    pub active_system_prompt: String,
    pub resolved_skill_ids: Vec<String>,
    pub resolved_skill_prompts: Vec<String>,
    pub allowed_tool_names: Vec<String>,
    /// Sorted, deduped worker ids from the lead agent manifest `allowAgents`.
    pub allow_agents: Vec<String>,
    /// Lead system-prompt layer set. `Default` unless a headless caller applies
    /// a [`LeadPromptOverride`]; `Minimal` drops the desktop scaffolding layers.
    pub prompt_profile: PromptProfile,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTask {
    pub id: String,
    #[serde(rename = "agentId")]
    pub agent_id: String,
    #[serde(default)]
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub context: String,
    #[serde(default, rename = "dependsOn")]
    pub depends_on: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRunResult {
    #[serde(rename = "taskId")]
    pub task_id: String,
    #[serde(rename = "agentId")]
    pub agent_id: String,
    #[serde(rename = "agentName")]
    pub agent_name: String,
    pub content: String,
    /// Unused for the parent `run_subagent` tool result (handoff is `content` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(
        default,
        rename = "agentInstanceId",
        skip_serializing_if = "String::is_empty"
    )]
    pub agent_instance_id: String,
}

#[derive(Debug, Clone)]
pub struct BaseAgent {
    pub def: AgentDef,
    pub system_prompt: String,
    /// Raw `AGENT.md` body (before public/communication composition).
    /// Kept so an expert can inherit its base agent's prompt at activation.
    pub body: String,
    /// Raw per-agent `COMMUNICATION.md` (before shared rules are prepended).
    pub communication: String,
}

#[derive(Debug, Deserialize)]
struct AgentManifest {
    id: String,
    name: String,
    description: String,
    #[serde(default = "default_worker_role")]
    role: String,
    #[serde(default)]
    profile: Option<AgentProfile>,
    #[serde(default, rename = "defaultSkillIds")]
    default_skill_ids: Vec<String>,
    #[serde(default, rename = "skillsPolicy")]
    skills_policy: SkillsPolicy,
    #[serde(default, rename = "accessPolicy")]
    access_policy: AccessPolicy,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default, rename = "toolNames")]
    tool_names: Vec<String>,
    #[serde(default, rename = "allowAgents")]
    allow_agents: Vec<String>,
    #[serde(default)]
    config: HashMap<String, String>,
    #[serde(default)]
    ui: AgentUiConfig,
    /// Base agent this agent inherits from (`general` / `coder` / `computer`).
    #[serde(default, rename = "baseAgent")]
    base_agent: Option<String>,
    #[serde(skip)]
    body: String,
}

pub trait AgentExecutor: Send + Sync {
    fn def(&self) -> AgentDef;
    fn system_prompt(&self) -> String;

    /// Raw `AGENT.md` body before composition; empty for non-[`BaseAgent`] executors.
    fn raw_body(&self) -> String {
        String::new()
    }

    /// Raw per-agent `COMMUNICATION.md` before composition; empty for non-[`BaseAgent`] executors.
    fn raw_communication(&self) -> String {
        String::new()
    }

    fn profile(&self) -> AgentProfile {
        self.def().profile
    }

    fn access_policy(&self) -> AccessPolicy {
        self.def().access_policy
    }
}

impl AgentExecutor for BaseAgent {
    fn def(&self) -> AgentDef {
        self.def.clone()
    }

    fn system_prompt(&self) -> String {
        self.system_prompt.clone()
    }

    fn raw_body(&self) -> String {
        self.body.clone()
    }

    fn raw_communication(&self) -> String {
        self.communication.clone()
    }
}

/// Placeholders expanded on each LLM request (e.g. in `COMMUNICATION.md` after merge with legacy `SESSION_INJECT.md`).
pub struct SessionInjectVars<'a> {
    pub workspace_root: &'a str,
}

/// `{{workspace_root}}` 取不到值时写进提示词的措辞。
///
/// 不能留空：模板把它放在代码段里（`(path inside this session): ``），空值渲染出来
/// 像个 bug，模型也不知道该不该信这个会话坐标。这里说清「未绑定」，并给出自检办法。
pub const UNBOUND_WORKSPACE_ROOT_NOTE: &str =
    "未绑定：本回合没有可用的会话工作区，动手前先用 terminal 的 pwd 确认";

pub fn expand_agent_prompt_placeholders(template: &str, vars: &SessionInjectVars<'_>) -> String {
    let workspace_root = vars.workspace_root.trim();
    let value = if workspace_root.is_empty() {
        UNBOUND_WORKSPACE_ROOT_NOTE
    } else {
        workspace_root
    };
    template.replace("{{workspace_root}}", value)
}

/// Per-round **system inject**: shared [`COMMUNICATION_PUBLIC.md`] (native tool calling,
/// web citations, skills, language, and cross-profile rules).
/// Per-agent `COMMUNICATION.md` is merged after and expanded via [`expand_agent_prompt_placeholders`].
pub fn rendered_communication_public_inject() -> Option<String> {
    let pub_ = communication_public_md().trim();
    (!pub_.is_empty()).then(|| pub_.to_string())
}

#[derive(Default)]
pub struct AgentRegistry {
    inner: RwLock<HashMap<String, Arc<dyn AgentExecutor>>>,
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<A>(&self, agent: A)
    where
        A: AgentExecutor + 'static,
    {
        self.inner
            .write()
            .insert(agent.def().id.clone(), Arc::new(agent));
    }

    /// 复制一份注册表快照（共享同一批 executor）。
    ///
    /// 会话级召唤（专家插件 agent）加载到副本里，不动用户的基表。
    pub fn fork(&self) -> AgentRegistry {
        let g = self.inner.read();
        AgentRegistry {
            inner: RwLock::new(g.clone()),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn AgentExecutor>> {
        self.inner.read().get(id.trim()).cloned()
    }

    pub fn list(&self) -> Vec<AgentDef> {
        let mut agents: Vec<_> = self.inner.read().values().map(|a| a.def()).collect();
        agents.sort_by(|a, b| a.name.cmp(&b.name));
        agents
    }

    pub fn enabled_workers(&self) -> Vec<AgentDef> {
        self.list()
            .into_iter()
            .filter(|a| a.enabled && a.role == "worker")
            .collect()
    }

    /// Rescan external agent dirs for the bound user.
    ///
    /// Builtins and plugin-provided agents are preserved. Without a bound env,
    /// skip so boot-time reloads do not clear another user's catalog.
    pub fn reload_external(&self, env: Option<&dyn crate::env::Environment>) -> Result<usize> {
        if env.is_none() {
            let kept = self
                .inner
                .read()
                .values()
                .filter(|a| !a.def().builtin && a.def().plugin_id.is_none())
                .count();
            log::info!(
                "agent_registry: reload_external skipped (no bound user env); keeping {kept} external agent(s)"
            );
            return Ok(kept);
        }
        let agents = load_external_agents(env.expect("checked above"))?;
        let count = agents.len();
        {
            let mut g = self.inner.write();
            g.retain(|_, a| a.def().builtin || a.def().plugin_id.is_some());
        }
        for agent in agents {
            self.register(agent);
        }
        log::info!("agent_registry: reload_external loaded {count} external agent(s)");
        Ok(count)
    }

    /// Remove an agent by exact id. Returns whether it was present.
    pub fn unregister(&self, id: &str) -> bool {
        self.inner.write().remove(id.trim()).is_some()
    }

    /// Remove every agent provided by a plugin (plugin disable/uninstall lifecycle).
    /// Returns the number of removed agents.
    pub fn unregister_by_plugin(&self, plugin_id: &str) -> usize {
        let mut g = self.inner.write();
        let ids: Vec<String> = g
            .values()
            .filter(|a| a.def().plugin_id.as_deref() == Some(plugin_id))
            .map(|a| a.def().id.clone())
            .collect();
        let n = ids.len();
        for id in ids {
            g.remove(&id);
        }
        n
    }
}

pub struct AgentOrchestrator;

/// Normalize lead manifest `allowAgents`: trim, sort, dedup.
pub fn normalize_allow_agents(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = raw
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Drop `computer` from a declared allow-list when desktop delegation is off.
///
/// Order is preserved: `validate_run_subagent_target` binary-searches the list,
/// so this must never reorder or dedupe — only remove.
pub fn effective_allow_agents(declared: &[String], mode: ComputerDelegation) -> Vec<String> {
    if mode == ComputerDelegation::Off {
        declared
            .iter()
            .filter(|id| id.as_str() != "computer")
            .cloned()
            .collect()
    } else {
        declared.to_vec()
    }
}

/// Desktop-delegation rules, shared verbatim by every lead that can reach `computer`.
///
/// The text lives in `computer_delegation/*.md` — prompts belong in markdown, not
/// in Rust literals. Only the consent paragraph differs per tier; the "when to
/// delegate" rules are identical, so a tier switch can never silently widen
/// *what* gets delegated.
///
/// - `shared-head.md` — when to delegate, browser-skill-first, manual-step offer
/// - `consent-confirm.md` / `consent-auto.md` — the one paragraph that differs
/// - `shared-tail.md` — dispatch after the decision, fallback on decline
const COMPUTER_DELEGATION_HEAD: &str = include_str!("computer_delegation/shared-head.md");
const COMPUTER_DELEGATION_TAIL: &str = include_str!("computer_delegation/shared-tail.md");
const COMPUTER_CONSENT_CONFIRM: &str = include_str!("computer_delegation/consent-confirm.md");
const COMPUTER_CONSENT_AUTO: &str = include_str!("computer_delegation/consent-auto.md");

/// Desktop-delegation block for the current tier.
///
/// `Off` returns `None`: nothing is injected, and `effective_allow_agents` has
/// already removed `computer` from the list — the model never learns it exists.
pub fn computer_delegation_block(mode: ComputerDelegation) -> Option<String> {
    let consent = match mode {
        ComputerDelegation::Off => return None,
        ComputerDelegation::Confirm => COMPUTER_CONSENT_CONFIRM,
        ComputerDelegation::Auto => COMPUTER_CONSENT_AUTO,
    };
    Some(format!(
        "{}\n\n{}\n\n{}",
        COMPUTER_DELEGATION_HEAD.trim_end(),
        consent.trim_end(),
        COMPUTER_DELEGATION_TAIL.trim_end()
    ))
}

/// Optional system block: worker metadata for lead manifest `allowAgents` (used with `run_subagent`).
pub fn delegatable_sub_agents_system_block(
    registry: &AgentRegistry,
    allow_ids: &[String],
) -> Option<String> {
    let ids: Vec<&str> = allow_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if ids.is_empty() {
        return None;
    }
    let mut lines = vec![
        "Delegatable sub-agents (tool: run_subagent). Only call ids listed here. Metadata only — not full agent prompts."
            .to_string(),
    ];
    for id in ids {
        let Some(exec) = registry.get(id) else {
            lines.push(format!(
                "- id: {id} (unknown or disabled; tool calls will fail)"
            ));
            continue;
        };
        let d = exec.def();
        if !d.enabled {
            lines.push(format!(
                "- id: {} (not a delegatable worker; tool calls will fail)",
                d.id
            ));
            continue;
        }
        lines.push(format!(
            "- id: {}\n  name: {}\n  role: {}\n  profile: {:?}\n  description: {}",
            d.id, d.name, d.role, d.profile, d.description
        ));
    }
    Some(lines.join("\n\n"))
}

impl AgentOrchestrator {
    pub fn build_plan(
        agents: &AgentRegistry,
        skills: &SkillRegistry,
        env: &dyn crate::env::Environment,
        tools: &ToolRegistry,
        enabled_skill_ids: &[String],
        agent_skill_state: &AgentSkillState,
        lead_worker_id: Option<&str>,
        computer_delegation: ComputerDelegation,
    ) -> AgentPlan {
        Self::build_plan_with_explicit(
            agents,
            skills,
            env,
            tools,
            enabled_skill_ids,
            agent_skill_state,
            lead_worker_id,
            computer_delegation,
            &[],
        )
    }

    /// 与 [`Self::build_plan`] 相同，另接受本轮**显式引用**的技能 id（chip / `/技能`）。
    ///
    /// 显式技能只把 `tool_names` 并入本回合可用工具：不进技能索引（`system_prompts`）、
    /// 不进 `resolved_skill_ids`。正文由调用方以 `<skill>` 块注入用户消息。
    #[allow(clippy::too_many_arguments)]
    pub fn build_plan_with_explicit(
        agents: &AgentRegistry,
        skills: &SkillRegistry,
        env: &dyn crate::env::Environment,
        tools: &ToolRegistry,
        enabled_skill_ids: &[String],
        agent_skill_state: &AgentSkillState,
        lead_worker_id: Option<&str>,
        computer_delegation: ComputerDelegation,
        explicit_skill_ids: &[String],
    ) -> AgentPlan {
        let default_agent = agents.get(DEFAULT_LEAD_AGENT_ID).or_else(|| {
            agents.get(DEFAULT_AGENT_ID).or_else(|| {
                agents
                    .enabled_workers()
                    .into_iter()
                    .next()
                    .map(static_agent)
            })
        });

        let mut agent = default_agent
            .as_ref()
            .map(|a| a.def())
            .unwrap_or_else(default_agent_def);
        if let Some(raw) = lead_worker_id {
            let tid = raw.trim();
            if !tid.is_empty() {
                if let Some(exec) = agents.get(tid) {
                    let d = exec.def();
                    if d.role == "worker" && d.enabled {
                        agent = d;
                    }
                }
            }
        }
        let default_enabled_ids = skills.default_enabled_ids();
        let session_skill_ids = resolve_skill_ids(
            &agent,
            enabled_skill_ids,
            agent_skill_state,
            &default_enabled_ids,
        );
        let session_skill_ids = skills.canonicalize_ids(session_skill_ids);
        let (skill_prompts, mut session_tools, _missing_skills) =
            skills.progressive_context(env, &session_skill_ids);
        // 显式引用的技能：只并入工具，不进技能索引、不进 resolved_skill_ids。
        for id in explicit_skill_ids {
            let Some(resolved) = skills.resolve_id(id) else {
                log::warn!("explicit skill: 注册表里没有 id={id}，忽略");
                continue;
            };
            if let Some(skill) = skills.get(&resolved) {
                for t in &skill.tool_names {
                    if !session_tools.contains(t) {
                        session_tools.push(t.clone());
                    }
                }
            }
        }
        let allowed_tool_names = resolve_tools_for_agent(
            &agent.access_policy,
            &session_tools,
            tools,
            agent.plugin_id.as_deref(),
        );
        let lead_prompt = agents.get(&agent.id).map(|a| a.system_prompt());
        let mut system_prompts = vec![agent_prompt(&agent, lead_prompt)];
        let active_system_prompt = system_prompts[0].clone();
        system_prompts.extend(skill_prompts.clone());

        AgentPlan {
            lead_agent_id: agent.id.clone(),
            lead_agent_name: agent_ui::agent_display_label(&agent),
            system_prompts,
            active_def: agent.clone(),
            active_system_prompt,
            resolved_skill_ids: session_skill_ids,
            resolved_skill_prompts: skill_prompts,
            allowed_tool_names,
            allow_agents: normalize_allow_agents(&effective_allow_agents(
                &agent.allow_agents,
                computer_delegation,
            )),
            prompt_profile: PromptProfile::Default,
        }
    }

    pub fn list_agents(agents: &AgentRegistry) -> Vec<AgentDef> {
        agents.list()
    }
}

pub fn register_builtin_agents(registry: &AgentRegistry) {
    for bundle in BUILTIN_AGENT_BUNDLES {
        let communication = if bundle.id == "computer" {
            builtin_computer_communication()
        } else {
            bundle.communication.to_string()
        };
        match load_builtin_agent(bundle.id, bundle.manifest, &communication) {
            Ok(agent) => registry.register(agent),
            Err(err) => log::warn!("load builtin agent failed: {}: {err}", bundle.id),
        }
    }
}

fn default_enabled() -> bool {
    true
}

fn default_worker_role() -> String {
    "worker".into()
}

fn default_agent_def() -> AgentDef {
    load_builtin_agent(
        BUILTIN_AGENT_BUNDLES[0].id,
        BUILTIN_AGENT_BUNDLES[0].manifest,
        BUILTIN_AGENT_BUNDLES[0].communication,
    )
    .map(|agent| agent.def)
    .unwrap_or_else(|_| AgentDef {
        id: DEFAULT_AGENT_ID.into(),
        name: "general-assistant".into(),
        description: "Handles general tasks, simple Q&A, summarization, and default fallback."
            .into(),
        role: "worker".into(),
        profile: AgentProfile::General,
        default_skill_ids: Vec::new(),
        skills_policy: SkillsPolicy::UserConfigurable,
        access_policy: AccessPolicy::default(),
        builtin: true,
        enabled: true,
        tool_names: Vec::new(),
        source: None,
        resource_files: Vec::new(),
        allow_agents: Vec::new(),
        config: HashMap::new(),
        ui: AgentUiConfig::default(),
        plugin_id: None,
        base_agent_id: None,
    })
}

fn load_builtin_agent(id: &str, raw: &str, communication: &str) -> Result<BaseAgent> {
    let mut manifest = parse_agent_md(raw)?;
    manifest.body = match id {
        "coder" => coder::composed_system_body(),
        "explore" => explore::composed_system_body(),
        _ => manifest.body,
    };
    // 内置 agent 的提示词随包分发（无目录、不扫资源文件）：给宿主 IO 即可。
    let io = crate::env::process_io();
    let mut agent = manifest_to_agent(io.as_ref(), manifest, None, communication)?;
    agent.def.builtin = true;
    agent.def.source = Some(format!("builtin://{id}"));
    Ok(agent)
}

pub fn load_external_agents(env: &dyn crate::env::Environment) -> Result<Vec<BaseAgent>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for root in agent_roots(env) {
        if !path_exists(env, &root) {
            continue;
        }
        for path in list_child_paths(env, &root)? {
            let loaded = if path_is_dir(env, &path) {
                load_agent_from_dir(env, &path)
            } else if path_is_file(env, &path)
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(is_single_agent_md_file)
            {
                load_agent_from_file(env, &path)
            } else {
                continue;
            };
            match loaded {
                Ok(agent) if seen.insert(agent.def.id.clone()) => out.push(agent),
                Ok(_) => {}
                Err(err) => log::warn!("load external agent failed: {}: {err}", path.display()),
            }
        }
    }

    Ok(out)
}

fn agent_roots(env: &dyn crate::env::Environment) -> Vec<PathBuf> {
    if env.path_map().is_host_passthrough() {
        log::info!("agent_roots: host environment is not a user session");
        return Vec::new();
    }
    let guest = env.home_root().join(".pointer").join(AGENTS_DIR);
    let mut roots = Vec::new();
    for name in ["system", "user"] {
        let dir = guest.join(name);
        if path_is_dir(env, &dir) {
            roots.push(dir);
        }
    }
    roots
}

pub(crate) fn load_agent_from_dir(
    env: &dyn crate::env::Environment,
    dir: &Path,
) -> Result<BaseAgent> {
    if !is_kebab_case_dir(dir) {
        return Err(anyhow!(
            "Agent 目录名必须使用 kebab-case: {}",
            dir.display()
        ));
    }
    let manifest_path = dir.join(AGENT_MANIFEST);
    if !path_is_file(env, &manifest_path) {
        return Err(anyhow!("未找到 {}", AGENT_MANIFEST));
    }

    let raw = env.read_to_string(&manifest_path)?;
    // 目录名作为默认 id：外部目录布局的 AGENT.md 可能缺 `id`。
    let default_id = dir.file_name().and_then(|name| name.to_str());
    let manifest = parse_agent_md_with_id(&raw, default_id)?;
    let mut communication = if manifest.id == "computer" {
        load_external_computer_communication(env, dir)?
    } else if path_is_file(env, &dir.join(AGENT_COMMUNICATION)) {
        env.read_to_string(&dir.join(AGENT_COMMUNICATION))?
    } else {
        String::new()
    };
    let inject_path = dir.join(AGENT_SESSION_INJECT);
    if path_is_file(env, &inject_path) {
        let inj = env.read_to_string(&inject_path)?;
        if !inj.trim().is_empty() {
            communication = merge_legacy_session_into_communication(&inj, communication.trim());
        }
    }
    manifest_to_agent(env, manifest, Some(dir), &communication)
}

/// 单文件 agent（专家布局：`agents/<name>.md`）。
///
/// 文件名 stem 必须是 kebab-case 并作为缺失 `id` 的默认值；无目录资源、无
/// communication 文件。`AGENT.md`（目录清单文件名）不算单文件 agent。
pub(crate) fn load_agent_from_file(
    env: &dyn crate::env::Environment,
    path: &Path,
) -> Result<BaseAgent> {
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .unwrap_or("");
    if !is_kebab_case(stem) {
        return Err(anyhow!(
            "Agent 文件名必须使用 kebab-case: {}",
            path.display()
        ));
    }
    let raw = env.read_to_string(path)?;
    let manifest = parse_agent_md_with_id(&raw, Some(stem))?;
    manifest_to_agent(env, manifest, None, "")
}

/// `agents/` 根下的单文件 agent 判定：`.md`（忽略大小写），且不是 `AGENT.md`。
pub(crate) fn is_single_agent_md_file(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with(".md") && lower != AGENT_MANIFEST.to_ascii_lowercase()
}

/// External `computer` agent dir: `prompts/communication.md`, then legacy root filenames.
fn load_external_computer_communication(
    env: &dyn crate::env::Environment,
    dir: &Path,
) -> Result<String> {
    let comm_candidates = [
        dir.join("prompts/communication.md"),
        dir.join("COMMUNICATION.md"),
        dir.join(AGENT_COMMUNICATION),
    ];
    let mut communication = String::new();
    for path in comm_candidates {
        if path_is_file(env, &path) {
            communication = env.read_to_string(&path)?;
            break;
        }
    }
    Ok(communication)
}

fn merge_legacy_session_into_communication(session_md: &str, communication: &str) -> String {
    let s = session_md.trim();
    if communication.is_empty() {
        s.to_string()
    } else {
        format!("{s}\n\n---\n\n{communication}")
    }
}

/// Optional per-agent `COMMUNICATION.md` + `AGENT.md` body. [`communication_public_md`] is prepended per request in `chat_service`.
/// Join an agent's identity, the shared rules, and its own procedures — in that
/// order.
///
/// * `body` — `AGENT.md`: who the agent is, and the rules it may not break.
/// * `public` — `_shared/COMMUNICATION_PUBLIC.md`: rules every agent obeys.
/// * `communication` — the agent's own `COMMUNICATION.md`: how to carry it out.
///
/// Shared rules sit between the two on purpose: they are more specific than
/// "you are a desktop operator" but less specific than "call `list_apps` before
/// `launch_app`". Output-format slices (charts, diagrams, media) are appended
/// after all three by the caller — they are delivery mechanics, not behaviour.
fn compose_system_prompt(body: &str, public: &str, communication: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for slice in [body.trim(), public.trim(), communication.trim()] {
        if !slice.is_empty() {
            parts.push(slice);
        }
    }
    parts.join("\n\n---\n\n")
}

/// Bridge slice for an expert that inherits a base agent (`{{base_id}}` / `{{base_name}}`).
const INHERITED_BASE_BRIDGE: &str = include_str!("inherited_base_bridge.md");

/// Prompt pieces of an expert that inherits a base agent: `(body, communication, system_prompt)`.
///
/// Order: expert body → bridge → base body → [`communication_public_md`] → base
/// communication → expert communication (empty slices skipped, joined with
/// `\n\n---\n\n`). The returned `body` / `communication` are the merged slices to
/// store back on [`BaseAgent`].
pub(crate) fn inherited_base_prompt_parts(
    expert_body: &str,
    base_id: &str,
    base_name: &str,
    base_body: &str,
    base_communication: &str,
    expert_communication: &str,
) -> (String, String, String) {
    let bridge = INHERITED_BASE_BRIDGE
        .replace("{{base_id}}", base_id)
        .replace("{{base_name}}", base_name);
    let body = join_agent_prompt_sections(&[expert_body, &bridge, base_body]);
    let communication = join_agent_prompt_sections(&[base_communication, expert_communication]);
    let system_prompt = compose_system_prompt(&body, communication_public_md(), &communication);
    (body, communication, system_prompt)
}

fn manifest_to_agent(
    env: &dyn crate::env::Environment,
    manifest: AgentManifest,
    dir: Option<&Path>,
    communication: &str,
) -> Result<BaseAgent> {
    validate_agent_manifest(&manifest)?;
    let mut access_policy = manifest.access_policy;
    let tool_names = if manifest.tool_names.is_empty() {
        access_policy.allow_tools.clone()
    } else {
        manifest.tool_names
    };
    if access_policy.allow_tools.is_empty() && !tool_names.is_empty() {
        access_policy.allow_tools = tool_names.clone();
    }

    let def = AgentDef {
        id: manifest.id,
        name: manifest.name,
        description: manifest.description,
        role: manifest.role,
        profile: manifest
            .profile
            .unwrap_or_else(|| AgentProfile::Custom("external".into())),
        default_skill_ids: manifest.default_skill_ids,
        skills_policy: manifest.skills_policy,
        access_policy,
        builtin: false,
        enabled: manifest.enabled,
        tool_names,
        source: dir.map(|path| path.to_string_lossy().to_string()),
        resource_files: match dir {
            Some(dir) => collect_agent_resource_files(env, dir)?,
            None => Vec::new(),
        },
        allow_agents: normalize_allow_agents(&manifest.allow_agents),
        config: manifest.config,
        ui: manifest.ui,
        plugin_id: None,
        base_agent_id: manifest
            .base_agent
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty()),
    };

    Ok(BaseAgent {
        system_prompt: compose_system_prompt(
            &manifest.body,
            communication_public_md(),
            communication,
        ),
        body: manifest.body,
        communication: communication.to_string(),
        def,
    })
}

fn parse_agent_md(raw: &str) -> Result<AgentManifest> {
    parse_agent_md_with_id(raw, None)
}

/// 解析 agent markdown 的 frontmatter。
///
/// `default_id` 存在时（外部目录 / 单文件 agent），缺失或空白的 `id` 用调用方给的
/// 默认值（目录名 / 文件名 stem）补齐，并兼容专家 frontmatter：
/// `displayName` → `name`，`profession` → `description`，`skills` → `defaultSkillIds`。
/// 只补缺失字段，不覆盖显式值。内置 agent 走 [`parse_agent_md`]（`default_id = None`），
/// 仍要求显式 `id`。
fn parse_agent_md_with_id(raw: &str, default_id: Option<&str>) -> Result<AgentManifest> {
    let text = raw.trim_start_matches('\u{feff}');
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Err(anyhow!("AGENT.md 缺少 YAML frontmatter"));
    }

    let mut yaml = Vec::new();
    let mut body = Vec::new();
    let mut in_body = false;
    for line in lines {
        if !in_body && line.trim() == "---" {
            in_body = true;
            continue;
        }
        if in_body {
            body.push(line);
        } else {
            yaml.push(line);
        }
    }
    if !in_body {
        return Err(anyhow!("AGENT.md frontmatter 未闭合"));
    }

    let mut value: serde_yaml::Value = serde_yaml::from_str(&yaml.join("\n"))?;
    normalize_agent_frontmatter(&mut value, default_id)?;
    let mut manifest: AgentManifest = serde_yaml::from_value(value)?;
    manifest.body = body.join("\n").trim().to_string();
    Ok(manifest)
}

/// 在 YAML 映射上做兼容归一：只给缺失（或空白字符串）字段补默认值。
///
/// 未知字段（`displayName` / `profession` / `maxTurns` 等）原样留在映射里，
/// serde 反序列化时忽略。
fn normalize_agent_frontmatter(
    value: &mut serde_yaml::Value,
    default_id: Option<&str>,
) -> Result<()> {
    let serde_yaml::Value::Mapping(map) = value else {
        return Err(anyhow!("AGENT.md frontmatter 必须是 YAML 映射"));
    };
    fn key(name: &str) -> serde_yaml::Value {
        serde_yaml::Value::String(name.to_string())
    }
    fn non_empty_string(map: &serde_yaml::Mapping, name: &str) -> Option<String> {
        map.get(key(name))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
    fn set_string(map: &mut serde_yaml::Mapping, name: &str, value: String) {
        map.insert(key(name), serde_yaml::Value::String(value));
    }

    // id 缺失 / 空白 → 默认 id（目录名 / 文件名 stem）
    if non_empty_string(map, "id").is_none() {
        if let Some(default_id) = default_id.map(str::trim).filter(|s| !s.is_empty()) {
            set_string(map, "id", default_id.to_string());
        }
    }
    let id = non_empty_string(map, "id");

    // name 缺失 → displayName → id
    if non_empty_string(map, "name").is_none() {
        if let Some(name) = non_empty_string(map, "displayName").or_else(|| id.clone()) {
            set_string(map, "name", name);
        }
    }
    let name = non_empty_string(map, "name");

    // description 缺失 → profession → name
    if non_empty_string(map, "description").is_none() {
        if let Some(description) = non_empty_string(map, "profession").or(name) {
            set_string(map, "description", description);
        }
    }

    // defaultSkillIds 缺失且 skills（预加载技能）是字符串数组 → 映射过去；
    // 非数组或含非字符串则忽略，不报错。
    if map.get(key("defaultSkillIds")).is_none() {
        if let Some(serde_yaml::Value::Sequence(items)) = map.get(key("skills")) {
            let ids: Option<Vec<String>> = items
                .iter()
                .map(|v| v.as_str().map(|s| s.trim().to_string()))
                .collect();
            if let Some(ids) = ids {
                map.insert(
                    key("defaultSkillIds"),
                    serde_yaml::Value::Sequence(
                        ids.into_iter().map(serde_yaml::Value::String).collect(),
                    ),
                );
            }
        }
    }
    Ok(())
}

fn validate_agent_manifest(manifest: &AgentManifest) -> Result<()> {
    if !is_kebab_case(&manifest.id) {
        return Err(anyhow!("id 必须是 kebab-case"));
    }
    if manifest.name.trim().is_empty() {
        return Err(anyhow!("name 不能为空"));
    }
    if manifest.description.trim().is_empty() {
        return Err(anyhow!("description 不能为空"));
    }
    if manifest.role != "worker" {
        return Err(anyhow!("role 只能是 worker"));
    }
    if manifest.body.trim().is_empty() {
        return Err(anyhow!("AGENT.md 正文必须包含 system prompt"));
    }
    if manifest
        .access_policy
        .allow_tools
        .iter()
        .any(|tool| tool.trim().is_empty())
        || manifest
            .access_policy
            .deny_tools
            .iter()
            .any(|tool| tool.trim().is_empty())
        || manifest
            .access_policy
            .allow_skills
            .iter()
            .any(|skill| skill.trim().is_empty())
        || manifest
            .access_policy
            .deny_skills
            .iter()
            .any(|skill| skill.trim().is_empty())
        || manifest
            .tool_names
            .iter()
            .any(|tool| tool.trim().is_empty())
        || manifest
            .default_skill_ids
            .iter()
            .any(|skill| skill.trim().is_empty())
    {
        return Err(anyhow!("tools 或 skills 配置不允许包含空项"));
    }
    Ok(())
}

fn collect_agent_resource_files(
    env: &dyn crate::env::Environment,
    dir: &Path,
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for root_name in [
        "tools",
        "skills",
        "resources",
        "references",
        "assets",
        "scripts",
    ] {
        let root = dir.join(root_name);
        if path_is_dir(env, &root) {
            collect_agent_resource_files_inner(env, dir, &root, &mut out)?;
        }
    }
    out.sort();
    Ok(out)
}

/// 递归清单走**会话环境**：容器档位下 agent 目录在容器里，宿主 `fs` 看不到它，
/// `resourceFiles` 会恒为空。判定与列目录都走传入的 `env`（`path_is_dir` /
/// `list_child_paths`），与 [`load_agent_from_dir`] 读清单时用的是同一个视图。
fn collect_agent_resource_files_inner(
    env: &dyn crate::env::Environment,
    base: &Path,
    dir: &Path,
    out: &mut Vec<String>,
) -> Result<()> {
    for path in list_child_paths(env, dir)? {
        if path_is_dir(env, &path) {
            collect_agent_resource_files_inner(env, base, &path, out)?;
        } else if path_is_file(env, &path) {
            out.push(
                path.strip_prefix(base)?
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }
    Ok(())
}

fn is_kebab_case_dir(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_kebab_case)
}

fn is_kebab_case(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }

    let mut prev_dash = false;
    for &byte in bytes {
        let valid = byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
        if !valid {
            return false;
        }
        if byte == b'-' {
            if prev_dash {
                return false;
            }
            prev_dash = true;
        } else {
            prev_dash = false;
        }
    }
    true
}

fn static_agent(def: AgentDef) -> Arc<dyn AgentExecutor> {
    let prompt = format!("You are {}. {}", def.name, def.description);
    Arc::new(BaseAgent {
        system_prompt: prompt.clone(),
        body: prompt,
        communication: String::new(),
        def,
    })
}

/// Whether this agent can load any skills (including from overrides or defaults).
pub fn agent_supports_skills(agent: &AgentDef) -> bool {
    !matches!(agent.skills_policy, SkillsPolicy::Disabled)
}

/// Sub-agents that load session skills (**coder** uses its defaults).
pub fn sub_agent_inherits_session_skills(agent_id: &str) -> bool {
    matches!(agent_id, "coder")
}

/// Skill ids for a delegated sub-agent session. Uses `agent.skills_policy` to determine strategy.
pub fn sub_agent_skill_ids(
    agent: &AgentDef,
    parent_skill_ids: &[String],
    agent_skill_state: &AgentSkillState,
    default_enabled_ids: &[String],
) -> Vec<String> {
    resolve_skill_ids(
        agent,
        parent_skill_ids,
        agent_skill_state,
        default_enabled_ids,
    )
}

/// Resolve effective skill ids.
///
/// 唯一规则：先按 policy 取 base，再应用用户开关（`off` 减、`on` 加）。
/// - `Disabled` → 空（不可配置）
/// - `DefaultsOnly` / `UserConfigurable` → `defaultSkillIds` + 企业 `activation = default_on`
/// - `InheritsFromParent` → 父已解析的列表（原样；父为空则子也为空）
///
/// 没有第三种来源，也没有隐式兜底：缺的技能由注册表加载侧负责报告。
/// Legacy global `enabledSkillIds` 不是解析来源。
/// `accessPolicy.allowSkills` / `denySkills` 是遗留字段，运行时不生效。
pub(crate) fn resolve_skill_ids(
    agent: &AgentDef,
    parent_skill_ids: &[String],
    agent_skill_state: &AgentSkillState,
    default_enabled_ids: &[String],
) -> Vec<String> {
    let mut ids = match agent.skills_policy {
        SkillsPolicy::Disabled => return Vec::new(),
        SkillsPolicy::DefaultsOnly | SkillsPolicy::UserConfigurable => {
            let mut ids = agent.default_skill_ids.clone();
            // 企业 `activation = default_on`：并进 base，用户要关就在开关表里写 `off`。
            for id in default_enabled_ids {
                if !ids.iter().any(|existing| existing == id) {
                    ids.push(id.clone());
                }
            }
            ids
        }
        // 父已解析的列表就是权威：父为空（员工把技能全关 / 父禁用）时子 agent 也
        // 为空，不再回落到自己的 `defaultSkillIds` —— 否则「关掉技能」在子 agent
        // 上不生效。
        SkillsPolicy::InheritsFromParent => parent_skill_ids.to_vec(),
    };

    // 用户开关：先减 `off`，再加 `on`。
    if let Some(toggles) = agent_skill_state.get(&agent.id) {
        ids.retain(|id| toggles.get(id) != Some(&SkillToggle::Off));
        for (id, toggle) in toggles {
            if *toggle == SkillToggle::On && !ids.iter().any(|existing| existing == id) {
                ids.push(id.clone());
            }
        }
    }

    finalize_skill_ids(&mut ids);
    log::debug!(
        "skill_resolve: agent={} policy={:?} source={} count={}",
        agent.id,
        agent.skills_policy,
        if agent_skill_state.contains_key(&agent.id) {
            "override"
        } else {
            "default"
        },
        ids.len()
    );
    ids
}

fn finalize_skill_ids(ids: &mut Vec<String>) {
    // Skill boundary is defaultSkillIds + user override only.
    // accessPolicy.allowSkills / denySkills are legacy fields and are not applied.
    ids.sort();
    ids.dedup();
}

/// Resolve the tool names an agent may call.
///
/// `pub` (not `pub(crate)`) because `tests/full_chain` is an external test
/// crate and needs the exact same list the main loop builds — a hand-written
/// subset would silently diverge from production.
#[doc(hidden)]
pub fn resolve_tools(
    policy: &AccessPolicy,
    session_tools: &[String],
    tools: &ToolRegistry,
) -> Vec<String> {
    resolve_tools_for_agent(policy, session_tools, tools, None)
}

/// 同上，另接受 agent 的 `plugin_id`：插件自带 agent 的工具集追加该插件已注册的
/// 工具（sidecar `[[tools.tool]]` + MCP）。专家插件未全局启用时，其 agent 仍能
/// 在召唤会话里用到自带工具。
pub fn resolve_tools_for_agent(
    policy: &AccessPolicy,
    session_tools: &[String],
    tools: &ToolRegistry,
    plugin_id: Option<&str>,
) -> Vec<String> {
    let available: HashSet<_> = tools.list_defs().into_iter().map(|t| t.name).collect();
    // 技能 `allowed-tools` 不能把 agent 的基础工具（terminal/file_* 等）删掉：
    // 市场技能常只声明 MCP 工具，正文仍会调用终端脚本。
    // policy 为空时沿用 session_tools（别名映射成 Pointer 工具名，保留 Bash(pattern)）。
    // policy 非空时保留 policy；仅当技能显式给了 `Bash(pattern)` 时收窄 terminal 的命令范围。
    let skill_entries = crate::tools::skill_allowed_tool_entries(session_tools, &available);
    let mut names = if policy.allow_tools.is_empty() {
        crate::tools::map_skill_tool_entries(session_tools)
    } else {
        policy.allow_tools.clone()
    };
    let terminal_patterns: Vec<String> = skill_entries
        .iter()
        .filter_map(|entry| {
            let (mapped, pattern) = crate::tools::parse_skill_tool_entry(entry);
            match pattern {
                Some(pat)
                    if mapped == "terminal"
                        && pat.trim() != "*"
                        && !pat.trim().is_empty() =>
                {
                    Some(format!("terminal({})", pat.trim()))
                }
                _ => None,
            }
        })
        .collect();
    if !terminal_patterns.is_empty() {
        names.retain(|n| crate::tools::parse_skill_tool_entry(n).0 != "terminal");
        names.extend(terminal_patterns);
    }
    // 插件自带 agent：追加该插件已注册的工具（sidecar + MCP）。
    if let Some(pid) = plugin_id.map(str::trim).filter(|p| !p.is_empty()) {
        names.extend(tools.plugin_tool_names(pid));
    }
    // 全局 MCP 工具默认对所有 agent 可见（用户主动添加的外部服务，注册即生效；
    // 可通过 denyTools 排除）。
    names.extend(tools.global_mcp_tool_names());
    // 连接器 MCP 工具按当前会话用户过滤（多用户隔离：只暴露该用户启用的连接器工具）。
    if let Some(uid) = crate::session_user_env::current_identity() {
        names.extend(tools.connector_tool_names_for(&uid));
    }
    // MCP 工具默认是 deferred（不进模型工具列表）；allowlist 里出现 deferred 时
    // 自动补上 ToolSearch / DeferExecuteTool，让模型能按需加载。
    crate::tools::ensure_deferred_executor_tools(&mut names, tools);
    names.sort();
    names.dedup();
    let deny: HashSet<_> = policy.deny_tools.iter().cloned().collect();
    names.retain(|name| {
        !deny.contains(name)
            && (available.contains(name.as_str())
                || available.iter().any(|reg| {
                    crate::tools::registry_tool_in_allow_list(std::slice::from_ref(name), reg)
                }))
    });
    names = crate::tools::expand_family_allow_names(&names, &available);
    crate::tools::normalize_allowed_tool_names(&mut names, &available);
    crate::tools::strip_unrestricted_terminal_allow(&mut names);
    names
}

fn agent_prompt(agent: &AgentDef, prompt: Option<String>) -> String {
    format!(
        "Active agent:\n- id: {}\n- name: {}\n- role: {}\n- profile: {:?}\n- description: {}\n\n{}",
        agent.id,
        agent.name,
        agent.role,
        agent.profile,
        agent.description,
        prompt.unwrap_or_else(|| format!("You are {}. {}", agent.name, agent.description))
    )
}

// 会话口径的路径判定：一律经调用方给的 `env`，不查线程绑定、不回落宿主。
fn path_exists(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.exists(path)
}

fn path_is_dir(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.metadata(path).map(|m| m.is_dir).unwrap_or(false)
}

fn path_is_file(env: &dyn crate::env::Environment, path: &Path) -> bool {
    env.metadata(path).map(|m| m.is_file).unwrap_or(false)
}

fn list_child_paths(
    env: &dyn crate::env::Environment,
    path: &Path,
) -> Result<Vec<PathBuf>> {
    let mut out: Vec<PathBuf> = env
        .list_dir(path)?
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod builtin_agent_tests {
    use super::*;

    #[test]
    fn resolve_skill_ids_uses_defaults_plus_toggles() {
        let _data = crate::test_support::isolate_app_data_dir();
        let general = default_agent_def();
        // Legacy enabled list is ignored.
        let ignored_enabled = vec!["my-skill".into()];
        let from_defaults =
            resolve_skill_ids(&general, &ignored_enabled, &AgentSkillState::new(), &[]);
        assert!(from_defaults.iter().any(|id| id == "skill-manager"));
        assert!(!from_defaults.iter().any(|id| id == "my-skill"));

        // 开关表：`on` 加进来，`off` 从默认里减掉，其余默认保持不变。
        let mut state = AgentSkillState::new();
        state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([
                ("pdf".to_string(), SkillToggle::On),
                ("skill-manager".to_string(), SkillToggle::Off),
            ]),
        );
        let resolved = resolve_skill_ids(&general, &[], &state, &[]);
        assert!(resolved.iter().any(|id| id == "pdf"));
        assert!(!resolved.iter().any(|id| id == "skill-manager"));
        assert!(resolved.iter().any(|id| id == "find-skills"));
    }

    #[test]
    fn resolve_skill_ids_applies_toggles_over_default_on_skills() {
        let _data = crate::test_support::isolate_app_data_dir();
        let general = default_agent_def();

        // 企业 activation=default_on：并进 base。
        let resolved =
            resolve_skill_ids(&general, &[], &AgentSkillState::new(), &["travel".to_string()]);
        assert!(resolved.iter().any(|id| id == "travel"));

        // 员工关掉 → `off` 减掉，默认技能不受影响。
        let mut state = AgentSkillState::new();
        state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([("travel".to_string(), SkillToggle::Off)]),
        );
        let resolved = resolve_skill_ids(&general, &[], &state, &["travel".to_string()]);
        assert!(!resolved.iter().any(|id| id == "travel"));
        assert!(resolved.iter().any(|id| id == "skill-manager"));

        // 开关按 agent 生效：关掉 coder 的不影响 general。
        let mut other_agent = AgentSkillState::new();
        other_agent.insert(
            "coder".to_string(),
            std::collections::BTreeMap::from([("travel".to_string(), SkillToggle::Off)]),
        );
        let resolved = resolve_skill_ids(&general, &[], &other_agent, &["travel".to_string()]);
        assert!(resolved.iter().any(|id| id == "travel"));
    }

    /// 子 agent 以父列表为准：父把技能全关（解析为空）时子也为空，不回落自己的
    /// `defaultSkillIds` —— 否则「关掉技能」在子 agent 上不生效。
    #[test]
    fn inherits_from_parent_takes_parent_list_even_when_empty() {
        let mut sub = default_agent_def();
        sub.id = "sub".into();
        sub.skills_policy = SkillsPolicy::InheritsFromParent;
        sub.default_skill_ids = vec!["own-default".into()];

        let inherited = resolve_skill_ids(
            &sub,
            &["parent-skill".into()],
            &AgentSkillState::new(),
            &[],
        );
        assert_eq!(inherited, vec!["parent-skill".to_string()]);

        let empty = resolve_skill_ids(&sub, &[], &AgentSkillState::new(), &[]);
        assert!(
            empty.is_empty(),
            "父列表为空时子 agent 不该回落到自己的默认技能"
        );
    }

    #[test]
    fn lead_plan_captures_effective_state_from_toggles() {
        let _data = crate::test_support::isolate_app_data_dir();
        let agents = AgentRegistry::new();
        register_builtin_agents(&agents);
        let skills = SkillRegistry::new();
        let tools = ToolRegistry::new();
        let store = std::sync::Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&tools, store);
        let mut state = AgentSkillState::new();
        state.insert(
            "general".to_string(),
            std::collections::BTreeMap::from([("captured-skill".to_string(), SkillToggle::On)]),
        );
        let plan = AgentOrchestrator::build_plan(
            &agents,
            &skills,
            crate::env::process_io().as_ref(),
            &tools,
            &[],
            &state,
            Some("general"),
            ComputerDelegation::Confirm,
        );

        assert!(plan
            .resolved_skill_ids
            .iter()
            .any(|id| id == "captured-skill"));
        // 开关只加不减：agent 自带的默认技能仍在。
        assert!(plan
            .resolved_skill_ids
            .iter()
            .any(|id| id == "skill-manager"));
        assert_eq!(
            plan.active_system_prompt,
            plan.system_prompts.first().cloned().unwrap()
        );
        assert_eq!(
            plan.resolved_skill_prompts,
            plan.system_prompts
                .iter()
                .skip(1)
                .cloned()
                .collect::<Vec<_>>()
        );
        assert_eq!(plan.active_def.id, plan.lead_agent_id);
    }

    #[test]
    fn explicit_skill_tools_are_enabled_without_entering_index_or_resolved_ids() {
        let _data = crate::test_support::isolate_app_data_dir();
        let agents = AgentRegistry::new();
        register_builtin_agents(&agents);
        let skills = SkillRegistry::new();
        skills.register(crate::models::SkillDef {
            id: "explicit-demo".into(),
            name: "Explicit Demo".into(),
            description: "demo".into(),
            tool_names: vec!["web_search".into()],
            ..Default::default()
        });
        let tools = ToolRegistry::new();
        let store = std::sync::Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&tools, store);
        let state = AgentSkillState::new();
        let plan = AgentOrchestrator::build_plan_with_explicit(
            &agents,
            &skills,
            crate::env::process_io().as_ref(),
            &tools,
            &[],
            &state,
            Some("general"),
            ComputerDelegation::Confirm,
            &["explicit-demo".into(), "ghost-skill".into()],
        );
        assert!(
            !plan
                .resolved_skill_ids
                .iter()
                .any(|id| id == "explicit-demo"),
            "resolved={:?}",
            plan.resolved_skill_ids
        );
        assert!(
            !plan
                .system_prompts
                .iter()
                .any(|p| p.contains("explicit-demo") || p.contains("Explicit Demo")),
            "explicit skill 不应进技能索引: {:?}",
            plan.system_prompts
        );
        assert!(
            plan.allowed_tool_names.contains(&"web_search".to_string()),
            "explicit skill 的工具应启用: {:?}",
            plan.allowed_tool_names
        );
    }

    #[test]
    fn resolve_tools_excludes_removed_response_tool() {
        let tools = crate::tools::ToolRegistry::new();
        let store = std::sync::Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&tools, store);
        let policy = AccessPolicy {
            allow_tools: vec!["terminal".into()],
            ..Default::default()
        };
        let names = resolve_tools(&policy, &["terminal".into()], &tools);
        assert!(
            !tools.list_defs().iter().any(|d| d.name == "response"),
            "response tool removed (OpenClaw-aligned: final reply is assistant content)"
        );
        assert!(
            !names.contains(&"response".to_string()),
            "response must not appear in resolved tool list"
        );
    }

    #[test]
    fn resolve_tools_includes_connector_mcp_tools_by_default() {
        let _user = crate::session_user_env::SessionUserIdGuard::enter("alice".into());
        let tools = crate::tools::ToolRegistry::new();
        let handler: crate::tools::ToolHandler = Arc::new(|_ctx, _| Ok("ok".to_string()));
        tools.register_connector_tool(
            crate::tools::ToolEntry::new(
                "mcp__getnote__search_notes",
                "connector:getnote:mcp:getnote:search_notes",
                "low",
                false,
                "search notes",
                handler,
            )
            .with_plugin_id(crate::connectors::runtime::connector_session_key("getnote")),
            "alice",
        );
        // 默认 agent（allow_tools 为空）与显式白名单都应包含连接器工具。
        let names = resolve_tools(&AccessPolicy::default(), &[], &tools);
        assert!(
            names.contains(&"mcp__getnote__search_notes".to_string()),
            "连接器工具应默认可见，got: {names:?}"
        );
        let policy = AccessPolicy {
            allow_tools: vec!["terminal".into()],
            ..Default::default()
        };
        let names = resolve_tools(&policy, &[], &tools);
        assert!(names.contains(&"mcp__getnote__search_notes".to_string()));
        // mcp_tool_meta 能解析连接器 doc_source。
        let meta = tools.mcp_tool_meta("mcp__getnote__search_notes").expect("meta");
        assert_eq!(meta.plugin_id, "getnote");
        assert_eq!(meta.server, "getnote");
        assert_eq!(meta.tool, "search_notes");
        assert_eq!(
            tools.connector_tool_names_for("alice"),
            vec!["mcp__getnote__search_notes".to_string()]
        );
        assert!(
            tools.connector_tool_names_for("bob").is_empty(),
            "B 用户不应看到 A 的连接器工具"
        );
    }

    #[test]
    fn resolve_tools_includes_global_mcp_tools_by_default() {
        let tools = crate::tools::ToolRegistry::new();
        // 注册一个全局 MCP 工具（plugin_id = __global__，register_mcp_tool 的真实形态）
        let handler: crate::tools::ToolHandler = Arc::new(|_ctx, _| Ok("ok".to_string()));
        tools.register(
            crate::tools::ToolEntry::new(
                "mcp.查询技术文档.query-docs",
                "plugin:__global__:mcp:查询技术文档:query-docs",
                "low",
                false,
                "query docs",
                handler,
            )
            .with_plugin_id(crate::plugins::mcp::GLOBAL_MCP_KEY),
        );
        // 插件裸名工具不应被默认加入（仅全局 MCP 有 `mcp.` 前缀）
        let plugin_handler: crate::tools::ToolHandler = Arc::new(|_ctx, _| Ok("ok".to_string()));
        tools.register(
            crate::tools::ToolEntry::new(
                "plugin_tool",
                "plugin:com.example:something",
                "low",
                false,
                "plugin tool",
                plugin_handler,
            )
            .with_plugin_id("com.example"),
        );

        // 默认 agent（allow_tools 为空）：全局 MCP 工具可见
        let policy = AccessPolicy::default();
        let names = resolve_tools(&policy, &[], &tools);
        assert!(
            names.contains(&"mcp.查询技术文档.query-docs".to_string()),
            "全局 MCP 工具应默认可见，got: {names:?}"
        );
        assert!(
            !names.contains(&"plugin_tool".to_string()),
            "插件裸名工具不应被默认加入，got: {names:?}"
        );

        // 显式 allow_tools 时也默认加入（general agent 白名单非空，用户主对话场景）
        let policy = AccessPolicy {
            allow_tools: vec!["terminal".into()],
            ..Default::default()
        };
        let names = resolve_tools(&policy, &[], &tools);
        assert!(
            names.contains(&"mcp.查询技术文档.query-docs".to_string()),
            "显式 allow_tools 时也应默认加入 MCP 工具，got: {names:?}"
        );

        // denyTools 可排除 MCP 工具
        let policy = AccessPolicy {
            allow_tools: vec!["terminal".into()],
            deny_tools: vec!["mcp.查询技术文档.query-docs".into()],
            ..Default::default()
        };
        let names = resolve_tools(&policy, &[], &tools);
        assert!(
            !names.contains(&"mcp.查询技术文档.query-docs".to_string()),
            "denyTools 应能排除 MCP 工具，got: {names:?}"
        );
    }

    #[test]
    fn resolve_tools_for_agent_adds_plugin_tools_only_for_that_plugin() {
        let tools = crate::tools::ToolRegistry::new();
        let handler: crate::tools::ToolHandler = Arc::new(|_ctx, _| Ok("ok".to_string()));
        tools.register(
            crate::tools::ToolEntry::new(
                "demo_hello",
                "plugin:com.example.expert:tool:demo_hello",
                "low",
                false,
                "demo sidecar",
                handler.clone(),
            )
            .with_plugin_id("com.example.expert"),
        );
        tools.register(
            crate::tools::ToolEntry::new(
                "mcp__demo__lookup",
                "plugin:com.example.expert:mcp:demo:lookup",
                "low",
                false,
                "demo mcp",
                handler.clone(),
            )
            .with_plugin_id("com.example.expert"),
        );

        // 该插件的 agent：自带工具可见（默认策略 + 显式白名单都追加）。
        let policy = AccessPolicy::default();
        let names =
            resolve_tools_for_agent(&policy, &[], &tools, Some("com.example.expert"));
        assert!(names.contains(&"demo_hello".to_string()), "got: {names:?}");
        assert!(names.contains(&"mcp__demo__lookup".to_string()), "got: {names:?}");

        // 非该插件的 agent / 无 plugin_id：不默认获得插件工具。
        let names = resolve_tools_for_agent(&policy, &[], &tools, None);
        assert!(!names.contains(&"demo_hello".to_string()), "got: {names:?}");
        let names = resolve_tools_for_agent(&policy, &[], &tools, Some("com.other"));
        assert!(!names.contains(&"demo_hello".to_string()), "got: {names:?}");

        // denyTools 仍可排除插件工具。
        let policy = AccessPolicy {
            deny_tools: vec!["demo_hello".into()],
            ..Default::default()
        };
        let names =
            resolve_tools_for_agent(&policy, &[], &tools, Some("com.example.expert"));
        assert!(!names.contains(&"demo_hello".to_string()), "got: {names:?}");
        assert!(names.contains(&"mcp__demo__lookup".to_string()), "got: {names:?}");

        // plugin_mcp_tool_names 只返回 MCP 工具。
        assert_eq!(
            tools.plugin_mcp_tool_names("com.example.expert"),
            vec!["mcp__demo__lookup".to_string()]
        );
        assert_eq!(
            tools.plugin_tool_names("com.example.expert"),
            vec!["demo_hello".to_string(), "mcp__demo__lookup".to_string()]
        );
    }

    #[test]
    fn parse_agent_md_with_id_normalizes_expert_frontmatter() {
        // 无 id：内置解析（无默认 id）仍失败。
        let raw = "---\nname: 专家\ndescription: 描述\nrole: worker\n---\n\nYou are expert.\n";
        assert!(parse_agent_md(raw).is_err());

        // 外部目录 / 单文件：默认 id 补缺。
        let manifest = parse_agent_md_with_id(raw, Some("solo")).unwrap();
        assert_eq!(manifest.id, "solo");
        assert_eq!(manifest.name, "专家");
        assert_eq!(manifest.description, "描述");
        assert!(manifest.default_skill_ids.is_empty());
        assert_eq!(manifest.body, "You are expert.");

        // displayName → name，profession → description，skills → defaultSkillIds。
        let raw = "---\ndisplayName: 显示名\nprofession: 职业\nskills:\n  - a\n  - b\n---\n\nbody\n";
        let manifest = parse_agent_md_with_id(raw, Some("solo")).unwrap();
        assert_eq!(manifest.id, "solo");
        assert_eq!(manifest.name, "显示名");
        assert_eq!(manifest.description, "职业");
        assert_eq!(
            manifest.default_skill_ids,
            vec!["a".to_string(), "b".to_string()]
        );

        // 显式值不被覆盖；skills 非数组忽略映射，不报错。
        let raw = "---\nid: explicit\nname: 显式\ndescription: 显式描述\ndefaultSkillIds:\n  - keep\nskills: not-a-list\n---\n\nbody\n";
        let manifest = parse_agent_md_with_id(raw, Some("fallback")).unwrap();
        assert_eq!(manifest.id, "explicit");
        assert_eq!(manifest.name, "显式");
        assert_eq!(manifest.description, "显式描述");
        assert_eq!(manifest.default_skill_ids, vec!["keep".to_string()]);

        // skills 含非字符串 → 忽略映射。
        let raw = "---\nname: n\ndescription: d\nskills:\n  - 1\n---\n\nbody\n";
        let manifest = parse_agent_md_with_id(raw, Some("solo")).unwrap();
        assert!(manifest.default_skill_ids.is_empty());

        // 空白 id 用默认 id 补。
        let raw = "---\nid: \"  \"\nname: n\ndescription: d\n---\n\nbody\n";
        let manifest = parse_agent_md_with_id(raw, Some("solo")).unwrap();
        assert_eq!(manifest.id, "solo");

        // 只有 id：name / description 回落到 id。
        let raw = "---\nid: solo\n---\n\nbody\n";
        let manifest = parse_agent_md_with_id(raw, None).unwrap();
        assert_eq!(manifest.name, "solo");
        assert_eq!(manifest.description, "solo");
    }

    #[test]
    fn base_agent_frontmatter_parses_into_manifest_and_def() {
        let raw = "---\nid: solo\nname: 专家\ndescription: 描述\nrole: worker\nbaseAgent: computer\n---\n\nYou are solo.\n";
        let manifest = parse_agent_md(raw).unwrap();
        assert_eq!(manifest.base_agent.as_deref(), Some("computer"));
        let agent =
            manifest_to_agent(crate::env::process_io().as_ref(), manifest, None, "").unwrap();
        assert_eq!(agent.def.base_agent_id.as_deref(), Some("computer"));
        // 前端读 `baseAgentId`。
        let json = serde_json::to_value(&agent.def).unwrap();
        assert_eq!(json.get("baseAgentId").and_then(|v| v.as_str()), Some("computer"));

        // 未声明 / 空白 → None（激活时按缺省 general 解析）。
        let raw = "---\nid: solo\nname: 专家\ndescription: 描述\n---\n\nYou are solo.\n";
        assert!(parse_agent_md(raw).unwrap().base_agent.is_none());
        let raw = "---\nid: solo\nname: 专家\ndescription: 描述\nbaseAgent: \"  \"\n---\n\nYou are solo.\n";
        let manifest = parse_agent_md(raw).unwrap();
        let agent =
            manifest_to_agent(crate::env::process_io().as_ref(), manifest, None, "").unwrap();
        assert!(agent.def.base_agent_id.is_none());
        let json = serde_json::to_value(&agent.def).unwrap();
        assert!(
            json.get("baseAgentId").is_none(),
            "None 不应序列化 baseAgentId: {json}"
        );
    }

    #[test]
    fn resolve_expert_base_agent_id_defaults_and_rejects_unknown() {
        assert_eq!(resolve_expert_base_agent_id(None), "general");
        assert_eq!(resolve_expert_base_agent_id(Some("   ")), "general");
        assert_eq!(resolve_expert_base_agent_id(Some("computer")), "computer");
        assert_eq!(resolve_expert_base_agent_id(Some(" coder ")), "coder");
        // explore 是只读子代理，不能作为 lead base。
        assert_eq!(resolve_expert_base_agent_id(Some("explore")), "general");
        assert_eq!(resolve_expert_base_agent_id(Some("ghost")), "general");
    }

    #[test]
    fn base_agent_keeps_raw_body_and_communication() {
        let raw = "---\nid: general\nname: general-assistant\ndescription: d\nrole: worker\nenabled: true\n---\n\nBODY_SENTINEL\n";
        let agent = load_builtin_agent("general", raw, "COMM_SENTINEL").unwrap();
        assert_eq!(agent.body, "BODY_SENTINEL");
        assert_eq!(agent.communication, "COMM_SENTINEL");
        // system_prompt 语义不变：body → public → communication。
        assert_eq!(
            agent.system_prompt,
            compose_system_prompt("BODY_SENTINEL", communication_public_md(), "COMM_SENTINEL")
        );
        // 内置 computer：communication 保留注册时传入的段（不含 OS 段）。
        let computer = load_builtin_agent(
            "computer",
            include_str!("computer/AGENT.md"),
            &builtin_computer_communication(),
        )
        .unwrap();
        assert!(!computer.body.trim().is_empty());
        assert_eq!(computer.communication, builtin_computer_communication());
    }

    #[test]
    fn inherited_prompt_orders_expert_bridge_base_public_communication() {
        let (body, communication, prompt) = inherited_base_prompt_parts(
            "EXPERT_BODY",
            "computer",
            "computer-use",
            "BASE_BODY",
            "BASE_COMM",
            "EXPERT_COMM",
        );
        assert!(body.starts_with("EXPERT_BODY\n\n---\n\n"), "body={body}");
        assert!(body.ends_with("BASE_BODY"), "body={body}");
        assert!(
            body.contains("`computer`") && body.contains("computer-use"),
            "桥接段应带 base id / name: {body}"
        );
        assert_eq!(communication, "BASE_COMM\n\n---\n\nEXPERT_COMM");
        assert_eq!(
            prompt,
            compose_system_prompt(&body, communication_public_md(), &communication)
        );
        let pos = |marker: &str| {
            prompt
                .find(marker)
                .unwrap_or_else(|| panic!("missing `{marker}` in prompt"))
        };
        let public_head = communication_public_md().lines().next().unwrap().trim();
        assert!(pos("EXPERT_BODY") < pos("BASE_BODY"));
        assert!(pos("BASE_BODY") < pos(public_head));
        assert!(pos(public_head) < pos("BASE_COMM"));
        assert!(pos("BASE_COMM") < pos("EXPERT_COMM"));

        // 专家 communication 为空时不多出空段。
        let (_, comm_only_base, _) = inherited_base_prompt_parts(
            "EXPERT_BODY",
            "general",
            "general-assistant",
            "BASE_BODY",
            "BASE_COMM",
            "   ",
        );
        assert_eq!(comm_only_base, "BASE_COMM");
    }

    #[test]
    fn computer_os_prompt_follows_the_controlled_desktop() {
        // 沙箱档位控制的是容器 / 远端桌面：必须是 Linux 那份，不能跟着宿主走。
        assert_eq!(
            computer_os_prompt_md_for_os("Linux"),
            COMPUTER_OS_PROMPT_LINUX
        );
        assert_eq!(
            computer_os_prompt_md_for_os("macOS"),
            COMPUTER_OS_PROMPT_MACOS
        );
        assert_eq!(
            computer_os_prompt_md_for_os("Windows"),
            COMPUTER_OS_PROMPT_WINDOWS
        );
        // local 档位（None）控制宿主桌面，跟宿主。
        assert_eq!(
            computer_os_prompt_md_for_env(None),
            computer_os_prompt_md_for_platform()
        );
    }

    #[test]
    fn registered_computer_communication_has_no_os_slice() {
        // 注册时不能烘焙 OS 段：它要在拼 prompt 时按会话执行环境追加，否则沙箱
        // 档位里的 computer 会拿着宿主的窗口 / 快捷键说明去操作容器桌面。
        let comm = builtin_computer_communication();
        assert_eq!(comm, computer_communication_core());
        assert!(!comm.contains(computer_os_prompt_md_for_platform().trim()));
        // benchmark 入口仍按宿主拼一份，输出与改动前等价。
        assert!(computer_communication().contains(computer_os_prompt_md_for_platform().trim()));
    }

    #[test]
    fn computer_os_prompts_avoid_retired_slots() {
        // 注入器只发四个槽位；下面那条用例只检查当前平台的提示词，CI 跑 Linux 会漏掉
        // macOS / Windows 的同类残留，所以三个平台各查一遍。
        for (os, prompt) in [
            ("macos", COMPUTER_OS_PROMPT_MACOS),
            ("windows", COMPUTER_OS_PROMPT_WINDOWS),
            ("linux", COMPUTER_OS_PROMPT_LINUX),
        ] {
            for retired in [
                "[Annotated after action]",
                "[Zoom pointer after action]",
                "[Zoom bottom after action]",
            ] {
                assert!(
                    !prompt.contains(retired),
                    "{os} prompt still references retired slot {retired}"
                );
            }
        }
    }

    #[test]
    fn computer_builtin_manifest_parses_and_loads() {
        let raw = include_str!("computer/AGENT.md");
        let comm = builtin_computer_communication();
        let agent = load_builtin_agent("computer", raw, &comm).expect("load builtin computer");
        assert_eq!(agent.def.role, "worker");
        assert!(agent.def.enabled);
        assert_eq!(agent.def.profile, AgentProfile::Computer);
        assert!(
            agent
                .system_prompt
                .contains("## Verify state (host — read only)"),
            "computer communication should keep the host verify section"
        );
        assert!(
            agent.system_prompt.contains("host runs **Verify**"),
            "computer communication should describe host verify"
        );
        // The main LLM only ever receives one labeled frame, `[Current screen]`.
        // Earlier revisions of this prompt described a four-frame layout
        // (`[Screen before action]`, `[Annotated after action]`,
        // `[Zoom pointer after action]`, …) that the injector stopped emitting;
        // the model then looked for frames that were not there. Assert the
        // single-slot contract and reject the retired names, so a future edit
        // cannot quietly reintroduce them.
        assert!(
            agent.system_prompt.contains("[Current screen]"),
            "communication should reference the slot the injector actually emits"
        );
        for retired in [
            "[Annotated after action]",
            "[Zoom pointer after action]",
            "[Zoom bottom after action]",
        ] {
            assert!(
                !agent.system_prompt.contains(retired),
                "communication still references retired slot {retired}"
            );
        }
        assert!(
            agent.system_prompt.contains("## Positioning"),
            "communication should state positioning scenes"
        );
        assert!(
            agent.system_prompt.contains("## Signing in"),
            "communication should carry the sign-in chapter"
        );
        // There is no `*_index` tool in `mouse.schema.yaml`; every pointing tool
        // is `*_at`. A "label index" route would point at a tool that cannot be
        // called.
        assert!(
            !agent.system_prompt.contains("Label index."),
            "communication should not route through a non-existent index tool"
        );
        assert!(
            !agent.system_prompt.contains("zoom: true"),
            "communication should not reference the removed zoom parameter"
        );
        assert!(
            !agent.system_prompt.contains("N–target relation"),
            "communication should not require the old route template"
        );
        assert!(
            !agent.system_prompt.contains("Locate (Primary"),
            "communication should not include the Locate template"
        );
    }

    /// 提示词里让模型调的工具，必须真的在权限白名单里。
    ///
    /// `use_screen` 就是漏在这儿的：工具注册了、文档写了、提示词让模型调，
    /// 但 `accessPolicy.allowTools` 没加 —— `resolve_tools` 直接把它滤掉，
    /// 模型从头到尾看不到这个工具，功能等于不存在。
    #[test]
    fn computer_prompt_tools_are_allowed() {
        let raw = include_str!("computer/AGENT.md");
        let comm = builtin_computer_communication();
        let agent = load_builtin_agent("computer", raw, &comm).expect("load builtin computer");
        let allowed = &agent.def.access_policy.allow_tools;
        for name in &agent.def.tool_names {
            assert!(
                allowed.contains(name),
                "tool `{name}` is in toolNames but missing from accessPolicy.allowTools"
            );
        }
        // 提示词正文里点名的工具也要能调。
        for name in ["use_screen", "launch_app", "list_apps"] {
            assert!(
                agent.system_prompt.contains(name),
                "prompt should mention `{name}`"
            );
            assert!(
                allowed.iter().any(|a| a == name),
                "prompt tells the model to call `{name}` but it is not allowed"
            );
        }
    }

    fn prompt_requires_top_level_trace_section(prompt: &str, heading: &str) -> bool {
        prompt.lines().any(|line| {
            let t = line.trim();
            t == heading || t.starts_with(&format!("{heading} —"))
        })
    }

    #[test]
    fn explore_builtin_manifest_parses_and_loads() {
        let raw = include_str!("explore/AGENT.md");
        let comm = include_str!("explore/COMMUNICATION.md");
        let agent = load_builtin_agent("explore", raw, comm).expect("load builtin explore");
        assert_eq!(agent.def.id, "explore");
        assert!(
            agent.def.description.contains("Use proactively"),
            "explore description should signal proactive delegation"
        );
        assert_eq!(agent.def.role, "worker");
        assert!(agent.def.enabled);
        assert_eq!(agent.def.profile, AgentProfile::Explore);
        let prompt = &agent.system_prompt;
        assert!(
            prompt.contains("Handoff contract"),
            "explore should include handoff contract"
        );
        assert!(
            prompt.contains("Execution paths (when mandatory)"),
            "explore should include trace_when rules"
        );
        assert!(
            !prompt_requires_top_level_trace_section(prompt, "## Forward trace"),
            "explore should not require top-level Forward trace section"
        );
        assert!(
            !prompt_requires_top_level_trace_section(prompt, "## Backward trace"),
            "explore should not require top-level Backward trace section"
        );
        assert!(
            prompt.contains("Scenario: cross_module_change"),
            "explore should include cross_module scenario playbook"
        );
        assert!(
            prompt.contains("Surfaces"),
            "explore cross-module playbook should mention Surfaces"
        );
    }

    #[test]
    fn computer_prompt_splits_rules_from_details() {
        // Two files, one job each: `AGENT.md` states who the agent is and the
        // rules it may not break; `communication.md` carries every procedure —
        // per-turn flow, positioning routes, field rules, host protocol, scenes.
        //
        // The regression this guards is duplication: the positioning route used
        // to live in both files, with `AGENT.md` offering three routes (one of
        // them an overlay-label path that no longer exists) and
        // `communication.md` offering two that disagreed with it.
        let rules = computer_agent_body();
        let details = builtin_computer_communication();
        let full = compose_system_prompt(&rules, communication_public_md(), &details);

        // Rules live in AGENT.md — only the ones that are computer-specific.
        for rule in [
            "Batch only what one verify can prove",
            "Read the result on screen.",
            "Serve the task, not the screen",
            "A `verifying` row means the judgement was lost",
        ] {
            assert!(rules.contains(rule), "AGENT.md should state: {rule}");
            assert!(
                !details.contains(rule),
                "communication.md should not restate the rule: {rule}"
            );
        }

        // Tool results and `verify:` rows are hints, not proof — the model has to
        // check them against the pixels. This is the rule that keeps a green
        // `verify:` from papering over a click that never landed.
        // 按空白归一化后比对：换行位置属于排版，不该让测试红。
        let rules_flat = rules.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(rules_flat.contains("Both are hints, not evidence"));
        assert!(rules_flat.contains("An older capture never overrides the current one"));

        // Nothing overlaps, `terminal` included: the batch planner puts each
        // Computer call in its own serial wave and `terminal` in another
        // (`tools/parallel.rs`, `agent_tool_pass/batch.rs`). What makes a batch
        // legal is that one verify pass can judge it: every call serves the
        // same goal, or touches targets that cannot affect each other.
        assert!(rules.contains("`terminal` included"));
        assert!(
            !rules.contains("runs concurrently"),
            "terminal is serial like every other tool; the prompt must not promise overlap"
        );
        assert!(rules.contains("serves the same goal or"));
        assert!(rules.contains("touches targets that cannot affect each other"));
        assert!(rules.contains("a single\n`verify:` pass judge the whole batch"));
        assert!(rules.contains("measured against the frame in front of you now"));
        assert!(rules.contains("split it"));

        // Cross-agent rules live in COMMUNICATION_PUBLIC and must not be
        // repeated in either computer file.
        let shared = communication_public_md();
        for shared_rule in ["native tool calling", "No checklists"] {
            assert!(
                shared.to_lowercase().contains(&shared_rule.to_lowercase()),
                "COMMUNICATION_PUBLIC should state: {shared_rule}"
            );
            assert!(
                !rules.to_lowercase().contains(&shared_rule.to_lowercase()),
                "AGENT.md should not restate a shared rule: {shared_rule}"
            );
            assert!(
                !details.to_lowercase().contains(&shared_rule.to_lowercase()),
                "communication.md should not restate a shared rule: {shared_rule}"
            );
        }

        // `bbox` conversion is a procedure, not a standing rule: it depends on
        // the current frame's dimensions, so it belongs with the positioning
        // steps in communication.md.
        assert!(
            details.contains("`bbox` takes pixels"),
            "communication.md should carry the bbox pixel rule"
        );
        assert!(
            !rules.contains("`bbox` takes pixels"),
            "AGENT.md should not restate the bbox pixel rule"
        );

        // Procedures live in communication.md.
        for section in [
            "## Each turn",
            "## Tool call shape",
            "## Positioning",
            "## Locating targets",
            "### Writing `target_desc`",
            "## Verify state",
            "## Scenes",
        ] {
            assert!(
                details.contains(section),
                "communication.md should carry: {section}"
            );
            assert!(
                !rules.contains(section),
                "AGENT.md should not carry the procedure: {section}"
            );
        }

        // Both reach the model, in reading order: identity → shared rules →
        // own procedures. `compose_system_prompt` owns that order.
        let body_at = full.find("# computer-use").expect("identity present");
        let public_at = full.find("# General rules").expect("shared rules present");
        let details_at = full.find("## Each turn").expect("procedures present");
        assert!(
            body_at < public_at && public_at < details_at,
            "expected AGENT.md body → COMMUNICATION_PUBLIC → COMMUNICATION.md, got {body_at} / {public_at} / {details_at}"
        );

        assert!(
            full.contains("100px"),
            "anchor distance limit must be visible"
        );

        // The overlay-label route is gone: every pointing tool takes
        // target_desc + bbox, so a prompt that still offers "a label on that
        // control" sends the model down a path that does not exist.
        assert!(
            !full.contains("a label on that control itself"),
            "stale positioning route"
        );
    }

    #[test]
    fn communication_public_includes_instruction_priority() {
        let s = rendered_communication_public_inject().expect("public comm");
        assert!(
            s.contains("Instruction priority"),
            "COMMUNICATION_PUBLIC should define instruction priority stack"
        );
        assert!(
            s.contains("[USER RULES]"),
            "COMMUNICATION_PUBLIC priority stack should mention USER RULES"
        );
        assert!(
            s.contains("Project Context"),
            "COMMUNICATION_PUBLIC priority stack should mention Project Context"
        );
        assert!(
            s.contains("Workspace = this chat's scratch dir"),
            "COMMUNICATION_PUBLIC should define workspace purpose"
        );
        assert!(
            s.contains("User-visible delivery"),
            "COMMUNICATION_PUBLIC should state that only content is user-visible delivery"
        );
        assert!(
            s.contains("not a substitute for the reply"),
            "COMMUNICATION_PUBLIC should warn tool results are not the reply surface"
        );
        assert!(
            s.contains("pointer-file://"),
            "COMMUNICATION_PUBLIC should document the workspace file link scheme"
        );
        assert!(
            s.contains("#L42"),
            "COMMUNICATION_PUBLIC should document line anchors on workspace file links"
        );
        assert!(
            s.contains("#L42-L50"),
            "COMMUNICATION_PUBLIC should document line range anchors on workspace file links"
        );
        assert!(
            !s.contains("macro milestone"),
            "COMMUNICATION_PUBLIC should not treat phase chatter as user-visible content"
        );
        assert!(
            !s.contains("Brief progress lines"),
            "COMMUNICATION_PUBLIC should not encourage per-step progress narration"
        );
    }

    #[test]
    fn coder_builtin_composed_prompt_anchors() {
        let raw = include_str!("coder/AGENT.md");
        let comm = include_str!("coder/COMMUNICATION.md");
        let agent = load_builtin_agent("coder", raw, comm).expect("load builtin coder");
        let prompt = &agent.system_prompt;
        assert!(prompt.contains("G1"), "coder should include G1 gate");
        assert!(prompt.contains("G2"), "coder should include G2 gate");
        assert!(prompt.contains("G3"), "coder should include G3 gate");
        assert!(
            prompt.contains("Scope gate"),
            "coder should include scope gate section"
        );
        assert!(
            prompt.contains("Related ≠ requested"),
            "coder should include related-vs-requested rule"
        );
        assert!(
            prompt.contains("When to delegate"),
            "coder should include explore delegation decision table"
        );
        assert!(
            prompt.contains("Hard stop"),
            "coder G2 should include read-loop hard stop"
        );
        assert!(
            prompt.contains("Delegating to the `explore` worker"),
            "coder should include delegation section"
        );
        assert!(
            prompt.contains("Parallel module exploration")
                && prompt.contains("calls in the **same turn**"),
            "coder should proactively split independent explore scopes into a parallel wave"
        );
        assert!(
            !prompt.contains("## Change impact scan"),
            "coder should not include legacy Change impact scan section"
        );
        assert!(
            !prompt.contains("Finding references and usages"),
            "coder should not include legacy Finding references section"
        );
        assert!(
            !prompt_requires_top_level_trace_section(prompt, "## Forward trace"),
            "coder should not include top-level Forward trace"
        );
        assert!(
            !prompt.contains("Exploration closure"),
            "coder should not duplicate explore impact_scan closure block"
        );
        assert!(
            prompt.contains("Scenario: production_debug"),
            "coder debugging scenario should mention production_debug"
        );
        assert!(
            prompt.contains("Scenario: skill_change"),
            "coder should include skill_change scenario playbook"
        );
        assert!(
            prompt.contains("Scenario: architecture_explain") && prompt.contains("SVG first"),
            "coder architecture_explain should prefer an SVG overview"
        );
        assert!(
            prompt.contains("G3 evidence gate"),
            "coder should include G3 evidence gate for same-turn verification"
        );
        assert!(
            prompt.contains("Unit test standards"),
            "coder should include explicit unit test standards in Check"
        );
        assert!(
            prompt.contains("When to add tests"),
            "coder should include when-to-add-tests guidance"
        );
    }

    #[test]
    fn coder_legacy_agent_archived_not_loaded() {
        let legacy = include_str!("coder/author/legacy_agent.md");
        assert!(
            legacy.contains("## Change impact scan"),
            "legacy archive should retain old section for A/B reference"
        );
        let raw = include_str!("coder/AGENT.md");
        let comm = include_str!("coder/COMMUNICATION.md");
        let agent = load_builtin_agent("coder", raw, comm).expect("load coder");
        assert!(
            !agent.system_prompt.contains("## Change impact scan"),
            "composed coder prompt must not load legacy body"
        );
    }

    #[test]
    fn explore_handoff_contract_includes_impact_map_surfaces() {
        let raw = include_str!("explore/AGENT.md");
        let comm = include_str!("explore/COMMUNICATION.md");
        let agent = load_builtin_agent("explore", raw, comm).expect("load explore");
        let prompt = &agent.system_prompt;
        assert!(
            prompt.contains("## Impact map"),
            "handoff contract should define Impact map section"
        );
        assert!(
            prompt.contains("Surfaces"),
            "handoff contract should mention Surfaces for cross-module work"
        );
    }

    #[test]
    fn communication_public_defines_delegated_task_language() {
        let s = rendered_communication_public_inject().expect("public comm");
        assert!(
            s.contains("Delegated task (worker)"),
            "COMMUNICATION_PUBLIC must say what stands in for the user's message for workers"
        );
        assert!(
            s.contains("Assigned task"),
            "the delegated branch must point at the Assigned task"
        );
        assert!(
            s.contains("No discernible language"),
            "the language rule must cover messages with no discernible language"
        );
        // The rule must stay language-agnostic: naming a concrete language biases the model.
        let rule_start = s
            .find("User-visible language (mandatory)")
            .expect("language rule");
        let rule_end = s[rule_start..]
            .find("\n- **")
            .map(|i| rule_start + i)
            .unwrap_or(s.len());
        let rule = &s[rule_start..rule_end];
        for named in ["Chinese", "English", "简体", "中文"] {
            assert!(
                !rule.contains(named),
                "the language rule must not name a concrete language (found {named:?})"
            );
        }
    }

    #[test]
    fn communication_public_expands_workspace_placeholder() {
        let vars = SessionInjectVars {
            workspace_root: "/tmp/example-workspace",
        };
        let public = rendered_communication_public_inject().expect("public inject");
        let expanded = expand_agent_prompt_placeholders(&public, &vars);
        assert!(expanded.contains("/tmp/example-workspace"));
        assert!(!expanded.contains("{{workspace_root}}"));
    }

    /// 取不到工作区时提示词要说「未绑定」，不能渲染成空代码段。
    ///
    /// 空代码段（`(path inside this session): `` `）看起来像 bug：模型既不知道
    /// 该不该信这个坐标，也不会自己去确认。
    #[test]
    fn empty_workspace_root_renders_unbound_note() {
        let vars = SessionInjectVars {
            workspace_root: "   ",
        };
        let public = rendered_communication_public_inject().expect("public inject");
        let expanded = expand_agent_prompt_placeholders(&public, &vars);
        assert!(!expanded.contains("{{workspace_root}}"));
        assert!(expanded.contains("未绑定"), "{expanded}");
        assert!(expanded.contains("pwd"), "未绑定要给自检办法: {expanded}");
        let line = expanded
            .lines()
            .find(|l| l.contains("Workspace root"))
            .expect("workspace root line");
        assert!(!line.contains(": ``"), "空占位渲染成了空代码段: {line}");
        assert!(line.contains(UNBOUND_WORKSPACE_ROOT_NOTE), "{line}");
    }

    /// 提示词里不许出现写死的绝对路径。
    ///
    /// 同一份提示词要在宿主与容器两种环境里都成立：写死 `/Users/...`、
    /// `/home/pointer/...` 这类字面量，换一种环境就是错的坐标。`~` 开头的路径允许
    /// （它按会话家目录展开），`{{workspace_root}}` 也允许（按环境注入）。
    #[test]
    fn prompt_markdown_has_no_hardcoded_absolute_paths() {
        // 容器 / 宿主 / 各平台的家目录字面量。
        const FORBIDDEN: [&str; 3] = ["/home/pointer", "/Users/", "C:\\"];
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut scanned = 0usize;
        for dir in ["src/agents", "src/tools/prompts"] {
            let walker = walkdir::WalkDir::new(root.join(dir)).sort_by_file_name();
            for entry in walker {
                let path = entry.expect("walk prompt dirs").into_path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("read prompt md");
                scanned += 1;
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                for (idx, line) in text.lines().enumerate() {
                    for needle in FORBIDDEN {
                        assert!(
                            !line.contains(needle),
                            "提示词不许写死绝对路径 `{needle}` — {rel}:{}\n  {}",
                            idx + 1,
                            line.trim()
                        );
                    }
                }
            }
        }
        assert!(
            scanned > 50,
            "只扫到 {scanned} 个提示词文件，目录结构可能变了（守卫会失效）"
        );
    }

    #[test]
    fn media_delivery_inject_non_empty() {
        let block = rendered_media_delivery_inject().expect("media delivery inject");
        assert!(block.contains("Delivering local files in chat"));
        assert!(block.contains("MEDIA:"));
        assert!(
            block.contains("`file_write` / `file_edit`"),
            "tracked writes must not default to MEDIA delivery"
        );
    }

    #[test]
    fn charts_svg_and_html_table_injects_non_empty() {
        let charts = rendered_charts_inject().expect("charts inject");
        assert!(charts.contains("Charts in replies"));
        assert!(charts.contains("chartjs"));
        let mermaid = rendered_mermaid_diagrams_inject().expect("mermaid diagrams inject");
        assert!(mermaid.contains("Mermaid diagrams in replies"));
        assert!(mermaid.contains("```mermaid") || mermaid.contains("`mermaid`"));
        let svg = rendered_svg_diagrams_inject().expect("svg diagrams inject");
        assert!(svg.contains("SVG diagrams in replies"));
        assert!(svg.contains("```svg") || svg.contains("`svg`"));
        let html = rendered_html_tables_inject().expect("html tables inject");
        assert!(html.contains("HTML tables in replies"));
        assert!(html.contains("```html") || html.contains("`html`"));
    }

    #[test]
    fn agent_def_json_includes_user_selectable() {
        let raw = include_str!("coder/AGENT.md");
        let comm = include_str!("coder/COMMUNICATION.md");
        let agent = load_builtin_agent("coder", raw, comm).expect("coder");
        assert_eq!(agent.def.ui.user_selectable, Some(true));
        let json = serde_json::to_string(&agent.def).expect("json");
        assert!(
            json.contains("userSelectable"),
            "json missing userSelectable: {}",
            json
        );
    }

    #[test]
    fn general_worker_not_registered_in_builtin_registry() {
        let reg = AgentRegistry::new();
        register_builtin_agents(&reg);
        assert!(
            reg.get("general-worker").is_none(),
            "general-worker must not be registered"
        );
    }

    #[test]
    fn general_builtin_allow_agents_excludes_general_worker() {
        let raw = include_str!("general/AGENT.md");
        let comm = include_str!("general/COMMUNICATION.md");
        let agent = load_builtin_agent("general", raw, comm).expect("load builtin general");
        assert!(
            agent
                .def
                .access_policy
                .allow_tools
                .contains(&"web_fetch".to_string()),
            "general should allow web_fetch"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"general-worker".to_string())
                .is_err(),
            "general allowAgents must not include general-worker"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"coder".to_string())
                .is_ok(),
            "general allowAgents should include coder"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"computer".to_string())
                .is_ok(),
            "general allowAgents should include computer"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"explore".to_string())
                .is_ok(),
            "general allowAgents should include explore"
        );
    }

    #[test]
    fn explore_builtin_is_a_nesting_node() {
        let raw = include_str!("explore/AGENT.md");
        let comm = include_str!("explore/COMMUNICATION.md");
        let agent = load_builtin_agent("explore", raw, comm).expect("load builtin explore");
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"explore".to_string())
                .is_ok(),
            "explore allowAgents should include explore (read-only nesting)"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"coder".to_string())
                .is_err(),
            "explore allowAgents must not include the writing coder (read-only isolation)"
        );
        for tool in ["run_subagent", "job"] {
            assert!(
                agent
                    .def
                    .access_policy
                    .allow_tools
                    .contains(&tool.to_string()),
                "explore allowTools should include {tool} to orchestrate its subtree"
            );
        }
    }

    /// off 档拼出来的 lead 提示词里不允许出现 computer——用户看不到这个能力。
    ///
    /// 这里按 `session_inner` 的真实拼装顺序复现：角色提示词 → 可委派元数据块 →
    /// 桌面委派规则块。
    #[test]
    fn off_tier_injects_no_computer_text() {
        let _data = crate::test_support::isolate_app_data_dir();
        fn lead_prompts(lead: &str, mode: ComputerDelegation) -> String {
            let agents = AgentRegistry::new();
            register_builtin_agents(&agents);
            let skills = SkillRegistry::new();
            let tools = ToolRegistry::new();
            let store = std::sync::Arc::new(crate::task_board::TaskBoardStore::new());
            crate::tools::builtin::register_all(&tools, store);
            let plan = AgentOrchestrator::build_plan(
                &agents,
                &skills,
                crate::env::process_io().as_ref(),
                &tools,
                &[],
                &AgentSkillState::new(),
                Some(lead),
                mode,
            );
            let mut out = plan.system_prompts.join("\n");
            if let Some(block) = delegatable_sub_agents_system_block(&agents, &plan.allow_agents) {
                out.push_str("\n\n");
                out.push_str(&block);
            }
            if let Some(block) = computer_delegation_block(mode) {
                out.push_str("\n\n");
                out.push_str(&block);
            }
            out
        }

        for lead in ["general", "coder"] {
            let off = lead_prompts(lead, ComputerDelegation::Off).to_lowercase();
            assert!(
                !off.contains("computer"),
                "{lead} 的 off 档提示词仍提到 computer"
            );

            let confirm = lead_prompts(lead, ComputerDelegation::Confirm);
            assert!(
                confirm.contains("### Desktop work: `computer`"),
                "{lead} 的 confirm 档应注入桌面委派规则"
            );
        }
    }
    /// 三档注入：off 什么都没有，confirm/auto 共用同一套判定规则。
    #[test]
    fn computer_delegation_block_matches_tier() {
        // 提示词按列宽换行，断言前把空白压平，否则跨行的短语匹配不到。
        fn flat(text: &str) -> String {
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        }

        assert!(
            computer_delegation_block(ComputerDelegation::Off).is_none(),
            "off 档不注入任何内容"
        );

        let confirm = computer_delegation_block(ComputerDelegation::Confirm).expect("confirm");
        let auto = computer_delegation_block(ComputerDelegation::Auto).expect("auto");
        let (confirm_flat, auto_flat) = (flat(&confirm), flat(&auto));

        // 判定规则逐字相同
        // md 文件末尾有换行，拼装时会 trim，断言也用 trim 后的片段。
        let head = COMPUTER_DELEGATION_HEAD.trim();
        let tail = COMPUTER_DELEGATION_TAIL.trim();
        assert!(confirm.starts_with(head));
        assert!(auto.starts_with(head));
        assert!(confirm.ends_with(tail));
        assert!(auto.ends_with(tail));
        assert!(
            confirm_flat.contains("unless they already declined or asked for instructions only"),
            "手动步骤的豁免条件不能丢"
        );
        assert!(
            auto_flat.contains("unless they already declined or asked for instructions only"),
            "auto 档同样保留豁免条件"
        );

        // 差异只在确认
        assert!(confirm_flat.contains("Consent for **this** task must use **`ask_user`**"));
        assert!(!auto_flat.contains("Consent for **this** task must use"));
        assert!(auto_flat.contains("**No confirmation needed**"));
        assert!(!auto_flat.contains("Ask before delegating"));

        // 去掉确认段后，两档逐字相同
        assert_eq!(
            confirm.replace(COMPUTER_CONSENT_CONFIRM.trim(), ""),
            auto.replace(COMPUTER_CONSENT_AUTO.trim(), "")
        );
    }

    #[test]
    fn effective_allow_agents_drops_computer_only_when_off() {
        let declared = vec![
            "coder".to_string(),
            "computer".to_string(),
            "explore".to_string(),
        ];
        assert_eq!(
            effective_allow_agents(&declared, ComputerDelegation::Off),
            vec!["coder".to_string(), "explore".to_string()]
        );
        assert_eq!(
            effective_allow_agents(&declared, ComputerDelegation::Confirm),
            declared
        );
        assert_eq!(
            effective_allow_agents(&declared, ComputerDelegation::Auto),
            declared
        );
    }

    /// `off` 档下 general / coder 的计划里都不能再有 computer，且列表仍有序。
    #[test]
    fn build_plan_drops_computer_when_delegation_is_off() {
        let _data = crate::test_support::isolate_app_data_dir();
        let agents = AgentRegistry::new();
        register_builtin_agents(&agents);
        let skills = SkillRegistry::new();
        let tools = ToolRegistry::new();
        let store = std::sync::Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&tools, store);

        for lead in ["general", "coder"] {
            let on = AgentOrchestrator::build_plan(
                &agents,
                &skills,
                crate::env::process_io().as_ref(),
                &tools,
                &[],
                &AgentSkillState::new(),
                Some(lead),
                ComputerDelegation::Confirm,
            );
            assert!(
                on.allow_agents.iter().any(|id| id == "computer"),
                "{lead} 在 confirm 档应能派 computer"
            );

            let off = AgentOrchestrator::build_plan(
                &agents,
                &skills,
                crate::env::process_io().as_ref(),
                &tools,
                &[],
                &AgentSkillState::new(),
                Some(lead),
                ComputerDelegation::Off,
            );
            assert!(
                !off.allow_agents.iter().any(|id| id == "computer"),
                "{lead} 在 off 档不应有 computer"
            );
            assert!(
                off.allow_agents.windows(2).all(|w| w[0] <= w[1]),
                "过滤后必须保持有序：validate 用二分查找"
            );
        }
    }
    #[test]
    fn computer_builtin_stays_a_leaf() {
        let raw = include_str!("computer/AGENT.md");
        let agent = load_builtin_agent("computer", raw, "").expect("load builtin computer");
        assert!(
            agent.def.allow_agents.is_empty(),
            "computer must stay a leaf: no allowAgents"
        );
        assert!(
            !agent
                .def
                .access_policy
                .allow_tools
                .contains(&"run_subagent".to_string()),
            "computer must not hold run_subagent"
        );
    }

    #[test]
    fn computer_builtin_can_reach_the_web() {
        // The desktop agent has to be able to look something up without
        // handing the turn back: "search for the price, then type it" is one
        // task, not two. Without these it either guesses or gives up.
        let raw = include_str!("computer/AGENT.md");
        let agent = load_builtin_agent("computer", raw, "").expect("load builtin computer");
        for tool in ["web_search", "web_fetch"] {
            assert!(
                agent
                    .def
                    .access_policy
                    .allow_tools
                    .contains(&tool.to_string()),
                "computer allowTools must include {tool}"
            );
            assert!(
                agent.def.tool_names.contains(&tool.to_string()),
                "computer toolNames must declare {tool}"
            );
        }
    }

    #[test]
    fn computer_builtin_allows_memory_session_and_ask_tools() {
        // computer 需要记忆、历史检索、定时任务和向用户提问的能力。
        let raw = include_str!("computer/AGENT.md");
        let agent = load_builtin_agent("computer", raw, "").expect("load builtin computer");
        for tool in [
            "memory",
            "session_search",
            "session_read",
            "cron_job",
            "ask_user",
        ] {
            assert!(
                agent
                    .def
                    .access_policy
                    .allow_tools
                    .contains(&tool.to_string()),
                "computer allowTools must include {tool}"
            );
        }
    }

    #[test]
    fn computer_builtin_does_not_expose_locate_element() {
        // Grounding is internal: the pointing tools locate their own target, so
        // the model has no standalone locate tool to call first.
        let raw = include_str!("computer/AGENT.md");
        let agent = load_builtin_agent("computer", raw, "").expect("load builtin computer");
        assert!(
            !agent
                .def
                .access_policy
                .allow_tools
                .contains(&"locate_element".to_string()),
            "computer allowTools must not list the removed locate_element tool"
        );
        assert!(
            !agent.def.tool_names.contains(&"locate_element".to_string()),
            "computer toolNames must not declare locate_element"
        );
    }

    #[test]
    fn general_builtin_allow_agents_includes_coder_and_computer() {
        let raw = include_str!("general/AGENT.md");
        let comm = include_str!("general/COMMUNICATION.md");
        let agent = load_builtin_agent("general", raw, comm).expect("load builtin general");
        for tool in [
            "file_read",
            "file_write",
            "file_edit",
            "file_grep",
            "file_glob",
            "file_list",
        ] {
            assert!(
                agent
                    .def
                    .access_policy
                    .allow_tools
                    .contains(&tool.to_string()),
                "general allowTools should include {tool}"
            );
        }
        for tool in [
            "skill_read",
            "skill_import",
            "session_search",
            "session_read",
        ] {
            assert!(
                agent
                    .def
                    .access_policy
                    .allow_tools
                    .contains(&tool.to_string()),
                "general allowTools should keep {tool} (load skill stays local)"
            );
        }
        assert!(
            agent
                .def
                .access_policy
                .allow_tools
                .contains(&"job".to_string()),
            "general allowTools should include job"
        );
        for skill in [
            "find-skills",
            "dev-env-setup",
            "skill-manager",
            "plugin-manager",
            "connector-manager",
            "pointer-manager",
            "agent-browser",
        ] {
            assert!(
                agent.def.default_skill_ids.iter().any(|id| id == skill),
                "general defaultSkillIds should include {skill}"
            );
        }
    }

    #[test]
    fn sub_agent_inherits_session_skills_only_for_coder() {
        assert!(crate::agents::sub_agent_inherits_session_skills("coder"));
        assert!(!crate::agents::sub_agent_inherits_session_skills("explore"));
        assert!(!crate::agents::sub_agent_inherits_session_skills(
            "general-worker"
        ));
    }

    #[test]
    fn sub_agent_skill_ids_for_coder_uses_defaults_only() {
        let _data = crate::test_support::isolate_app_data_dir();
        let coder = load_builtin_agent(
            "coder",
            include_str!("coder/AGENT.md"),
            include_str!("coder/COMMUNICATION.md"),
        )
        .expect("load coder")
        .def;
        let ids = sub_agent_skill_ids(
            &coder,
            &["find-skills".into()],
            &AgentSkillState::new(),
            &[],
        );
        assert_eq!(
            ids,
            vec![
                "agent-browser".to_string(),
                "connector-manager".to_string(),
                "dev-env-setup".to_string(),
                "find-skills".to_string(),
                "plugin-manager".to_string(),
                "skill-manager".to_string(),
            ]
        );
    }
    #[test]
    fn default_lead_agent_id_is_general() {
        assert_eq!(DEFAULT_LEAD_AGENT_ID, "general");
    }

    #[test]
    fn coder_builtin_allow_agents_includes_explore_and_general() {
        let raw = include_str!("coder/AGENT.md");
        let comm = include_str!("coder/COMMUNICATION.md");
        let agent = load_builtin_agent("coder", raw, comm).expect("load builtin coder");
        assert!(
            agent
                .def
                .access_policy
                .allow_tools
                .contains(&"web_fetch".to_string()),
            "coder should allow web_fetch"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"explore".to_string())
                .is_ok(),
            "coder allowAgents should include explore"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"general".to_string())
                .is_ok(),
            "coder allowAgents should include general"
        );
        assert!(
            agent
                .def
                .allow_agents
                .binary_search(&"computer".to_string())
                .is_ok(),
            "coder allowAgents should include computer（桌面 GUI 验证要能派）"
        );
        assert!(
            agent
                .def
                .default_skill_ids
                .iter()
                .any(|id| id == "skill-manager"),
            "coder defaultSkillIds should include skill-manager"
        );
        assert!(
            agent
                .def
                .default_skill_ids
                .iter()
                .any(|id| id == "plugin-manager"),
            "coder defaultSkillIds should include plugin-manager"
        );
        assert!(
            agent
                .def
                .default_skill_ids
                .iter()
                .any(|id| id == "connector-manager"),
            "coder defaultSkillIds should include connector-manager"
        );
        assert!(
            agent
                .def
                .default_skill_ids
                .iter()
                .any(|id| id == "agent-browser"),
            "coder defaultSkillIds should include agent-browser"
        );
        for tool in ["skill_read", "session_search", "session_read"] {
            assert!(
                agent
                    .def
                    .access_policy
                    .allow_tools
                    .contains(&tool.to_string()),
                "coder allowTools should include {tool}"
            );
        }
        assert!(
            agent
                .def
                .access_policy
                .allow_tools
                .contains(&"job".to_string()),
            "coder allowTools should include job"
        );
        assert!(
            !agent
                .def
                .access_policy
                .allow_tools
                .contains(&"skill_import".to_string()),
            "coder should not allow skill_import"
        );
    }

    #[test]
    fn resolve_skill_ids_uses_coder_defaults_only() {
        let _data = crate::test_support::isolate_app_data_dir();
        let coder = load_builtin_agent(
            "coder",
            include_str!("coder/AGENT.md"),
            include_str!("coder/COMMUNICATION.md"),
        )
        .expect("load coder")
        .def;
        assert!(agent_supports_skills(&coder));
        let ids = resolve_skill_ids(&coder, &[], &AgentSkillState::new(), &[]);
        assert_eq!(
            ids,
            vec![
                "agent-browser".to_string(),
                "connector-manager".to_string(),
                "dev-env-setup".to_string(),
                "find-skills".to_string(),
                "plugin-manager".to_string(),
                "skill-manager".to_string(),
            ]
        );
        // Parent/enabled list is ignored for UserConfigurable leads.
        let ids = resolve_skill_ids(
            &coder,
            &["find-skills".into()],
            &AgentSkillState::new(),
            &[],
        );
        assert_eq!(ids.len(), 6);
        assert!(ids.iter().any(|id| id == "skill-manager"));
        assert!(ids.iter().any(|id| id == "plugin-manager"));
        assert!(ids.iter().any(|id| id == "connector-manager"));
    }

    /// `step_summary` has one definition, in `core.md`. A Scenario module that
    /// restates the format gives the model two versions to reconcile — and the
    /// prompt is plain concatenated text, so nothing else would catch it.
    #[test]
    fn verify_scenarios_do_not_redefine_step_summary() {
        let families = [
            ("pointer_click", COMPUTER_VERIFY_POINTER_CLICK),
            ("pointer_hover", COMPUTER_VERIFY_POINTER_HOVER),
            ("scroll", COMPUTER_VERIFY_SCROLL),
            ("drag", COMPUTER_VERIFY_DRAG),
            ("input", COMPUTER_VERIFY_INPUT),
            ("modified_click", COMPUTER_VERIFY_MODIFIED_CLICK),
            ("hotkey", COMPUTER_VERIFY_HOTKEY),
            ("wait", COMPUTER_VERIFY_WAIT),
            ("clipboard", COMPUTER_VERIFY_CLIPBOARD),
            ("app_access", COMPUTER_VERIFY_APP_ACCESS),
            ("generic", COMPUTER_VERIFY_GENERIC),
        ];
        for (name, body) in families {
            assert!(
                !body.contains("### `step_summary`"),
                "{name}.md redefines the step_summary format; keep it in core.md"
            );
        }
    }

    /// Every Scenario module must be assembled with `core.md`, and the assembled
    /// prompt must carry exactly one `step_summary` section.
    #[test]
    fn verify_prompt_carries_one_step_summary_section() {
        use computer::pipeline::operation::OperationFamily;
        let families = [
            OperationFamily::PointerClick,
            OperationFamily::PointerHover,
            OperationFamily::Scroll,
            OperationFamily::Drag,
            OperationFamily::Input,
            OperationFamily::ModifiedClick,
            OperationFamily::Hotkey,
            OperationFamily::Wait,
            OperationFamily::Clipboard,
            OperationFamily::AppAccess,
            OperationFamily::Other,
        ];
        for family in families {
            let prompt = computer_verify_prompt(family);
            assert_eq!(
                prompt.matches("### `step_summary`").count(),
                1,
                "{family:?} prompt must carry exactly one step_summary section"
            );
            assert!(
                prompt.contains("`wrong_operation`"),
                "{family:?} prompt is missing the failure_cause vocabulary from core.md"
            );
        }
    }

    /// 「预期效果」这条判据属于所有场景，必须住在共用的 core.md 里；
    /// 否则每个场景各写一遍，写法一分叉就会退化回「有差异就算成功」。
    #[test]
    fn expected_effect_rule_lives_in_shared_core() {
        use computer::pipeline::operation::OperationFamily;
        assert!(
            COMPUTER_VERIFY_CORE.contains("expected effect"),
            "core.md 缺「预期效果」判据"
        );
        for family in [
            OperationFamily::PointerClick,
            OperationFamily::Scroll,
            OperationFamily::Input,
            OperationFamily::Drag,
            OperationFamily::ModifiedClick,
            OperationFamily::Hotkey,
            OperationFamily::Wait,
            OperationFamily::Clipboard,
        ] {
            let prompt = computer_verify_prompt(family);
            assert!(
                prompt.contains("expected effect"),
                "{family:?} 的提示词没带上 core.md 的预期效果判据"
            );
        }
    }

    /// `step_summary` 必须以「预期效果」开头，再写前后两帧。
    ///
    /// 只写「变了什么」时，读的人得自己反推那是不是要的变化 —— 而「有差异
    /// 就算成功」正是这个字段要挡掉的情形。字段说明和格式示例曾经一个要预期、
    /// 一个只写 before → after，模型跟着示例走，于是预期永远不出现。
    #[test]
    fn step_summary_leads_with_the_expected_effect() {
        use computer::pipeline::operation::OperationFamily;
        assert!(
            COMPUTER_VERIFY_CORE.contains("expected <X> — before"),
            "core.md 的 step_summary 模板没把预期放在最前"
        );
        assert!(
            COMPUTER_VERIFY_CORE.contains("Lead with the effect"),
            "core.md 没要求先写预期"
        );
        let click = computer_verify_prompt(OperationFamily::PointerClick);
        assert!(
            click.contains("leads with that expected effect"),
            "click 场景的说明没跟 core.md 对齐"
        );
    }

    /// 滚动量词只能出现在 scroll 场景里。core.md 是所有场景共用的，
    /// 里面放一句 `moved ~0.4 target-heights` 的示例，点击场景的 verify
    /// 就会照着写「内容上移约 0.3 target-heights」。
    #[test]
    fn scroll_measurement_vocabulary_stays_out_of_shared_core() {
        use computer::pipeline::operation::OperationFamily;
        assert!(
            !COMPUTER_VERIFY_CORE.contains("target-heights"),
            "core.md 是共用提示词，不能出现滚动量词"
        );
        let scroll = computer_verify_prompt(OperationFamily::Scroll);
        assert!(
            scroll.contains("target-heights"),
            "scroll 场景必须给出滚动量词"
        );
        for family in [
            OperationFamily::PointerClick,
            OperationFamily::Input,
            OperationFamily::ModifiedClick,
            OperationFamily::Hotkey,
            OperationFamily::Drag,
        ] {
            let prompt = computer_verify_prompt(family);
            assert!(
                !prompt.contains("target-heights") && !prompt.contains("moved ~"),
                "{family:?} 场景不该出现滚动量词"
            );
        }
    }
}

#[cfg(test)]
mod skill_allowlist_tests {
    use super::*;

    fn builtin_registry() -> crate::tools::ToolRegistry {
        let tools = crate::tools::ToolRegistry::new();
        let store = std::sync::Arc::new(crate::task_board::TaskBoardStore::new());
        crate::tools::builtin::register_all(&tools, store);
        tools
    }

    #[test]
    fn resolve_tools_narrows_policy_with_skill_allowed_tools() {
        let tools = builtin_registry();
        let policy = AccessPolicy {
            allow_tools: vec![
                "terminal".into(),
                "file_read".into(),
                "file_write".into(),
            ],
            ..Default::default()
        };
        let session_tools = vec![
            "skill_import".into(),
            "skill_read".into(),
            "Read".into(),
            "Bash(browser-use:*)".into(),
        ];
        let names = resolve_tools(&policy, &session_tools, &tools);
        assert!(names.contains(&"file_read".to_string()), "{names:?}");
        assert!(
            names.contains(&"terminal(browser-use:*)".to_string()),
            "Bash(pattern) 约束要保留: {names:?}"
        );
        assert!(
            names.contains(&"file_write".to_string()),
            "技能 allowed-tools 不能删掉基础工具: {names:?}"
        );
        assert!(
            !names.contains(&"terminal".to_string()),
            "裸 terminal 会放行任意命令，应被 pattern 条目替换: {names:?}"
        );
        // 技能工具绝不追加进 policy。
        assert!(!names.contains(&"skill_read".to_string()), "{names:?}");
    }

    #[test]
    fn resolve_tools_keeps_base_tools_when_skill_allowed_tools_are_mcp_only() {
        let tools = builtin_registry();
        crate::tools::builtin::register_skill_tools(
            &tools,
            std::sync::Arc::new(crate::skills::SkillRegistryStore::new()),
        );
        let policy = AccessPolicy {
            allow_tools: vec![
                "skill_read".into(),
                "skill_import".into(),
                "terminal".into(),
                "file_read".into(),
            ],
            ..Default::default()
        };
        let session_tools = vec![
            "skill_import".into(),
            "skill_read".into(),
            "mcp__qcc-company__get_company_profile".into(),
            "ToolSearch".into(),
            "DeferExecuteTool".into(),
        ];
        let names = resolve_tools(&policy, &session_tools, &tools);
        assert!(names.contains(&"skill_read".to_string()), "{names:?}");
        assert!(names.contains(&"skill_import".to_string()), "{names:?}");
        assert!(
            names.contains(&"terminal".to_string()),
            "技能只声明 MCP 工具时不能删掉 terminal: {names:?}"
        );
        assert!(names.contains(&"file_read".to_string()), "{names:?}");
    }

    #[test]
    fn resolve_tools_keeps_policy_when_skill_declares_no_tools() {
        let tools = builtin_registry();
        let policy = AccessPolicy {
            allow_tools: vec!["terminal".into(), "file_read".into()],
            ..Default::default()
        };
        let names = resolve_tools(
            &policy,
            &["skill_import".into(), "skill_read".into()],
            &tools,
        );
        assert_eq!(names, vec!["file_read".to_string(), "terminal".to_string()]);
    }

    #[test]
    fn resolve_tools_maps_skill_aliases_when_policy_empty() {
        let tools = builtin_registry();
        let policy = AccessPolicy::default();
        let session_tools = vec![
            "skill_import".into(),
            "skill_read".into(),
            "Read".into(),
            "Bash(browser-use:*)".into(),
        ];
        let names = resolve_tools(&policy, &session_tools, &tools);
        assert!(names.contains(&"file_read".to_string()), "{names:?}");
        assert!(
            names.contains(&"terminal(browser-use:*)".to_string()),
            "{names:?}"
        );
        assert!(!names.contains(&"Read".to_string()), "{names:?}");
        assert!(!names.contains(&"Bash(browser-use:*)".to_string()), "{names:?}");
        assert!(
            !names.contains(&"terminal".to_string()),
            "裸 terminal 不应与 pattern 并存: {names:?}"
        );
    }
}
