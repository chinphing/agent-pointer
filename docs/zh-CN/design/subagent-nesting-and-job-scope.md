# 子 Agent 嵌套（多节点 + 树化渲染）与后台 job 作用域（子树）

> 状态：**批次 A–E 全部落地**（§5 实施队列）：§3 job 作用域（`3b0782e0`）、§4 ask_user 顶部条（`e0cec02c`）、§2.5 UI 树化（B）、§2.3 / §2.4 节点矩阵与深度统一（C）、§2.7 扇出护栏（D）、§6 子 agent 正文（E）。
> §1 是批次 C 之前的实测基线，保留作对照；提示词与文档回更见 §2.12 与 §5 的落地记录。实现以仓库代码为准。
> **§7（2026-10-04 新增）**是**缺口 F：归属渲染** —— P0 选择器已落地在分支 `feat/subagent-turn-spawn-tree`（未提交），P0.1–P5 待排期；同一份 `agentTrace` 的持久化侧审计见 `conversation-payload-write-amplification.md`。
> **回更说明（2026-10-05）**：§2.7 / 批次 D 记录里的 `maxChildrenPerAgent`「默认 8，clamp 1–32」是**当批次落地时**的口径，保留不改；该字段的上限此后已改为动态 **`clamp(CPU 逻辑核数 × 10, 32, 100)`**（下限 32、硬顶 100），**默认值 = 上限**，并移出调试字段名单（普通用户偏好，GET/PUT round-trip）。

## 0. 决策台账

| 编号 | 决策 | 状态 |
|------|------|------|
| **D-3** | `job` 的四个动作只作用于**当前 agent 及其子 agent**启动的任务（owner chain） | ✅ 已落地（`3b0782e0`，§3） |
| **D-1** | 嵌套节点集合放开为 **coder / general / explore** 三类 | ✅ 已定（§2.3，按建议值） |
| **D-2** | 孙 agent 结果**只回直接父层** | ✅ 已定（§2.6，现状已满足 + 固化） |
| **D-A1…A6** | general 走 self fork / explore 不派写型 / 父帧显示子任务数 / 根槽提升 / 深度 2 / 扇出 8 | ✅ 已定（§2.11，均按建议值） |
| **D-A7** | self fork 在 UI/日志上与真 worker 区分 | ✅ 已定（纳入 P2） |
| **D-C1…C3** | ask_user 条：挂载位置 / 多 pending 处理 / 2s 计时起点 | ✅ 已落地（§4.6）；**D-C1 于 2026-10-01 反转**：由对话区顶部改为输入框上方（与后台任务条同一位置） |
| **D-F1** | 归属是**数据关系**（`parentToolCallId`），渲染不再按消息局部配对；折叠只决定「画不画」，不决定「有没有」 | ⏳ P0 已落地（`feat/subagent-turn-spawn-tree`），P0.1–P5 待排期（§7） |

---

## 1. 现状证据（批次 C 之前的基线，保留作对照）

### 1.1 嵌套已开启，但只有一条链

| 事实 | 证据 |
|------|------|
| 默认最大嵌套深度 = **2**（不是 1） | `models/settings.rs:1468` `default_max_sub_agent_spawn_depth() -> 2`；平台默认同 `:2407` |
| 深度门控 | `tools/run_subagent.rs:81` `validate_spawn_depth`、`:112` `can_spawn_subagents(depth < max)` |
| 子 agent 能否再委派 | `chat_service/sub_agent_prompt.rs:67` `resolve_subagent_spawn_capability` → `Registered / SelfOnly / None`；`:215-217` Snapshot（self fork）剥掉 `run_subagent` |
| 当前可达嵌套链 | `general.allowAgents=[coder, computer, explore]`（`agents/general/AGENT.md:15`）→ `coder.allowAgents=[explore, general, computer]`（`agents/coder/AGENT.md:14`）→ `explore` 无 `allowAgents`、`computer` 为叶子 |
| 目标必须 `role == "worker"` | `tools/run_subagent.rs:263-272` |
| `general-worker` 已于 2026-07 删除，由 `general → self` 替代 | `agents/mod.rs:1613-1621`、`:1623-1660` 两条"必须不存在"断言 |

### 1.2 嵌套过程不可见的根因链（缺口 A）

1. 子路径派发把**父 worker 本轮 scoped 消息 id** 当 `message_id`：`agent_tool_pass/dispatch/subagent.rs:200`（`parent_spawn_depth = sub_cfg.spawn_depth`），而 `sub_cfg.message_id = round_message_id`（`chat_service/sub_agent.rs:628`）。
2. 嵌套 spawn 用它发 `AgentStep`：`chat_service/run_subagent_delegation.rs:507`；`build_subagent_trace`（`:1226`）把同一 id 写进 `trace.anchor_message_id`，`depth = child_spawn_depth`。
3. 前端 `handleAgentStep`（`src/stores/chat/streamHandlers/agentHandlers.ts:21`）→ `findMessage`（`src/stores/chat.ts:3144` 会命中 `scopedStore.findRow`）→ 孙 trace 被挂到**父 worker 的 scoped 行**。
4. `SubAgentFrame.vue` 模板只渲染 `ToolCallRow` / `RawWirePanel` / 压缩标记（`:445-505`），**没有渲染 scoped 行 `agentTrace` 的分支** → 孙 agent 的思考 / 工具行 / 正文无组件读取。

### 1.3 深度语义有两套（缺口 B）

| 路径 | 深度来源 | 结果 |
|------|----------|------|
| 并行 wave（`self` / `explore`） | `dispatch/subagent.rs:98-105`：`max_spawn_depth.max(trace_depth)` | self fork **不吃深度**（注释写明 "UI nesting only"） |
| 普通委派（`run_subagent_delegation.rs:1330` 一带） | `validate_spawn_depth(parent, max)` | 真实消耗深度 |

两条路径对同一个 `self` fork 的深度判定不一致。

### 1.4 实测基线（用户本机会话 `807e1411`，lead = `general`）

