# 专家与技能引用机制：方案与计划

状态：方案待确认（未开始改代码）
范围：`crates/pointer-core`、`crates/pointer-server`（如涉及会话接口）、桌面端 `src/`

## 1. 目标

让 Pointer 支持「专家」体验，并把「技能/插件引用」收进同一套机制：

1. 用户选的是**专家**，不是先理解「技能 vs 插件 vs 子智能体」；
2. 专家可以引用若干技能、一个插件包、一个团队（members），并可选指定一个执行 agent；
3. 选中专家只影响**当前会话**的专家身份、技能集合、可用子智能体、插件能力，不写全局默认启用表；会话 `leadAgentId` 默认保持不变；
4. 插件里的 agent 可被专家显式指定为会话 lead，也可作为被 lead 委托的子智能体；
5. 普通用户不需要记 `/`、`@` 的语义差别，只有一个统一引用入口。

非目标（本计划不做）：

- 不做云端专家市场、付费/订阅、云端分享；
- 不重写现有 `run_subagent` / job / 子智能体会话循环；
- 不改变现有技能默认启用、企业技能同步、插件市场的既有行为；
- 不引入新的执行引擎或第二个 agent 运行时。

## 2. 目标行为基准（参考实现实测）

| 能力 | 参考实现行为 |
|---|---|
| 专家是什么 | 一个插件包，manifest 带 `expertType`（`skill｜agent｜plugin｜team`）、`agentName`、`teamInfo.leadAgent`、`agents[]`、`skills[]` |
| 专家元数据 | `id/name/profession/avatar/description/prompt/defaultInitPrompt/pluginName/expertType/agentName/source/isCloud` |
| 来源 | `builtin`（内置推荐 JSON）、`enterprise`、`custom`（我的专家）、`market`（市场 id） |
| 会话绑定 | 会话存 `expert_id/expert_marketplace/expert_runtime_identity`；有 `expertId` 时 `mode=craft`、交互模式 `expert` |
| 会话激活 | 解析专家 → 插件目录 + `agentName` → 为当前会话启用该插件、切到指定 agent，切走停用旧插件；请求头带专家标识（团队型额外带团队标识） |
| 角色提示词 | 读取插件 `agents/<agentName>.md`（团队取 `teamInfo.leadAgent`）作为专家 persona |
| 召唤前检查 | 权限/订阅检查；包缺失则下载安装、按 fingerprint 更新 |
| 选择器 | Tab：专家 / 团队 / 我的专家 / 我的团队；来源：内置 / 企业；排序：推荐 / 热门 / 最新；按名称/职业/描述搜索 |
| 专家会话展示 | 助手用 `assistantDisplayName/Profession/AvatarUrl` 展示；`defaultInitPrompt` 作为开场建议语 |
| 专家工作模式 | 独立插件提供固定片段（`agent-loop` / `interaction` / `task-management` / `result-presentation`）和工具白名单（含技能、Agent、消息等工具） |
| 插件子智能体 | `agents/*.md`（单文件，frontmatter `name/description`）注册为可委托 agent；默认由编排技能或 lead 按 `subagent_type` 调用，当前会话仍是 lead |

关键结论：四种 `expertType` 走同一条 `summon → resolve → 会话激活 → 角色 prompt` 链路，类型只决定 refs 的形态，不是四套机制。

## 3. Pointer 现状与缺口

已有基础（可直接复用）：

