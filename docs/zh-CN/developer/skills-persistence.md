# Skills 启用状态与加载范围

[English](../../en/developer/skills-persistence.md) | 简体中文

## 目录与可变性（Hermes 对齐 + Pointer 扩展）

| 层级 | 路径 | 来源 | 修改方式 |
|------|------|------|----------|
| **用户库** | `{home}/.pointer/skills/user/`（沙箱 guest：`/home/pointer/.pointer/skills/user/`） | `skill_import`、外部一键导入、coder 子 agent 编辑；控制面 `library=user` 下发；可「技能目录」建项目打开 | **`run_subagent` → coder**（`file_*`）；**`skill_import`** 仅安装 |
| **企业库** | `{home}/.pointer/skills/org/` → 软链 `{app_data}/org-skills/`（容器另 `:ro` 叠挂同路径） | 控制面 `library=org` sync | ❌（策略只读） |
| **系统库** | `{home}/.pointer/skills/system/` → 软链 `{app_data}/skills/`（容器另 `:ro` 叠挂同路径） | 安装树 / 共享系统技能 | ❌ |
| **兼容库** | `~/.agents/skills/` | 仅未绑定会话时的探测/导入源；**绑定后不是会话根** | ❌（`skill_import` 复制到用户库后可由 coder 改） |

绑定会话后的扫描顺序：`skills/user` → `skills/org` → `skills/system`（见 `skill_roots`）；同名 id 以先扫描到的为准。企业插件对称：`{app_data}/org-plugins/` → `{home}/.pointer/plugins/org/`。

系统库同步规则（与 Hermes 同型）：

- 安装/更新时写入 `{data_dir}/skills/.bundled_manifest`（`name:sha256`）
- 本地 hash 与 manifest **一致** → 可拉取新版本
- **不一致** → 视为已修改，跳过覆盖

用户库元数据：`{home}/.pointer/skills/.usage.json`（`agentCreated`、`pinned` 等；绑定会话后相对用户 home）。

## 首次启动：外部 Skills 探测

**仅首次**（`~/.pointer/external_skills_probe_done` 不存在时）扫描：

| 来源 id | 目录 |
|---------|------|
| codex | `$CODEX_HOME/skills` 或 `~/.codex/skills` |
| claude | `~/.claude/skills` |
| openclaw | `~/.openclaw/skills` |
| hermes | `~/.hermes/skills` |

若存在尚未载入 Pointer 的 Skill，客户端/Web 弹窗询问是否 **一键导入** 到 `~/.pointer/skills/`。拒绝或导入完成后写入 marker，不再重复探测。

**注意**：运行时 **不再** 自动挂载 Codex/Hermes 等外部目录；仅通过首次导入或手动 `skill_import` 进入用户库。

## 唯一启用状态：`agentSkillOverrides`

已启用技能按 agent 保存在 **`user_settings.json`** 的 `agentSkillOverrides`（`agentId → skill ids`）。

| 操作 | 行为 |
|------|------|
| 技能库勾选/取消 | `skills.toggleForAgent` → `saveUser({ agentSkillOverrides })` |
| 应用启动 | `settings.load` 后 `skills.initEnabledFromUserSettings()`（仅迁移遗留字段） |
| `skill_import` + `auto_enable` | 写入当前 lead 的 `agentSkillOverrides[leadId]` 并推送 `skills_updated` |
| 外部一键导入 | `import_external_skills` → 用户库 + `reload_meta` |

遗留字段 `enabledSkillIds` **不再参与运行时 resolve**；若存在且尚无 `general` override，启动时迁移到 `agentSkillOverrides.general`。

`Conversation.skillIds` 为历史字段，**不再**作为启用状态来源。

## 磁盘有 ≠ 已启用

| 层 | 位置 | 作用 | 谁写入 |
|----|------|------|--------|
| 文件 | `~/.pointer/skills/{name}/` | `skill_read` 按磁盘解析（不看启用清单） | coder `file_*`，或 `skill_import` |
| 启用清单 | `agentSkillOverrides[leadId]` | 进入 `<available_skills>`、自动匹配 | `skill_import(auto_enable)` 或设置页勾选 |

两层都要有才会被自动匹配。zip 重导入会覆盖用户库副本并计入 `imported`。override 不做存在性校验，未安装的 id 在索引里标「未安装」。

## 运行时解析（唯一链路）

```
effective = agentSkillOverrides[agentId] ?? defaultSkillIds
effective = merge missing bundled ids from defaultSkillIds
```

`accessPolicy.allowSkills` / `denySkills` 为遗留字段，**运行时不再过滤**。技能边界只由 `defaultSkillIds` + 用户 override 决定。

入口（APP / Web / IM / Cron / Webhook）**不携带** skill 列表；`run_chat` 在 overrides 为空时从 `user_settings.agentSkillOverrides` 加载。

- **单智能体**：lead 为 **`general`** / **`coder`** 时按上式注入。
  **general** 可 **`file_*`** + **`skill_import`**；何时本地写、何时
  **`run_subagent(coder)`** → 见 `run_subagent` 工具提示词 **`coder`** 小节
  （唯一来源）。**coder** 仅 **`skill_read`** + **`file_*`**。
- **子 Agent**：**coder** 用自身 `defaultSkillIds`（经同一链路）；**self fork** 用 `inheritsFromParent`（父已解析列表）。其他子 Agent 通常不加载 skill。