| 观察 | 数据 |
|------|------|
| 实际嵌套深度只有 **2** | scoped 行：depth 1 = 3250 行，depth 2 = 9337 行，**无 depth ≥ 3** |
| 各层 agentId | depth 1 = `coder`(1330) + `general`(48)；depth 2 = **`coder` 只有一种** |
| `explore` 从未出现 | depth 1/2 均无 `explore` 行 |
| 深层锚点 | depth 2 的 `anchorMessageId` = depth 1 的 scoped 行 id（不是 lead 消息） |
| 深度拒绝 / self 不可用 | 日志中 `spawn depth limit` = 0 次，`self-fork execution unavailable` = 0 次 |

结论：真实链路是 **`general`(lead) → `coder`(depth 1, 注册) → `coder`(depth 2, self fork)**；
depth 1 的 48 行 `general` 是 **lead 自己的 self fork**。

**为什么看起来是"coder → coder → coder"**：self fork 继承父的 `AgentDef`
（`run_subagent_delegation.rs:487-492` `def_for_trace = &snapshot.def`；`:766` role = `snapshot.def.id`），
`build_subagent_trace` 写 `agent_id = def.id`、`name = def.name` → **fork 与真 coder 同名同 id，UI/日志无法区分**。

**为什么是 `self` 而不是 `explore`**：

1. `agentId: "self"` 在 `validate_run_subagent_target` **提前返回**，不校验 `allowAgents`（`tools/run_subagent.rs:239-241`）；
2. `coder.allowAgents = [explore]`，而 `explore` 只读 → coder 想要"另一个能写代码的 agent"只有 `self` 一条路；
3. 工具文档把 self fork 定位为"独立实现切片"（`tools/prompts/run_subagent.md`），模型照着用。

**为什么当时最多两层**（批次 C 已改，见 §5）：当时 self fork 被剥 `run_subagent`（`sub_agent_prompt.rs:221`）+ `allow_agents = []`（`:228`），因此到不了第三层。

**顺带发现的路径不一致**：串行委派路径对 `self` 是硬错误
（`run_subagent_delegation.rs:1326-1334` "self-fork execution is not available in this implementation stage"），
而 wave 路径（含**单条** `self`/`explore` 调用，`agent_tool_pass/mod.rs:518`）会执行它；
且 wave 路径对 self 用 `max_spawn_depth.max(trace_depth)` 绕过深度。两条路径语义不一致（§2.4 统一）。

### 1.5 job 作用域已落地（P1，与 §2 的协同基础）

- `JobRecord.owner_chain`（`job_supervisor.rs:109`）+ `JobCaller`（`:154`）+ `visible_to`（`:136`）：lead 看全部；实例看 `owner_chain` 含自己的任务。
- 子实例链 = `issuer_chain + [own instance_id]`（`run_subagent_delegation.rs:504-511`、`:1574-1581`），job 以 `issuer_chain` 注册（`:789`）。
- **由此，嵌套后台任务的结果路由已经自洽**：父实例（及所有祖先、以及 lead）都能 `await` 子任务；后台 worker 不会等到自己（自己那条 job 由父发起，链里不含自己）。

---

## 2. 问题 1 新方案：多节点嵌套 + 树化渲染

### 2.1 目标

| # | 目标 | 判定 |
|---|------|------|
| G1 | **coder / general / explore 三类都可作为嵌套节点**（可被委派、可再委派） | 受深度 + 各自 `allowAgents` 门控 |
| G2 | **任意深度的执行过程在 UI 可见**（思考、工具行、正文、状态） | 树化渲染，帧内递归 |
| G3 | **孙结果只回直接父层**，父层综合后再 handoff | 现状已满足，加回归固化 |
| G4 | **嵌套不放大并发**：深层 worker 不占新根槽 | 沿用 `worker_needs_root_slot(depth<=1)` |
| G5 | **成本有硬上界**：深度上限 + 扇出上限 | 新增扇出护栏 |

非目标：worktree / 云 VM 隔离；跨会话嵌套树；无限深度；崩溃后恢复子线程。

### 2.2 缺口清单（相对目标）

| 缺口 | 内容 | 本方案对应 |
|------|------|-----------|
| A | UI 只渲染一层，深层过程不可见（§1.2） | §2.5 |
| B | `self` fork 曾是 leaf → `general` 无法作为嵌套节点；且深度有两套语义（§1.3） | §2.3 / §2.4（✅ 已落地，见 §5） |
| C | 节点集合被写死成单链（只有 coder→explore） | §2.3 |
| D | 扇出无上限（深度是唯一护栏） | §2.7 |
| E | 嵌套后台任务的交付规则没写进提示词（P1 已给出机制） | §2.6 |

### 2.3 节点矩阵（待确认 D-A1 / D-A2）

| 节点 | role / profile | 现状 allowAgents | 目标 allowAgents（建议） | 可后台 |
|------|----------------|------------------|--------------------------|--------|
| `general`（lead，depth 0） | lead | `coder, computer, explore` | 同左 | — |
| `coder`（depth ≥1） | worker | `explore, general, computer` | 同左；`computer` 始终前台 | ✅ 默认后台（`computer` 除外） |
| `explore`（depth ≥1） | worker | 空 | `explore`（建议；不含 coder，见 D-A2） | ✅ 默认后台 |
| `computer` | worker | 空 | 保持 leaf（桌面权限不可嵌套） | ❌ 始终前台 |

**`general` 如何进入嵌套链——两条路径：**

| | 路径 1（推荐） | 路径 2（备选） |
|---|---|---|
| 做法 | `general` 的子形态 = `agentId: "self"` fork；让 fork **可再委派** | 重新注册 worker 形态的 general（`general-worker`） |
| 改动 | `SelfForkSnapshot` 带 `allow_agents` 快照；Snapshot 不再无条件剥 `run_subagent`；`SubAgentSpawnCapability` 增 `SelfFork` 档 | 新增 `agents/general-worker/AGENT.md`；`general.allowAgents` 加它；删两条"必须不存在"断言 |
| 优点 | 不新增 agent id；与 2026-07 "self fork 替代 general-worker" 决策一致；lead 语义不变 | `agentId` 字面量与用户表述一致；fork 语义不动 |
| 代价 | 推翻"self fork 必为 leaf"（提示词/工具文档要回更）；深度 hack 必须一起修（§2.4） | 与 2026-07 决策相反；要回答"何时用 general-worker、何时用 self" |