- 会话级 lead agent 已经存在：`Conversation.lead_agent_id` / `ConversationMeta.lead_agent_id`（`crates/pointer-core/src/models/conversation.rs:101-105, 179-183`），请求 `lead_agent_id_override` 与设置回落（`chat_service/session_inner.rs:520-530`），`AgentOrchestrator::build_plan` 解析 lead（`agents/mod.rs:763-822`）。
- Composer 已有 agent 选择器：`workers` 过滤 `role=worker && enabled && userSelectable`（`src/components/chat/Composer.vue:180-190`），`setConversationAgent` 更新会话 lead（`src/stores/chat.ts:4205`）。
- 插件装配已有 skills/agents/rules/hooks/tools/MCP：`plugins/activation.rs:32-53`、`activate_agents`（`:121-149`）、`activate_skills`（`:88-118`）；插件启用时 `auto_enable_plugin_skills` 把插件技能写入 `general` 的启用表（`chat_service/app_state.rs:1328-1360`）。
- 子智能体委托链路完整：`run_subagent` 校验 `allowAgents`（`tools/run_subagent.rs:270-309`）、独立子会话（`chat_service/sub_agent.rs`）、前后台 job。
- 技能解析入口：`resolve_skill_ids`（`agents/mod.rs:1274-1320`）、`progressive_context`（`skills/mod.rs:199-231`）。

缺口：

| # | 缺口 | 证据/影响 |
|---|---|---|
| G1 | 没有「专家」定义与目录 | 无 `ExpertDef`/专家列表 API；用户只能看到底层 agent 选择器 |
| G2 | 会话只存 `leadAgentId`，没有专家绑定 | 无法表达「专家 = agent + 技能 + 插件 + 团队」；换专家无法整体回收能力 |
| G3 | 插件激活是全局的 | `plugin_enable/disable` 改全局注册表；无法做到「仅当前会话启用专家绑定的插件」 |
| G4 | 插件 agent 形态受限 | `activate_agents` 只扫 `[agents] path` 下的**子目录 + AGENT.md**（`activation.rs:130-176`），不支持 `agents/*.md` 单文件；`load_agent_from_dir` 强制 `role=worker`（`agents/mod.rs:1117-1118`） |
| G5 | 插件 agent 默认不能当会话 lead | Composer 要求 `userSelectable`；插件 agent 需显式在 `AGENT.md` 写 `ui.userSelectable` 才出现；专家绑定也没有路径 |
| G6 | 插件 agent 默认不在委托白名单 | `resolve_tools` 只自动追加全局 MCP；插件 agent 不在 lead 的 `allowAgents` 里，`run_subagent` 会拒绝（`tools/run_subagent.rs:270-309`） |
| G7 | 没有专家工作模式片段 | 插件 rules hook 可注入规则（`activation.rs:249-315`），但没有专家级固定 prompt/工具策略 |
| G8 | 没有统一技能/插件引用入口 | 无消息级结构化引用；技能只能靠默认启用集合进入 `<available_skills>` |
| G9 | 前端没有专家选择器/身份展示 | Composer 只有 worker 下拉；消息头/助手消息没有专家头像、职业、开场建议语 |

## 4. 目标模型

### 4.1 ExpertDef（一个对象，类型只是 refs 形态）

```text
ExpertDef {
  id: string
  name: string
  profession?: string
  avatar?: string
  description: string
  prompt?: string              # 角色提示词；空则回落到 lead agent 的 system prompt
  defaultInitPrompt?: string   # 开场建议语
  refs: {
    agentRef?: string          # 可选：专家显式要求的执行 agent；缺省不改会话 leadAgent
    skillIds: string[]         # 直接引用的技能
    pluginId?: string          # 绑定插件包（其 skills/agents 按插件激活）
    team?: { leadAgent?: string, members: string[] }  # leadAgent 可选：团队编排默认 lead
  }
  source: builtin | org | custom | plugin
  enabled: bool
  order?: number
}
```

`expertType` 可由 refs 推导（`pluginId` → plugin，`team` → team，`agentRef` → agent，仅 `skillIds` → skill），UI 只用来打标签，不参与分支。

关键区分：**leadAgent 与专家是两条独立轴**。`general / coder / computer` 是执行运行时（工具、循环、权限、可委托对象），专家是角色与能力包（prompt、技能、插件、团队、展示身份）。专家引用内置 agent 只是可选项，不意味着所有专家都改写会话 lead。

### 4.2 统一解析器