升级补全：resolve 时把 agent `defaultSkillIds` 中仍属 bundled 的 id 补进 stale override（例如旧 coder override 漏掉 **`skill-manager`**）。前端 `ensureSystemSkillsEnabled` 只做同逻辑的 **持久化**，让设置页勾选与运行时一致。

## Curator 与 Self-improvement

| 机制 | 范围 | 触发 |
|------|------|------|
| **Self-improvement review（P3）** | 记忆 / 用户画像 | `memoryNudgeInterval`（skill 自动改写已禁用） |
| **Curator（P5）** | 用户库 stale 标记 / 归档 | 周期（无 LLM 改写） |

系统库 skill 在 API 中 `provenance: "system"`、`mutable: false`。`.agents/skills` 来源为 `provenance: "external"`、`mutable: false`。

## 内置技能

仓库 `skills/` 随应用打包；启动时同步到 **`{data_dir}/PointerApp/skills/`** 并登记 manifest。

**Agent 默认**：见各 agent `AGENT.md` 的 `defaultSkillIds`（与 bundled 对齐）。`general` 默认包含全部内置 skill。

**Office 技能（docx / xlsx / pptx / pdf）** 不随仓库打包，按需从上游
[anthropics/skills](https://github.com/anthropics/skills)（MIT，含 `SKILL.md` 与 `scripts/`）
安装，见 `skills/find-skills`。不要在本仓库手写精简版，也不要把它同步进打包目录 `skills/`。

## 进程内注册表隔离（对照磁盘用户设置）

| 项 | 磁盘 | 内存 | 约定 |
|----|------|------|------|
| `user_settings` / 启用清单 | 每用户文件 | **无进程缓存**（按 uid 读盘） | 已对齐 |
| 技能目录 `SkillRegistry` | 每用户树 + 共享 org/system | **`SkillRegistryStore` 按 `user_key` 分桶** | 禁止全局单例互相覆盖 |
| 外部智能体 `AgentRegistry` | 每用户 `agents/` | **`AgentRegistryStore` 按 `user_key` 分桶** | 同技能 |
| 插件发现 `PluginRegistry` | 每用户树 | 已按 session scope 分桶 | 装配写入**当前用户**的 skill/agent 桶 |
| Share / 平台默认模型 | 共享 | 共享 | 保持 |
| `ToolRegistry` / MCP | — | 进程级工具面 | **后续**：按用户或会话视图（本票不改） |

uid 解析与 `load_user_settings` 相同：`current_session_user_id` 优先，否则平台登录身份。

## 设置页列表（APP / Web）

运行时发现根是**当前绑定用户**的
`{home}/.pointer/skills/{user,org,system}`（见用户目录隔离）。
进程启动时的 `reload_meta` 尚无用户环境——**不得清空**该用户桶内已有外部技能；
设置页打开时 `skills_for_ui` 在 `bind_settings_user_env` 后**始终**再扫**当前用户**那一桶
（仅靠 builtins 的 `list()` 非空不足以触发补扫，否则 org/system 会一直空）。

系统 / 企业技能对所有用户是同一棵共享树：用户 home 下用**软链**指向
`{app_data}/skills` 与 `{app_data}/org-skills`；Docker / remote 沙箱再把
这两棵树 `:ro` 叠挂到 guest 同名路径。沙箱仍在跑时，宿主上的叠挂点可能
带 `deny delete` ACL，软链替换会失败——此时设置页 LocalEnv 把共享树
**叠挂进 PathMap**，列表仍与沙箱一致（不依赖每用户拷贝）。

`skill_read` 读资源（非 `SKILL.md`）必须走会话 IO（`path_is_file_in_session` /
`read_text_in_session`），不能用宿主 `fs`：沙箱里 `skill.source` 是 guest
路径，宿主机上对应的是空叠挂点。

设置页 `list` / `reload-meta` / zip 导入必须经
`AppState::skills_for_ui` / `import_skill_zip_for_ui`
（内部 `bind_settings_user_env`），APP（Tauri）与 Web（server）共用，
否则界面会显示「全部 0 / 没有匹配的技能」。

## 实现入口

- `crates/pointer-core/src/skills/store.rs` — `SkillRegistryStore`（按 `user_key`）
- `crates/pointer-core/src/agents/store.rs` — `AgentRegistryStore`（按 `user_key`）
- `crates/pointer-core/src/tools/skill.rs` — `skill_read` / `skill_import` 调用时按会话 uid 取桶
- `crates/pointer-core/src/agents/mod.rs` — `resolve_skill_ids` / `sub_agent_skill_ids`
- `crates/pointer-core/src/chat_service/session.rs` — 从 settings 加载 overrides
- `crates/pointer-core/src/chat_service/app_state.rs` — `skills()` / `skills_for` / `skills_for_ui` / `bind_settings_user_env`
- `crates/pointer-core/src/skills/provenance.rs` — manifest、mutable 判定
- `crates/pointer-core/src/skills/external.rs` — 用户树加载、bundled sync
- `crates/pointer-core/src/skills/external_probe.rs` — 首次外部探测与导入
- `crates/pointer-core/src/skills/curator.rs` — 用户库保洁
- `src/components/skills/ExternalSkillsImportModal.vue` — 首次导入弹窗