> 若选路径 2，`general` 这个 id 与 lead 冲突，只能叫 `general-worker`（或其它 worker 名）。

### 2.4 深度语义统一（缺口 B）

- 统一为 **"每个 agent 实例消耗一层真实深度"**：`child_spawn_depth = parent_spawn_depth + 1`，上限 `maxSubAgentSpawnDepth`。
- 删掉 wave 路径的 `max_spawn_depth.max(trace_depth)` 逃生（`dispatch/subagent.rs:98-105`），两条路径都走 `validate_spawn_depth`。
- `AgentTrace.depth` 与真实深度一致 → UI 缩进直接用它，不再依赖"UI nesting only"的语义。
- 深度上限：默认 **2**（保持），设置项可配 1–4。`general → coder → explore` 恰好 2 层。

### 2.5 UI 树化渲染（缺口 A，核心）

#### 数据

| 字段 | 位置 | 语义 |
|------|------|------|
| `AgentTrace.parent_trace_id: Option<String>`（新增） | `models/message.rs:124` | 父实例的 traceId；lead 直系为 `None` |
| `AgentTrace.depth`（已有） | 同上 `:136` | 真实深度（§2.4 之后） |
| `AgentTrace.anchor_message_id`（已有，**语义不变**） | 同上 | 该层自己的 scoped 行锚点 → 帧取数用 |
| `spawn_depth` / `agent_chain`（已有） | `models/message.rs:359` 一带 | scoped 行持久化，恢复用 |

#### 挂载 / 建树（前端）

**唯一数据源 = trace 选择器**（live 与重载共用）：把「lead 消息的 `agentTrace`（第一层）」与「本会话全部 scoped 行的 `agentTrace`（更深层）」合并，按 `parent_trace_id` 建树。

- 不改 `handleAgentStep` 的落库语义：depth>0 的 trace 仍写在**它自己那一层的 scoped 行**上（现状即如此，DB 里 scoped 行 payload 已有 `agentTrace` 字段），保证重载后树可重建；
- 渲染层用选择器取整棵树，不再依赖"帧是否挂载"或"父行是否渲染"；
- 取数仍走 `trace.anchorMessageId`（`SubAgentFrame.vue:86` `effectiveAnchorId` 已优先它）→ 每层帧能取到自己那一层的 scoped 行。

> 说明：早期草案写的是"depth>0 一律挂到 lead 消息"，会与 scoped 行上的持久化重复。改为上面的选择器方案。

#### 渲染

- `MessageList.vue:1219-1238` 的 host 归并：用同一个选择器取树，按 `parent_trace_id` 组装父子列表。
- `SubAgentFrame.vue` 在工具行之后递归渲染子帧：
  ```html
  <SubAgentFrame v-for="child in childTraces" :key="child.id"
                 :trace="child" :anchor-message-id="effectiveAnchorId" />
  ```
- 缩进：沿用 `marginLeft = (depth-1)*12px`（`:425`），或改为纯帧内缩进避免叠加。
- **fork 标识（D-A7）**：`AgentTrace` 增 `delegation: Option<"self"|"registered">`（后端埋点），前端对 `self` 显示 `coder (fork)` 或独立图标，避免与真 worker 混淆（§1.4）。

#### 折叠 / 统计 / 搜索 / 恢复

| 项 | 规则 |
|----|------|
| 折叠 | 父帧折叠 → 子帧一并隐藏；父帧展开 → 子帧按各自状态渲染 |
| 统计 | 父帧统计**只算本层**（`computeSubAgentStatsFromMessages` 不变）；可选在标题追加"含 N 个子任务"（D-A3） |
| 搜索 | 命中孙层时自动展开其全部祖先帧并定位（建树后按路径回溯） |
| 恢复 | 重载时从 lead 消息的 `agentTrace`（含 `parentTraceId`）用**同一个建树函数**重建整棵树；scoped 行本身已是层级锚 |

#### 备选 A2（改动更小）

不新增 `parentTraceId`，直接在 `SubAgentFrame` 内对 `scopedMessages` 各行的 `agentTrace` 递归渲染。

- 优点：Rust 不动。
- 缺点：树依赖"scoped 行被渲染"的隐式链；`MessageList` 的 host 归并 / 搜索 / 会话导航看不到孙层；折叠与懒加载边界更易错。

> 建议 A1；A2 可作为 A1 落地前的临时可见性补丁。

### 2.6 结果路由与后台任务交付（缺口 E + D-2）

1. **孙正文只回直接父层**（现状已满足）：孙 `content` → 父 sub-agent 的 tool result（`run_subagent_delegation.rs:556` 起）→ 父综合后写自己的 handoff；lead 只拿到父层内容 + `openBackgroundJobs` 元数据。本次加回归测试固化。
2. **嵌套后台任务的交付**（P1 已给机制，需写进提示词）：
   - 子任务 job 的 `owner_chain` 含发起者与其所有祖先 → **直接父层可以 `await`，lead 也可兜底**；
   - 规则：**发起者本轮能等就 `job.await`（显式列 id）**；本轮不等就结束本轮，由父层/lead 后续 `await`（不会被空闲 push 唤醒，因为空闲 push 只针对 lead 自己发起的任务）；
   - 禁止用"省略 `jobIds`"的 await 去等**不是自己子树**的任务（P1 已硬拒）。
3. **提示词**：`run_subagent.md` 补"嵌套结果只回直接父层；要 lead 看到孙的原始证据，父层必须在 handoff 里引用"。

### 2.7 护栏（缺口 D）

| 护栏 | 内容 | 落点 |
|------|------|------|
| 深度 | 默认 2，可配 1–4 | `models/settings.rs`（已有）+ §2.4 统一 |
| **扇出**（新增） | `maxChildrenPerAgent`，默认 8；入口按"本 instance 未终态子任务 + 前台 join 数"计数，超限返回 `ERROR`（确定性，不静默排队） | `run_subagent_delegation` 入口 |
| 取消级联 | 父取消 → 其子树全部取消 | 复用 P1 的 `owner_chain`：`cancel_ids(..., JobCaller::Instance(父))` 即子树 |
| 只读隔离 | `explore` 的 `allowAgents` 不含写型 worker（D-A2） | `agents/explore/AGENT.md` |
| 根槽 | 深层 worker 不占新根槽；祖先根槽已释放时仍在跑的嵌套 job → 提升为根槽（D-A4） | `job_supervisor.rs:379/599` + `run_subagent_delegation` |