```text
resolve_expert(expertId, env, registries)
  → ResolvedExpert {
      lead_agent_override?: string,  # 仅当专家显式声明 agentRef / 团队 leadAgent 时才有值
      extra_skill_ids,               # 仅本会话生效
      active_plugin_ids,             # 需要会话级激活的插件
      extra_allow_agents,            # 团队/插件 agent
      prompt_blocks,                 # 专家 prompt + 专家工作模式片段
      display: { name, profession, avatar },
      default_init_prompt,
    }
```

会话回合开始（`session_inner.rs` 调 `build_plan` 前）把 `ResolvedExpert` 合并进本轮：
- lead：若 `lead_agent_override` 有值，才覆盖会话 `leadAgentId`（仍受 `role=worker && enabled` 校验）；为空则保持会话原 lead（默认 `general` 或用户手选的 `coder` / `computer`）；
- 技能：`resolve_skill_ids` 增加 `session_extra_skill_ids`，只进本轮 `enabled_skill_ids`，不写 `agentSkillState`；
- 子智能体：`extra_allow_agents` 合并进 `AgentPlan.allow_agents`，并进入 `delegatable_sub_agents_system_block`；
- 插件：`active_plugin_ids` 走会话级激活（见 5.2）；
- 提示词：专家角色块追加在 lead 角色提示词之后、技能提示词之前，不替换 lead 提示词；专家工作模式片段紧跟其后。完整顺序见 4.2.1。

### 4.2.1 提示词加载顺序（定稿）

先澄清两个名字：
- `AGENT.md`（单数，每个 agent 目录）：YAML frontmatter 是身份/配置源（`id/name/description/role/profile/defaultSkillIds/allowAgents/accessPolicy` 等），`---` 之后的正文是角色提示词；
- `AGENTS.md`（复数，工作区项目文件）：项目上下文，不是 agent 身份。

`Active agent:` 不是第二份身份，而是 `agent_prompt()` 从 `AgentDef` 生成的运行时头（`agents/mod.rs:1365-1375`），只带 `id/name/role/profile/description` 五个字段，拼在角色提示词前。其余 frontmatter 字段不直接进提示词，分别通过技能、工具、委托块生效。子智能体对应的是 `Sub-agent:` 头（`sub_agent_prompt.rs:301-312`）。

主会话 lead 的 system prompt 按以下顺序装配。

**Cacheable（会话内稳定，作为 system 前缀）：**

1. `Active agent:` 头 —— 来自当前 `leadAgentId` 的 `AgentDef`；`agents/mod.rs:1365-1375`；
2. Lead 角色提示词 —— `AGENT.md` 正文 → `COMMUNICATION_PUBLIC.md` → `COMMUNICATION.md`（`agents/mod.rs:1003-1023`）；当前 `system_prompts[0]` 见 `agents/mod.rs:808-810`；
3. **专家角色块**（仅 `expertId` 激活时）—— 来自 `ExpertDef.prompt` 或插件 `agents/<agentName>.md`，带明确的角色覆盖声明；只覆盖 persona/角色段，不覆盖用户规则、项目上下文、安全规则、工具规则；
4. **专家工作模式片段**（仅专家激活时）—— 专家类型/模式对应的固定 workflow、交付、工具使用规则；
5. 技能提示词 —— lead 默认技能 + 会话启用技能 + 专家额外技能（`resolve_skill_ids` → `progressive_context`；`agents/mod.rs:800-811`）；
6. 会话追加块 —— 现有顺序：IM 命令块 → auto_deliver → 可委托子智能体清单（含专家 `extra_allow_agents` / 团队成员）→ computer delegation → agent instance id（`session_inner.rs:597-655`）；
7. 输出格式/交付块 —— `MEDIA_DELIVERY` → `CHARTS` → `MERMAID` → `SVG` → `HTML tables`（`prompts.rs:45-63`）；
8. 工具系统附录 `tools_system_appendix`（`single_agent_prompt.rs:86-88`）；
9. 记忆块（memory + user profile；`single_agent_prompt.rs:89-97`）；
10. `[USER RULES]`（`single_agent_prompt.rs:98-101`）；
11. 项目上下文 `AGENTS.md`（`single_agent_prompt.rs:102-110`）；
12. Computer OS 段（仅 `computer` profile；`single_agent_prompt.rs:112`）；
13. `[Environment]`（`single_agent_prompt.rs:113-114`）。

