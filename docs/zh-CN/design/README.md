# 设计文档
[English](../../en/design/README.md) | 简体中文

本目录存放**设计方案**、路线图、实现计划与技术提案，供评审、估人天及与代码交叉核对。

| 文档 | 说明 |
|------|------|
| [pointer-architecture.zh-CN.svg](pointer-architecture.zh-CN.svg) | 架构全景（中文，README.zh-CN 引用） |
| [pointer-architecture.en.svg](pointer-architecture.en.svg) | Architecture overview (English README) |
| [pointer-architecture.svg](pointer-architecture.svg) | 与中文版同步的默认架构图 |
| [conversation-store-append-migration.md](conversation-store-append-migration.md) | SQLite 对话存储 + **ConversationTranscript**：P0–P2a、append-only、tool 行 canonical |
| [persistent-memory-and-self-improvement.md](persistent-memory-and-self-improvement.md) | 跨会话 **MEMORY/USER** 记忆与 **Self-improvement review**（后台自省）设计稿；参考 Hermes，**暂未实现** |
| [explore-subagent-for-coder.md](explore-subagent-for-coder.md) | 内置 **explore** worker、`run_subagent` 与 Cursor Explore 对齐、Lead→explore 约定 |
| [conversation-scoped-messages-v2.md](conversation-scoped-messages-v2.md) | 前端会话 **anchor / scoped 双容器**、`SpawnId` 取代 traceId 主键、**ConversationScopedStore** 替代 ScopedTraceIndex；含分 Phase 实现计划 |
| [async-subagent-and-terminal.md](async-subagent-and-terminal.md) | 后台 `run_subagent` / `terminal`：Foreground/Background 两档等待；**一张按会话工人队列**（前台借槽不进 job 表）；不占 session lane |
| [session-search-scope-extension.md](session-search-scope-extension.md) | 会话检索 **`session_search` + `session_read`**（P0–P1 已落地：instance 列） |
| [unified-workspace-mount.md](unified-workspace-mount.md) | **统一工作区与容器挂载**：用户级 Environment、`/home`+`/data`、会话执行归属（已确认方向） |
| [user-directory-isolation.md](user-directory-isolation.md) | **用户目录隔离**（细化版）：系统账本、会话环境、用户树三条通道；home+data 只经会话环境拼接 |
| [user-directory-isolation-plan.md](user-directory-isolation-plan.md) | 用户目录隔离实现计划：P0 两个根、P1 首次拷贝、P2 新写入、P3 关掉宿主桥、P4 文案 |
| [execution-sandbox-candidates.md](execution-sandbox-candidates.md) | 执行沙盒候选（**待决策**）：本机轻量隔离 vs Linux server 上 CubeSandbox / E2B 强隔离 |
| [execution-sandbox-discussion.md](execution-sandbox-discussion.md) | 执行沙盒讨论纪要：结论、本机候选、landstrip 深读、命令边界与工作量口径 |
| [agent-scope-rules-roadmap.md](agent-scope-rules-roadmap.md) | 分层 scope 规则（P0–P1 已实现：Instruction priority、User Coding Rules；P2–P5 路线图） |
| [coder-agent-capability-roadmap.md](coder-agent-capability-roadmap.md) | Coder 能力增强路线图与优先级矩阵 |
| [computer-use-implementation-plan.md](computer-use-implementation-plan.md) | Computer Use Agent（视觉桌面）迁移与分期计划 |
| [computer-compact-dock-bar.md](computer-compact-dock-bar.md) | 电脑操控时 OS 窗口收缩为右下角 Dock Bar（已确认：OS 级、结束自动展开、含子 agent） |
| [mobile-reimburse-assistant-mockup.html](mobile-reimburse-assistant-mockup.html) | 示例助手移动端三态交互稿（欢迎 tip / 填写中 / 已填写） |
| [web-branding-welcome-elapsed.md](web-branding-welcome-elapsed.md) | Web branding：欢迎 tip + 回合耗时前缀（server 可定制，默认不动） |
| [trigger-and-event-driven-refactor.md](trigger-and-event-driven-refactor.md) | Trigger & Event-Driven 重构：`RunDispatcher` 统一入口、队列、事件总线、钩子、HTTP Runs API、Webhook、Cron（分阶段交付 + 范围取舍） |
| [file-grep-d-enhancement-proposal.md](file-grep-d-enhancement-proposal.md) | `file:grep` 增强草案（对齐 rg 行为等） |
| [control-plane-and-editions.md](control-plane-and-editions.md) | **账户与控制面改造**：三种用法、客户端/服务端打包、门禁、P0–P3 |
| [enterprise-admin-console.md](enterprise-admin-console.md) | **企业控制面（管理端）**：本地账号、RBAC、统一资源（技能/模型/插件同构）、统一 Key 下发、用量/计费、审计、应用更新（M0–M2 已实现） |

产品行为与外部集成配置见 **[`../developer/`](../developer/README.md)**；用户使用教程见 **[`../user/`](../user/README.md)**；贡献者打包见 **[`../contributing/`](../contributing/README.md)**。全局索引见 **[`../README.md`](../README.md)**。