最坏规模上界（深度 2 + 扇出 8）：1 + 8 + 64 = 73 个实例，可控。

### 2.8 改动清单

| # | 文件 | 改动 |
|---|------|------|
| N1 | `chat_service/self_fork.rs` | `SelfForkSnapshot` 增 `allow_agents`（路径 1） |
| N2 | `chat_service/sub_agent_prompt.rs:214-222` | Snapshot 不再无条件剥 `run_subagent`；`allow_agents` 取快照；capability 增 `SelfFork` |
| N3 | `chat_service/sub_agent_task_prompt.rs:41` | `build_subagent_spawn_depth_block` 补 `SelfFork` 文案 |
| N4 | `agent_tool_pass/dispatch/subagent.rs:35,98-105` | 删 `max(trace_depth)` 逃生，self fork 走真实深度 |
| N5 | `agents/{general,coder,explore}/AGENT.md` | `allowAgents` 矩阵（§2.3） |
| N6 | `chat_service/run_subagent_delegation.rs:1226` | `build_subagent_trace` 写 `parent_trace_id` |
| N7 | `models/message.rs:124`、`models/stream_event.rs` | `AgentTrace.parent_trace_id` + 事件透传 |
| N8 | `src/stores/chat/streamHandlers/agentHandlers.ts:20-40` | depth>0 挂 lead 消息 + 建树 |
| N9 | `src/components/chat/MessageList.vue:1219-1238` | host 归并按 `parent_trace_id` 组装父子 |
| N10 | `src/components/chat/message/assistant/SubAgentFrame.vue:445-505` | 帧内递归渲染子帧 |
| N11 | 新设置项 `maxChildrenPerAgent` | `models/settings.rs` + 前端表单 + 入口校验 |
| N12 | `tools/prompts/run_subagent.md`、各 `AGENT.md`、两个设计稿 | 提示词与文档回更 |

### 2.9 测试清单

| 测试 | 断言 |
|------|------|
| `nested_chain_allows_coder_general_explore` | 按最终矩阵，三类节点在 depth ≤ 2 内可被委派 |
| `spawn_depth_limit_rejects_at_max` | 超深度返回 ERROR（扩展既有用例） |
| `self_fork_consumes_real_depth` | fork 链不再有 `max(trace_depth)` 逃生 |
| `self_fork_can_spawn_when_allow_agents_non_empty` | 路径 1 生效 |
| `grandchild_content_not_visible_to_lead` | D-2 固化：孙正文不进 lead 的 tool result |
| `grandchild_trace_has_parent_trace_id` | Rust 埋点正确 |
| `fanout_limit_rejects_extra_spawn` | 扇出上限 |
| `cancel_cascades_to_subtree` | 取消级联（复用 owner_chain） |
| 前端 vitest | `agentHandlers` 挂载到 lead 消息；`MessageList` 建树；`SubAgentFrame` 递归渲染；折叠/搜索定位 |

### 2.10 分期

| 阶段 | 内容 | 依赖 |
|------|------|------|
| **P2** | UI 树化渲染（N6–N10 + 前端测试） | 无（可先做，只让**现有**嵌套可见） |
| **P3** | 节点矩阵 + fork 可委派 + 深度统一（N1–N5） | D-A1 / D-A2 |
| **P4** | 护栏与级联（N11、§2.7） | D-A4 |
| **P5** | 文档回更（N12） | — |

> P2 与 P3 解耦：先做 P2 就能让当前 `general → coder → explore` 的过程可见；P3 才放开节点集合。

### 2.11 待确认

| 编号 | 问题 | 建议 |
|------|------|------|
| **D-A1** | `general` 参与嵌套：路径 1（self fork 可委派）还是路径 2（复活 `general-worker`） | 路径 1 |
| **D-A2** | `explore.allowAgents` 是否允许写型 `coder` | 不允许（保只读隔离）；`explore → explore` 可 |
| **D-A3** | 父帧标题是否显示"含 N 个子任务" | 显示，但统计只算本层 |
| **D-A4** | 祖先根槽已释放时仍在跑的嵌套 job | 提升为根槽（不丢任务） |
| **D-A5** | 深度上限 | 维持 2（可配 1–4） |
| **D-A6** | 扇出上限默认值 | 8 |
| **D-A7** | self fork 是否要在 UI/日志上与"真 worker"区分（如显示 `coder (fork)` 或独立图标 + `parentTraceId`） | 区分。否则 fork 与真 coder 同名同 id（§1.4），排查与统计都会混 |

### 2.12 风险

| 风险 | 缓解 |
|------|------|
| 放开 `coder` 嵌套后同一 checkout 多写者 | coder 保持串行 + 提示词建议 `background: false`；worktree 隔离留后续 |
| `self` fork 不再 leaf，提示词/文档与实际不符 | ✅ 已回更（批次 C 同批 + 本批）：`run_subagent.md`、coder `COMMUNICATION.md` / `prompts/delegation.md`、`pointer-run-subagent.md`、本文档；`SubAgentSpawnCapability::SelfFork` 文案明确"可委派但不进并行 wave" |
| 树化渲染影响既有折叠/统计/搜索 | 建树函数单测 + 折叠态快照测试；搜索命中后按祖先路径展开 |
| 深层嵌套 token/时间成本 | 深度 + 扇出双护栏；`idleSlots` 语义不变（共享池） |
| 只读隔离被 `explore → coder` 绕过 | D-A2 默认禁止；若确需放开，需在策略层显式声明"委派出去的写权限" |

---

## 3. 【已落地】job 作用域 = 当前 agent 及其子 agent

提交：`3b0782e0`（`feat(job): scope background jobs to the caller's agent subtree`）。