**Dynamic（每轮可变，拼在 cacheable 之后）：**

14. extensions 的 `before_main_llm_call` 块；
15. 任务板动态块（`[TASK_BOARD]`）。

`cacheable` 与 `dynamic` 最终拼成同一个 system 消息，`cacheable` 是前缀（`openai_convert.rs:168-206`）；`injected_tail` 是 API-only 消息，不属于 system prompt。

边界规则：
- 专家 `prompt` 为空：跳过第 3 步，第 4 步工作模式片段仍可注入；lead 保持原样。
- 专家显式 `agentRef` / 团队 `leadAgent`：第 1–2 步整体换成新 lead 的 AgentDef，旧 lead 提示词完全不进；第 3–4 步仍按当前专家注入；第 5 步按新 lead + 专家额外技能重新解析；第 6 步按新 lead + 专家额外 `allowAgents` 重新生成。会话公共提示词、历史、任务板、模型不换。
- 物理顺序不等于优先级：仍按 `COMMUNICATION_PUBLIC.md:5-14` 的栈（会话 → `[SESSION SCOPE]` → `[USER RULES]` → Project Context → Agent profile → optional follow-ups）。专家属于 Agent profile 层。
- 子智能体不注入专家角色块：沿用 `sub_agent_prompt.rs` 现有顺序（`Sub-agent:` 头内含角色提示词 → instance id → 可委托清单 → computer delegation → 技能 → 工具附录 → 环境 → `AGENTS.md`；dynamic 为 Assigned task / spawn depth / 任务板）。专家只通过 `extra_allow_agents` 影响可委托清单。

实现落点：不需要改 `single_agent_prompt.rs` 的装配顺序；在 `AgentOrchestrator::build_plan` 中把 `system_prompts` 从 `[agent_prompt, skill_prompts...]` 改为 `[agent_prompt, expert_role_block?, expert_workflow_blocks?, skill_prompts...]`，即插在 `agents/mod.rs:808-811` 的 `agent_prompt` 与 `skill_prompts` 之间。

### 4.3 与现有 `leadAgentId` 的关系

会话同时保留两个独立字段：`leadAgentId`（执行 agent）与 `expertId`（专家身份）。选专家默认只改 `expertId`，不改 `leadAgentId`。

- 专家 `refs.agentRef` 为空（技能型 / 插件型 / 纯团队）：保持当前 `leadAgentId`；默认 `general`，用户手动选过 `coder` / `computer` 也保留；
- 专家 `refs.agentRef` 有值（agent 型、插件 `agentName`、团队 `leadAgent`）：选择专家时把 `leadAgentId` 设为该 agent，UI 明示「本会话 lead 将切换为 X」；
- 用户手动选普通 agent：只改 `leadAgentId`，保留当前专家（角色与执行器可组合）；若专家显式要求某个 agent，则提示会覆盖或改为只切 lead；
- 退出专家：若 `leadAgentId` 是专家写入的，回落到用户选专家前的 lead（无则 `general`）；否则保持当前 lead；
- 专家绑定的插件 agent 被禁用/卸载：`build_plan` 现有回落逻辑回到 `general`（`agents/mod.rs:776-800`），前端提示专家不可用，保留历史。

## 5. 方案分档（建议先 A 后 B）

### 5.1 方案 A：专家层 + 已启用插件（最小闭环）

- 专家定义支持 builtin + 插件自带（`source=plugin`）+ org/自定义（可后置）；
- 专家绑定的插件要求**已安装且已启用**；专家负责加本会话技能、加 allowAgents、注入 prompt/展示，只有显式声明 `agentRef` 的专家才改 lead agent；
- 不引入会话级插件激活；不改插件全局生命周期；
- 可以完成：专家选择器、会话专家身份、插件 agent 作为 lead/子智能体、团队专家（成员均为已注册 agent）。