| 项 | 实现 |
|----|------|
| 模型 | `JobRecord.owner_chain: Vec<String>`（`job_supervisor.rs:109`）；`chain(lead)=[]`，`chain(child)=chain(parent)+[child_id]`，job 以 `issuer_chain` 注册 |
| 可见性 | `JobCaller { Lead, Instance }`（`:154`）+ `visible_to`（`:136`）：lead 全量；实例 = `owner_chain` 含自己 |
| API | `list/status/cancel_ids/await_jobs` 全部按可见性过滤；`resolve_job_ids`（`:1549`）/`unclaimed_finished_conversation` 同步；越权显式 `jobIds` → `ERROR`；`cancel` 返回 `JobCancelOutcome{cancelled, denied}` |
| 取消占用 | `cancel_ids` 在发 token 后立刻 `finish(Cancelled)`，占用计数清零；并带回 `CancelledJobHost` 供 `finalize_cancelled_job_hosts` 写 SQLite + 推 `ToolCallStatus`（worker 卡住也不会留下「后台执行中」）。硬停再 `publish_background_jobs`；前端硬停后乐观 `setBackgroundJobCount(0)` + `finalizeOrphanBackgroundHosts`。软停（结束等待）仍保留后台 job |
| 取消收槽 | 后台 `tokio::spawn` 后 `attach_abort`；`cancel_ids` 在 finish 后对登记的 `AbortHandle` 调用 `abort()`，强制 drop `WorkerLease`（仅靠 token 时卡在不可取消 await 会漏根槽）。覆盖后台 subagent 与 terminal |
| 不变 | `running_count_for_conversation` / `idle_slots` / `pool_running_roots` / `background_jobs_event`（会话级，UI 与槽位） |
| 宿主自等 | `terminal_self_caller(owner_chain)` = `owner_chain.last()`，`blockUntilMs` 不受影响 |
| 持久化 | scoped 行 `agentChain`；`worker_followup` 回读（缺省退化为自链） |
| 复测 | lib 全量 1654 passed / 0 failed；`job/subagent` 过滤 119 passed |

---

## 4. 【已落地】ask_user 显式外显（顶部条）

### 4.1 问题

嵌套后 `ask_user` 卡片挂在子 agent 的 scoped 工具行上；回合折叠 / 帧折叠 / 帧未挂载 / 嵌套过深时，用户看不到提问入口（现有代码是"为了让嵌套 ask_user 露出来"而**强行保留帧与宿主行**，副作用大且仍然会被深度藏住）。

### 4.2 现状机制（要剔除的部分）

| 位置 | 作用 |
|------|------|
| `src/lib/messageTooling.ts:9` `isInteractiveToolCall` | `pending_approval` **或** `ask_user(pending/running)` |
| `src/lib/messageTooling.ts:56` `hostNeedsCollapsedSubAgentFrames` → `AssistantModelMessage.vue:148-153` | 折叠回合仍挂载子帧，只为露出嵌套 ask_user |
| `src/lib/messageTooling.ts:72` `agentTraceNeedsCollapsedSurface` → `src/lib/messageListLayout.ts:612` | 同上 |
| `src/components/chat/message/assistant/SubAgentFrame.vue:222-228, 493-505` | 折叠帧下方保留交互卡片 |
| `src/components/chat/message/assistant/SubAgentFrameHost.vue:97` `interactiveBlocksStub` | 有待答卡片时不降级为 stub |
| `src/lib/conversationTurns.ts:19` `isInteractive` | 回合进行中仍保留 pending ask_user 可见 |

**剔除范围（只针对 ask_user，`pending_approval` 行为不变）**：
`isInteractiveToolCall` 拆为 `isPendingApprovalToolCall`（保留原语义）与 `isPendingAskUserToolCall`（仅供顶部条使用）；上表各处不再因 **ask_user** 保留帧 / 行 / stub。

### 4.3 新表面：输入框上方的固定条（原设计在对话区顶部，见 D-C1 反转）

| 项 | 设计 |
|----|------|
| 组件 | `src/components/chat/AskUserBanner.vue`（复用 `AskUserOptions.vue` 的选项卡片；Banner 只负责定位 toolCall 与残留计时） |
| 挂载 | `src/components/chat/Composer.vue` 的 `chat-column` 内、`<BackgroundJobsPanel>` / `<OutboundQueuePanel>` 之上、输入框 shell 之上（2026-10-01 反转；原设计为 `ChatView.vue` 消息区 `<MessageList>` 之上，对话区顶部） |
| 数据源（**与帧是否渲染无关**） | **只有 scoped 行**（深层子 agent，`useConversationScopedStore().listRows(convId)`）。主 Agent 的 `ask_user` 不进条：它的卡片本来就内联在消息里、用户可见（2026-10-01 修正，避免重复外显） |
| 多 pending | 队列：显示最早的一条，答完自动切下一条；可提示"还有 N 条" |
| 提交后 | 进入"已选择 X"态并**保留 2 秒**再消失（本地 linger 状态，避免 tool call 立刻变 success 导致提前卸载）；2s 内若出现新 pending 则替换 |
| 交互 | 与现有卡片一致：单选点击即提交；多选保留确认按钮；"其他"输入保留 |
| IM | 不影响：IM 走 `im_ask_user` 推送 |

### 4.4 实施顺序（同一批内先加后删）

1. 先加顶部条 + 数据源（含 scoped 全量读取口），用测试锁定"深层 scoped 行的 pending ask_user 能被取到"；
2. 再删 §4.2 的 ask_user 分支；
3. 最后清理不再被引用的辅助函数与测试。

### 4.5 决策点

| 编号 | 问题 | 默认 |
|------|------|------|
| **D-C1** | 挂载位置：对话区顶部 / 输入框上方 | ~~对话区顶部~~ → **输入框上方**（2026-10-01 反转：实际使用后要求与后台任务条同一位置） |
| **D-C2** | 多个 pending：队列逐个答 / 只显示最早一条 + 剩余数量提示 | 队列逐个答（并显示剩余数量） |
| **D-C3** | 2s 从提交时开始计 | 是 |

### 4.6 落地记录（批次 A）

| 项 | 实现 |
|----|------|
| 新组件 | `src/components/chat/AskUserBanner.vue`（复用 `AskUserOptions.vue`）；`AskUserOptions` 新增 `submitted` 事件，2s 从提交成功起算（D-C3） |
| 队列逻辑（纯函数） | `src/lib/askUserBanner.ts`：`pendingAskUserToolCalls` / `resolveAskUserBannerView` / `createAskUserLinger`；`ASK_USER_BANNER_LINGER_MS = 2000` |
| 挂载 | **D-C1 反转（2026-10-01）**：条改挂 `src/components/chat/Composer.vue` 的 `chat-column` 内、`<BackgroundJobsPanel>` / `<OutboundQueuePanel>` 之上、输入框 shell 之上（与后台任务条同一位置）；条自身只留 `mb-2`，宽度由 `chat-column` 决定。原实现挂在 `ChatView.vue` 消息区 `<MessageList>` 之上（对话区顶部） |
| 数据源 | **只有** `useConversationScopedStore().listRows(convId)`（**scoped 行**，不依赖任何帧挂载）。2026-10-01 起不再收 lead `messages[].toolCalls`（主 Agent 的卡片内联在消息里，进条就是重复）；同日外框改为**不额外套壳**：直接用标准 `ask_user` 卡片（`.fence-block` + 其头部样式，均不改）。响应式依赖 = `getMembershipSignal`（spawn 增删）+ `getAskUserRevision`（只跟 `ask_user` 行的 status / 参数长度 / 摘要长度） |
| 多 pending | D-C2：队列逐个答，条上提示「还有 N 条待回答」；linger 期间若出现**提交时不在队列里的**新 pending，则立即替换确认态 |
| 旧逻辑剔除 | `messageTooling.ts`：`isInteractiveToolCall` 拆为 `isPendingApprovalToolCall` + `isPendingAskUserToolCall`；`agentTraceNeedsCollapsedSurface` 只按 `status === 'running'`；`SubAgentFrame.vue` 折叠区只保留 approval 卡片；`SubAgentFrameHost.vue` `interactiveBlocksStub` → `approvalBlocksStub`（含 frame memo 依赖）；`messageListLayout.ts` hidden-process 计数改用 `isCollapsedSurfaceToolCall` |
| 未改（有意） | `conversationTurns.ts` 的 `isInteractive` 是通用保留钩子（approval / running 仍需），ask_user 耦合只在 `messageListLayout.entryIsInteractive`；`ToolCallRow.vue` 仍在工具行自身渲染处显示 ask_user 卡片（展开帧中会与顶部条并存，属既有渲染路径，本次未动） |
| 测试 | 新增 `src/lib/askUserBanner.test.ts`（含深层 scoped 行读取）、`src/components/chat/AskUserBanner.test.ts`（happy-dom：深层 pending 显示 / 提交后 2s 隐藏 / 队列切换）；更新 `messageTooling.test.ts`、`messageListLayout.test.ts` 的 ask_user 保留断言。`npx vitest run` → 122 files / 976 passed；`npx vue-tsc --noEmit` → 干净 |

---

## 5. 实施队列

| 批次 | 内容 | 依赖 |
|------|------|------|
| **A** | §4 ask_user 顶部条 + 剔除旧外显逻辑 | ✅ 已落地（`e0cec02c`） |
| **B** | §2.5 UI 树化渲染 + §2.11 D-A7 fork 标识（含 `parent_trace_id` / `delegation` 埋点） | 无 |
| **C** | §2.3 节点矩阵 + §2.4 深度语义统一（含 self fork 可委派） | ✅ 已落地 |

**批次 C 落地记录**：`general.allowAgents += explore`；`explore.allowAgents = [explore]` 并新增 `run_subagent` / `job`（否则 allowAgents 是死配置）；`SelfForkSnapshot` 带 `spawn_tools` + `allow_agents`，fork 在**还有深度预算时**恢复编排工具、到 max 深度即 leaf；删掉 wave 路径的 `max_spawn_depth.max(trace_depth)` 逃生 → **所有节点（含 fork）都吃真实深度**；`resolve_subagent_spawn_capability` 在 max 深度一律 `None`。
行为变化（有意）：到达深度上限的注册 agent 不再有"self-only 逃生"，一律 leaf。
| **D** | §2.7 扇出护栏 `maxChildrenPerAgent` + 取消级联 + §2.7 根槽提升 | ✅ 已落地 |

**批次 D 落地记录**：`maxChildrenPerAgent`（默认 8，clamp 1–32）按"该 instance 未终态后台子任务（按 `owner_chain` 末位统计）+ 前台 join（RAII guard）"计数，超限**确定性 ERROR**（不排队）；`cancel_ids` 增加子树级联（被取消 worker 的 `agent_instance_id` 作为种子，取消所有 `owner_chain` 含它的非终态 job，P1 的可见性过滤未放宽）；新增 `acquire_worker_slot(needs_root)`：嵌套 worker 在祖先根槽已消失时**提升为根槽**（受池容量约束），删除 wave 的 `NestedRefused` 分支。
| **E** | §6 子 agent `content` 显示 | B（复用同一渲染骨架） | ✅ 已落地（§6.5） |

每批次独立提交；A/B/E 为前端为主，C/D 为后端为主。

---

## 6. 批次 E：子 agent 的 `content` 显示（新需求）

### 6.1 现状

`SubAgentFrame.vue:146` 已经用 `latestSubAgentBodyModelFromSpawnRows`（`src/lib/subAgentMessages.ts:305`）算出 body（其注释写明 "aggregate tools across rounds; **keep latest assistant text**"），但**模板只用它的 `toolCalls`（`:203`）与 raw 面板**，`body.content` **从未渲染** → 子 agent 写的中间结论与最终 handoff 在 UI 上不可见（只有统计摘要行）。

### 6.2 目标

在子 agent 帧内显示它的 assistant 文本：**每轮的中间结论**（与工具行按时间交错）+ **最终 handoff**。

### 6.3 方案