成本：后端约 4–6 人日，前端约 3–5 人日，测试 2 人日（不含自定义专家 CRUD/管理端）。

### 5.2 方案 B：会话级插件激活（对齐核心行为）

在 A 之上增加：

- AppState 增加 per-session active plugin overlay（会话 id → 插件 id 集合），支持 `activate_plugin_for_session` / `deactivate_plugin_for_session`；
- 插件未全局启用时，也能为某会话临时注册其 skills/agents/tools/MCP/hooks；切换专家/结束会话时回收，引用计数避免影响其他会话；
- 技能/agent/工具解析时叠加「全局启用 ∪ 当前会话激活」；
- MCP session 按会话启动/停止（`sync_mcp_sessions` 目前按全局 Enabled，需要拆出会话维度）；
- 插件 agent 的工具白名单在该会话内可见插件工具。

成本：后端约 6–10 人日（含 MCP/工具/hook 回收、并发会话隔离），测试 3–4 人日；前端基本复用 A 的选择器（加「引用后加载」提示）。

### 5.3 方案 C：完整对齐（含自定义/团队/管理端）

- 「我的专家」CRUD、本地/云端同步、分享（可先只做本地）；
- 团队专家：lead + members 编排、`teamInfo` 解析、成员可见性；
- 管理端专家发布、企业专家分组；
- 专家市场条目与版本。

成本：另加 8–12 人日（后端 5–7 + 前端 3–5 + admin 2–3）。

**建议**：先做 A（把统一模型、选择器、会话绑定、插件 agent 形态和团队跑通），确认交互后再做 B 的会话级插件激活；C 按是否有企业专家运营需求再排。

## 6. 工作分解

### W1 专家定义与目录（P0）

- 新增 `crates/pointer-core/src/experts/`：
  - `mod.rs`：`ExpertDef`、`ExpertRegistry`、`resolve_expert`；
  - `builtin.rs` 或 `builtin.json`：内置专家（先给 2–3 个示例：差旅报销、文档排版、研发团队）；
  - 来源加载：builtin、插件 manifest（`source=plugin`）、`~/.pointer/experts/{system,user}/<id>/expert.json`（可后置到 C）。
- 插件 manifest 扩展（`plugins/manifest.rs`）：`expertType`、`agentName`、`teamInfo { leadAgent, members }`、`experts` 目录（`SKILL.md` 形态）。
- 后端 API：`GET /api/experts`、`GET /api/experts/:id`（先只读；CRUD 留 C）。
- 测试：定义解析、refs 归一化、类型推导、缺失 agent/plugin 的报错。

验收：能列出内置专家与插件自带专家；`resolve_expert` 输出稳定的 `ResolvedExpert`。

### W2 会话级专家绑定与解析（P0）

- `conversation_store`：`conversations` 增加 `expert_id`（`SCHEMA_VERSION` 28 → 29，`conversation_store/mod.rs:42` 及迁移）；`Conversation`/`ConversationMeta` 增加 `expertId`（`models/conversation.rs`）。
- `chat_service/session_inner.rs`：回合开始读取 `expertId` → `resolve_expert` → 合并专家技能、allowAgents、prompt、插件；仅 `lead_agent_override` 有值时覆盖会话 lead；
- `agents/mod.rs`：`resolve_skill_ids` 增加会话级 extra skills 参数；`AgentPlan` 增加 `expert_id` / `expert_display` / `expert_prompt`；
- `run_subagent` 校验：`extra_allow_agents` 纳入合法目标；团队成员按现有 worker 校验；
- 切换专家：更新会话 `expertId`；仅当新专家声明 `agentRef` 时更新 `leadAgentId`；清空会话级技能/插件覆盖；旧插件回收（B 阶段）。
- 测试：选技能型专家 → lead 不变、技能/allowAgents 变化；选 agent 型专家 → lead 切换；退出专家恢复选专家前的 lead；插件 agent 不可用时回落 general。