| 项 | 设计 |
|----|------|
| 展开帧 | 按轮次交错渲染「该轮 `content` → 该轮工具行」；轮次切分用 `buildSubAgentRoundsFromScoped`（不合并轮次；`buildSubAgentBodyModelsFromScoped` 仍保留给压缩标题等合并消费者，见 §6.5） |
| 文本渲染 | **不复用 `AgentMessageBody`**（它带 lead 专属 chrome：复制按钮 / 媒体 / 任务板 / 平台余额）；抽一个轻量 `SubAgentContentBlock.vue`，复用 `parseMarkdown`（`lib/markdownConfig`）+ `useThrottledMarkdown`（流式节流）+ 代码复制 composable |
| 折叠帧 | **不显示正文**：折叠态只留统计摘要行（与折叠工具组一致）；最终 handoff 长文本只在展开态全文。原 D-E1 的「一行内容预览」已按决定移除（见 §6.5） |
| 搜索 | 帧内 `content` 需能被会话内搜索命中（与现有 tool call 搜索一致） |
| 依赖 | 复用批次 B 的渲染骨架（递归帧 + 选择器），B 之后做，避免两次改同一模板 |

### 6.4 决策点

| 编号 | 问题 | 建议 |
|------|------|------|
| **D-E1** | 折叠帧是否显示一行内容预览 | 原建议「显示」→ **已按决定改为不显示**（折叠态与工具行一致，只留统计摘要行；见 §6.5） |
| **D-E2** | 显示全部轮次 content 还是只显示最终 content | 全部轮次，按时间交错 |
| **D-E3** | 是否复用 `AgentMessageBody` | 不复用，抽轻量块 |

### 6.5 落地记录（批次 E）

| 项 | 实现 |
|----|------|
| 轮次切分 | 新增 `buildSubAgentRoundsFromScoped`（`src/lib/subAgentMessages.ts`）：每个 assistant scoped 行 = 一轮，保留该轮自己的 `content` + 自己的 `toolCalls`，**不合并**（与 §6.3 原稿的差异：`buildSubAgentBodyModelsFromScoped` 语义是「合并成一条 body、保留最新正文」，压缩标题（`useComputerCompactTitle`）仍依赖它，故不改其语义）；空轮（无正文且无工具）丢弃，host stub 正文不渲染 |
| 文本块 | 新增 `src/components/chat/message/assistant/SubAgentContentBlock.vue`：`parseMarkdown` + `useThrottledMarkdown`（流式 100ms / 长文 250ms，与 lead 一致）+ 代码复制 / 图表 / SVG / Mermaid / 外链 composable；不带 lead 专属 chrome；根元素带 `data-sub-agent-content-id="<scoped row id>"` |
| 帧内渲染 | `SubAgentFrame` 展开态按 `roundsForRender` 渲染「该轮 content → 该轮工具行」，其后才是 raw 面板与子帧；工具取 `mergeSubAgentToolCalls` 的**最富副本**（保留 ask_user 可渲染修复）但保持轮次归属；压缩标记仍在过程块顶部；无 scoped 行的 legacy 会话退化为「单轮仅工具」（与旧行为一致）；运行中但尚未落到某轮的工具作为尾轮追加 |
| 折叠预览（**已移除**） | 原实现：`subAgentContentPreviewLine`（最新正文首个非空行，去标题/列表装饰、折叠空白、截断 140 字）渲染为 `[data-sub-agent-content-preview]`，`SubAgentFrame` 与降级 `SubAgentFrameStub`（host 计算）都显示。**后续按决定移除**：折叠态只留统计摘要行（与折叠工具组一致），`SubAgentFrameStub` 的 `previewLine` prop、host 的 `stubPreviewLine` 与 helper `latestSubAgentContent` / `subAgentContentPreviewLine` 一并删除；展开态按轮次渲染不变 |
| 搜索 | `findCurrentConversationMatches(messages, query, scopedRows)`：搜索面新增 scoped 行（此前深层工具行/正文根本不可命中）。scoped 命中以**该帧锚点消息**为 `messageId`，并带 `toolCallId` 或 `contentMessageId`（scoped 行 id）；`MessageList` 经 `currentConversationSearchContentIds` / `currentConversationActiveSearchContentId` 下发，定位选择器 `[data-sub-agent-content-id]`；`SubAgentFrame.isSearchHit` 与 `SubAgentFrameHost.searchPinned` 用 `traceSubtreeContainsSearchTarget`（`src/lib/subAgentSearch.ts`）**含子孙命中** → 折叠祖先自动展开、stub 不被降级 |
| 未改（有意） | `buildSubAgentBodyModelsFromScoped` / `buildSubAgentBodyModelsSplitAtCut`（后者无组件消费者，压缩标记位置未变）；`AgentMessageBody`；`SubAgentFrameHost` 的 stub / 统计 / memo 逻辑（仅新增 `searchPinned` 的正文命中；stub 预览已按后续决定移除） |
| 测试 | 新增 `src/lib/subAgentSearch.test.ts`（自身命中 / 子孙命中 / 关闭搜索不扫行 / 环状 linkage）、`src/components/chat/message/assistant/SubAgentFrame.test.ts`（轮次顺序 `r1→t1→t2→r3`、markdown、stub 正文不渲染、折叠态不渲染正文、正文命中自动展开）；扩展 `subAgentMessages.test.ts`（轮次）、`currentConversationSearch.test.ts`（scoped 正文与工具命中、锚点映射、行序、无锚点行） |

---

## 7. 归属渲染：从「按消息找」到「按数据找」（缺口 F）

> 记录日期：2026-10-04
> 状态：**P0 / P0.1 / P1 / P3 已落地**；P2（折叠投影化）、P4、P5 待排期。
> 触发案例：会话 `c18c15d2-97ae-4d4a-9984-2db2d58e3a06`（00:14–00:15）—— lead 分三轮派出 5 个后台 writer（第 1 轮 3 个、第 2/3 轮各 1 个），随后一轮 `job await mode=all`；界面上 5 个子 agent 的统计行**全部平铺**在「等待后台任务」那一行下面（其中 4 行没有名字）。

### 7.1 判定式（根因）

前端渲染时的配对是**消息局部**的（`AssistantModelMessage.vue:60-83`）：