验收：同一会话切换专家后，系统提示、技能目录、可用子智能体、助手展示身份都随专家变化，且不污染 `agentSkillState`。

### W3 插件 agent 形态与委托对齐（P0/P1）

- `plugins/activation.rs` / `agents/mod.rs`：
  - 支持 `agents/*.md` 单文件（frontmatter `name/description`，正文为 system prompt），兼容现有 `agents/<dir>/AGENT.md`；
  - 插件 agent 默认 `role=worker`、`enabled=true`；`ui.userSelectable` 缺省按专家绑定/插件声明决定；
  - 解析 `experts/<name>/SKILL.md` 为专家技能。
- 插件 agent 可被显式声明 `agentRef` / `agentName` 的专家设为 lead；作为子智能体时自动加入当前会话 `allowAgents`（方案 A：插件已启用；方案 B：会话激活）；
- 插件工具/MCP 对插件 agent 的可见性：按 agent manifest 的 `toolNames` / 插件作用域解析，必要时补 `resolve_agent_tools`。
- 测试：单文件 agent 加载、插件 agent 作为 lead、作为 run_subagent 目标、禁用插件后回落。

验收：插件包里的 agents 可被专家和 lead 使用。

### W4 前端专家界面（P0）

- 专家选择器：复用/扩展现有 agent picker（`Composer.vue:180-190`、`src/lib/agentUi.ts`），增加「专家」分组/入口；展示头像、名字、职业、简介、标签；支持搜索；Tab 先做「专家 / 团队」，我的专家留 C；
- 会话头部/消息：显示专家头像、名字、职业；助手消息身份按专家显示（需要后端 stream/session 事件带 `expertDisplay`）；
- 空会话开场：`defaultInitPrompt` 作为建议语 chip；
- 专家切换/退出：切回普通 agent 时清空 `expertId`；
- i18n、Vitest 覆盖选择器与状态切换。

验收：普通用户只选专家即可开始会话；界面上不再要求理解技能/插件/子智能体区别。

### W5 统一引用入口与显式引用（P1）

- Composer 单一入口（「+ 引用」或 `/`，不再区分 `/` 与 `@`）：分组列出 技能 / 插件 / 专家 / 子智能体 / 文件；
- 消息结构化引用 `referencedExperts/referencedSkills/referencedPlugins`（或统一 `mentions[]`）；
- 后端本轮解析：技能引用注入 `SKILL.md` 或加入本轮技能集合；插件引用走方案 B 会话级激活；专家引用等价于临时选专家（仅本轮或切会话，需确认交互）；
- `<available_skills>` 支持「可点名但未启用」的 name-only 技能（可选，先做引用解析）；
- 测试：引用不写持久启用表、跨轮不残留、权限/未安装提示。

验收：不默认启用的技能/插件可被用户点名使用，且只影响当前会话/当前轮。

### W6 自定义/企业专家与管理端（P2，按需）

- 「我的专家」CRUD：选基础 agent/插件 + 技能 + prompt + 头像 + 开场语；
- org 专家同步（复用 `org_sync` 模式）；
- 管理端专家管理/发布；
- 专家版本、启用/停用、可见范围。

验收：管理员可发布企业专家；员工在专家选择器看到并选用。

## 7. 里程碑与工作量（估算，单位：人日）

| 里程碑 | 内容 | 后端 | 前端 | 测试 | 合计 |
|---|---|---|---|---|---|
| M0 | 方案确认 + 数据模型/接口契约 | 1 | 0.5 | 0.5 | 2 |
| M1 | W1 + W2（专家目录、会话绑定、解析器） | 4–6 | 1 | 2 | 7–9 |
| M2 | W3 + W4（插件 agent、选择器、身份展示） | 3–5 | 3–5 | 2 | 8–12 |
| M3 | 方案 B：会话级插件激活 + MCP/工具回收 | 6–10 | 1–2 | 3–4 | 10–16 |
| M4 | W5 统一引用入口 | 2–4 | 2–4 | 1–2 | 5–10 |
| M5 | W6 自定义/企业专家/管理端 | 5–7 | 3–5 | 2 | 10–14 |