```ts
const subTraces = computed(() => subTracesForMessage(props.message))   // 只取本条消息的 trace
const knownToolCallIds = computed(() => { /* 本条消息 toolCalls ∪ trailingToolGroups */ })
const orphanTraces = computed(() => orphanSubTraces(subTraces.value, knownToolCallIds.value))
function tracesUnderTool(tc) { return subTracesForParentToolCall(subTraces.value, tc.id) }
```

即：`trace.parentToolCallId ∉ 本消息的行 id 集合` → 判为孤儿 → 平铺到消息末尾。

**关键**：`messageId` 只决定「trace 存在哪条消息上」（投递地址），匹配却发生在「那条消息内部」。两者只有在「投递消息 = 工单行所在消息」时才一致。

### 7.2 三条独立成因

| # | 成因 | 证据 |
|---|------|------|
| F-1 | **投递地址漂移**：后台子 agent 在**收结果那一轮**才 finalize，用「当前轮」的 `message_id` 写索引与 publish | `run_subagent_delegation.rs:364-380`（`parent.message_id`）、`agent_tool_pass/mod.rs:1555`（`&pass.ctx.message_id`） |
| F-2 | **折叠投影删行**：已结束的 `run_subagent` 行被 `filterCollapsedSurfaceToolGroups` 从画面删除 → 无 slot → 子帧既不画也不算孤儿（静默消失） | `messageListLayout.ts:616-628`、`ToolCallList.vue:76-102` |
| F-3 | **嵌套层没有「找」的动作**：父帧渲染子帧时 `:host-tool="null"` 且循环放在正文之后 → 孙帧一律平铺 | `SubAgentFrame.vue` 子帧循环 |

附带现象：**收缩后名字丢失** —— `buildTerminalSubAgentStubView` 有 `summaryLine` 就提前返回，不再拼 agent 名字（`subAgentFrameMount.ts:56-72`）。

### 7.3 不变式

| 编号 | 不变式 |
|------|--------|
| **I1** | **归属是数据**：`AgentTrace.parentToolCallId` 必须在**整个回合**内解析到唯一一张宿主行（只认 `run_subagent` 行；`job` 行永不作宿主）。解析不到 → 显式「未关联子任务」组，绝不静默平铺 |
| **I2** | **折叠只决定「画不画」**：隐藏的行不删数据；子帧上提到最近的**可见容器**；链上无可见容器 → `detached`（显式可见） |
| **I3** | **每行自证身份**：子 agent 行恒显示 `名字 · 统计`，名字在**渲染期**得出，不依赖持久化 `summaryLine` 里是否烘焙了前缀 |

### 7.4 分期

| 编号 | 内容 | 状态 |
|------|------|------|
| **P0** | 回合级归属选择器 `src/lib/subAgentRenderTree.ts`（索引三处行来源：lead 消息 / scoped 行 / trailing groups；只认 `run_subagent`；`planSurfaces` 提供 lift / detached） | ✅ 已落地（+246 行，13 用例） |
| **P0.1** ✅ | 缺行显式补拉（重做版）：`missingHostFetches(plan, message, requested)` 用 `parentTraceId` 找到**父 trace** → 拉**父实例**的行（缺的宿主行写在父的行里，不在档案自己的行里）；同父合并、每父一次；父不在本回合则不请求。`MessageList` 用 `scopedRowClosure` 做嵌套行传递闭包（锚在父级行 id 上的行），并订阅 `getSubAgentLiveSignal` / `getScopedMembershipSignal` 保证补拉落地后重算 | ✅ 已落地（lib 单测 24 用例；vitest 8 文件 / 160 用例 + `vue-tsc` 全绿）；⚠️ 未做真实数据端到端验证 |
| **P1** ✅ | 渲染单一权威：`MessageList` 每回合构建 `TurnSpawnPlan`（树用未投影 `turn.entries`；drawn 用投影后条目）并注入 `AssistantModelMessage`；`tracesUnderTool` 改为向树要（`nodeForRow(rowId).trace`）；兜底收窄为 `unplaced + unbound` | ✅ 已落地（`spawnPlan` prop 链：MessageList → MessageRow → AssistantMessage → AssistantModelMessage） |
| P2 | 折叠＝投影：`projectCollapsedEntry` / `filterCollapsedSurfaceToolGroups` 由「删行」改为「标隐藏 + 容器键」 | 待做 |
| **P3** ✅ | 帧内挂载：`framesForLayer(plan, childTraces)` 把子帧按**它自己的工单行**分组，直接画在该行下面（`SubAgentFrame` 的 row 循环里 `frameChildrenForRow(tc)`）；宿主行没画出来的进 `detached` 兜底块。帧内 drawn 集复用已有 `roundsForRender`（不新增可见性过滤）；`buildTurnSpawnTree/Plan` 新增 `seedTraces`（帧自己的 head 在上一层，不 seed 则子档案整棵掉出树）；`framesForLayer` 只画本层给的档案（防 head 自引用递归）。同一档案被重复投递到多条���上时只画一次 | ✅ 已落地（lib 单测 + 组件用例 + perf/memo 回归共 179 用例全绿；`vue-tsc` exit 0） |
| P4 | 释放与折叠解耦：`evict` 从渲染 watch 移出，交给独立内存策略 | 待确认 |
| P5 | 本文件 §2.5 / §4.2 回更：「宿主行被隐藏 → 子帧上提到容器」 | 待做 |

### 7.5 验收标准

1. 折叠态**不得加载** scoped 行（终态一律 `summaryLine`）；展开态才允许加载；
2. 归属与加载解耦：折叠态摘要必须挂在自己的工单行下，判定**不依赖**「行是否已加载」；
3. 释放后仍挂在工单行下，只退化为摘要行（**名字仍在**）；
4. 孤儿分支必须罕见且显式：只在「数据里真的没有归属」时命中；
5. 场景 A（前台派发、行与 trace 同一条消息）的渲染输出与现状**逐像素一致**。

### 7.6 与 payload 写放大问题的关系

`agentTrace` 是两边的交叉点：前端读它做归属，后端把它写在 `messages.payload` 里。
两者**可独立推进**（P0/P1 纯前端、零后端改动；搬表纯后端、前端无感），共同模式是**「把生命周期不同的东西放在同一个容器里」**。
详见 `conversation-payload-write-amplification.md`。