说明：
- M1–M2 按方案 A 即可交付可用闭环；
- M3 是「会话级切换插件」的核心差异，成本主要在插件工具/MCP/hooks 的会话隔离与回收；
- 估算不含云端市场/付费。

## 8. 测试与验收

- 单元测试：`ExpertDef` 解析、`resolve_expert`、会话 extra skills、`allowAgents` 合并、插件单文件 agent 加载、禁用回落；
- 集成/端到端：选专家 → 发消息 → 断言 system prompt/技能目录/工具白名单/子智能体委托；切换专家/退出专家；重启后会话 `expertId` 恢复；
- 前端：Composer 专家选择器、会话身份展示、开场建议语；
- 回归：现有内置 agent、插件技能自动启用、企业技能同步、`run_subagent` 行为不变。

## 9. 风险与未决问题

已定（2026-12-22）：
- 专家 `prompt` 追加在 lead 角色提示词之后、技能提示词之前，不替换 lead 提示词；完整顺序见 4.2.1。
- 专家 `prompt` 为空时跳过专家角色块，lead 提示词保持原样。

未决：
1. **先做哪一档**：建议先做方案 A 的 M1 + M2（专家目录/会话绑定 + 插件 agent/选择器/身份展示）；也可先只做 M1 验证数据模型和提示词链路。
2. **专家工具策略**：专家是否可声明工具白名单？若声明，建议与 lead 工具集取交集（只收窄、不扩权）；是否允许专家扩权需要明确。
3. **插件专家格式**：Pointer 用 `pointer-plugin.toml`；是扩展它并支持 `experts/` 目录，还是同时兼容外部 `plugin.json` 包格式？
4. **`/` 与 `@`**：已确认对普通用户收成单一入口；高级用户是否保留 `/技能名` 快捷输入待定（W5，不阻塞 M1/M2）。
5. **专家是否可跨轮保持**：建议会话级保持，退出专家才恢复 general；需确认会话表写入 `expert_id` 的持久化行为。
6. **会话级插件激活的隔离（方案 B）**：插件 hooks（`PluginRulesHook` 注入 `injected_tail`）、MCP session、sidecar 工具注册都是全局的；需要明确「按会话过滤」还是「引用计数激活 + 按会话可见」，后者改动更大（不阻塞 A）。
7. **插件 agent 的 `role` 约束**：`agents/mod.rs:1117-1118` 只允许 `worker`；当前建议保持 `role=worker`，由 `lead_agent_id` 选它，不改 role 约束；需确认是否接受。

## 10. 参考证据（Pointer 现有实现）

- `crates/pointer-core/src/models/conversation.rs:101-105`（`lead_agent_id`）
- `crates/pointer-core/src/chat_service/session_inner.rs:520-530, 633`（lead 解析与 `build_plan`）
- `crates/pointer-core/src/agents/mod.rs:763-822, 1274-1320`（`build_plan`、`resolve_skill_ids`）
- `crates/pointer-core/src/plugins/activation.rs:32-53, 88-149`（插件装配、skills/agents 激活）
- `crates/pointer-core/src/plugins/manifest.rs:53-55`（`PluginDirRef`）
- `crates/pointer-core/src/chat_service/app_state.rs:1276-1413`（插件 enable/disable/uninstall）
- `crates/pointer-core/src/tools/run_subagent.rs:270-309`（`allowAgents` 校验）
- `crates/pointer-core/src/conversation_store/mod.rs:42`（`SCHEMA_VERSION = 28`）
- `src/components/chat/Composer.vue:180-190, 1294`（agent 选择器）
- `src/stores/chat.ts:4205`（`setConversationAgent`）
