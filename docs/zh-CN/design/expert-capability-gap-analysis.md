# 热门专家/技能包功能缺口分析

> 范围修正：包格式、字段名、目录布局、分隔符、transport 名称、hooks 嵌套结构等，统一由 `pointer-manager` 的 Python 转换脚本处理，**不计入 Pointer 功能缺口**。
> 本文只列“Pointer 没有等价运行时能力”的缺失；统计为磁盘文本扫描/目录计数（实测），不是运行时端到端验证。

## 0. 结论

Pointer 已有插件、技能、agent、MCP、hooks、子智能体、媒体生成、沙箱的骨架。排除格式转换后，热门市场包真正卡住的是这些**运行时功能**：

1. **交付与交互契约**：缺 `present_files` 工具结果契约；`ask_user` 缺选项预览图等高级形态。
2. **MCP 运行时能力**：缺工具策略/审批、图片结果、host-only 长驻会话、`mcp_tool` hook（A 档）；另缺 HTTP MCP 密钥解析、OAuth/连接器凭据、工具命名空间、`tools/list` 分页/动态刷新。
3. **技能运行时语义**：`allowed-tools` 没有真正约束工具；缺 `disable-model-invocation`/`user-invocable` 语义、`Bash(cmd:*)` 命令级白名单、per-skill 目录环境变量、凭证缺失提示。
4. **hooks 生命周期**：缺 `UserPromptSubmit`/`SubagentStop`/`Interrupt`、`mcp_tool` 类型、会话级语义。
5. **依赖与运行时**：没有技能依赖自动安装；沙箱缺 LibreOffice/pandoc/ffmpeg/tesseract/ImageMagick/pdftoppm/dotnet；缺全局 npm/PATH 约定。
6. **平台服务**：缺云服务临时凭证、`memory_recall`、市场搜索/安装/推荐、部署/PDF CLI、连接器 OAuth/CLI 管理。

**A 档四项只覆盖第 2 项的一部分**；要跑通热门包，还要补第 1、3、4、5 项。

## 1. 明确交给 `pointer-manager` 转换脚本的“格式问题”

以下不列为 Pointer 功能缺口：

- 识别市场包的插件清单目录、读取 `plugin.json`。
- 专家包 `plugin.json` 的展示字段映射；扁平 `agents/*.md` → `agents/<id>/AGENT.md`；agent frontmatter 的 `name/skills/displayName/profession` 字段改名。
- 技能 frontmatter 的字段改名/补默认；`allowed-tools` 的逗号分隔、YAML 列表、大小写归一。
- `.mcp.json` 的 `streamableHttp → http`、字段搬移（`url/headers/timeout` 放进 Pointer 声明）。
- hooks 嵌套 `{hooks:[{type,command,timeout}]}` 展平为 Pointer 扁平格式。
- 技能内 `$SKILL_DIR` 等路径占位符改写为 Pointer 约定的目录变量。
- 工具名中“有等价能力”的映射：`Read/Write/Edit/Glob/Grep/Bash` ↔ `file_*`/`terminal`；`WebSearch/WebFetch` ↔ `web_search`/`web_fetch`；`Agent/Task` ↔ `run_subagent`；`Skill` ↔ `skill_read`；`ImageGen/VideoGen` ↔ `image_generate`/`video_generate`。

## 2. 功能缺口

### P0-1 交付工具 `present_files` 缺失

**实测**：19 个包依赖 `present_files`。该工具不是“把文件路径打印出来”，而是要求工具结果里返回 `files` 数组（每项含本地路径），技能据此判断交付是否成功；Pointer 没有这个工具，只有模型输出 `MEDIA:` 的交付约定。

**影响**：设计、PPT、报告、图片类技能会在“交付”这一步判失败，即使文件已经生成。

**建议**：新增 `present_files`（或兼容工具）：入参 `files: [{path, label?}]`，结果返回 `{files:[...]}`，同时走 `MEDIA:` 交付；不要只做名称别名。

### P0-2 `AskUserQuestion` 高级交互形态缺失

**实测**：10 个包依赖。Pointer 已有 `ask_user`，基础问答/多题/上传/字段都具备；但市场包还用到：

- 选项级 `description` 副说明：`designkit-ppt-beautify` 的 PPTX 导出卡要求 `label` 逐字保留完整选项（含推荐标识/耗时/可编辑性），`description` 作为副说明；Pointer `ask_user` 选项只有 `label/value`，没有选项级描述。
- `header` 短标题与 `multiSelect` 映射；Pointer 问题卡有 `title`，但选项/多选语义需要转换。
- 选项原文匹配与自由输入语义：技能要求用户回答必须与原始选项逐字匹配，未匹配且允许自由输入时按原文回复；Pointer `ask_user` 有 `allow_other`，但需要确认返回结构能保留原文。
- 更长的选项列表（Pointer 单题上限 6 项）；`designkit` 的导出卡是 3 项，但其他包可能超过 6 项。
- 预览图：`designkit` 的 0–4 张风格预览实际是在**调用卡片前的 assistant 正文**用 `![title](media_url)` 输出，不是 `AskUserQuestion` 卡片内字段；因此若 Pointer 正文能渲染这些远程图片，卡片本身不需要 `preview_images`。上一条把预览图说成卡片能力不准确。

**影响**：设计/导出类技能会丢失选项副说明和长选项信息；选项超过 6 项时只能截断并引导“其他”；如果正文远程图片不渲染，风格预览也会缺失。

**建议**：给 `ask_user` 选项增加 `description`；确认 `header`/`multiSelect` 映射；评估单题选项上限；正文远程图片渲染单独验证。不要先假设要在卡片里加图片字段。

### P0-3 `ToolSearch` / `DeferExecuteTool` 的延迟工具机制缺失

**实测**：`ToolSearch` 5 个包、`DeferExecuteTool` 1 个包；典型是 `qcc-company`（16 个 `mcp__qcc-company__*` 工具）、`zhichang-friend`（17 个 `mcp__getnote__*`）、`cloudbase-webdev-expert`、`tencentmap-map-assistant`。

**影响**：这些包不会把几十个 MCP 工具一次性塞进上下文，而是先 `ToolSearch(tool_names=[...])` 加载，再调用 `DeferExecuteTool`。Pointer 没有延迟注册/按需加载机制，要么工具全量暴露（上下文爆炸），要么技能里的调用找不到工具。

**建议**：做最小 deferred 工具表：MCP 工具默认只登记元信息，`ToolSearch` 按名称/关键词加载到当前会话可见工具；`DeferExecuteTool` 执行已加载工具。先支持精确名称加载，不必做语义检索。

### P0-4 云服务临时凭证工具 `connect_cloud_service` 缺失

**实测**：4 个金融包依赖（`a-share-daily-review`、`market-researcher`、`neodata-financial-search`、`strategy-backtest-expert`）；技能通过它拿 `tempToken`，再写入本地 token 文件（如 `.neodata_token`，12h TTL，600 权限）。

**影响**：金融数据类技能无法完成云服务鉴权，只能走手工 API Key 或失败。

**建议**：定义 `connect_cloud_service` 的 Provider 接口（返回临时 token + 过期时间），先支持一个内部云服务适配；没有服务端能力时明确报“未配置云服务”，不要伪造 token。

### P0-5 MCP 工具策略与审批缺失（A 档）

**实测**：所有 MCP 工具注册时硬编码 `risk_level="low", requires_approval=false`（`crates/pointer-core/src/plugins/mcp.rs:1105`）；`McpServerDecl` 没有 `enabled_tools/disabled_tools/approval_mode/output_token_limit`（`crates/pointer-core/src/plugins/manifest.rs:74-90`）；没有 server 级默认审批或 per-tool 审批模式。

**影响**：远程 MCP 的写操作/删除操作默认无审批；也无法按 server 禁用危险工具、限制输出长度。

**建议**：按 A 档实现 server 级 `default_tools_approval_mode`、per-tool `approval_mode`、`enabled_tools/disabled_tools`、`output_token_limit`；MCP 工具风险等级不能一律 low。

### P0-6 MCP 多模态结果缺失（A 档）

**实测**：`call_tool` 只拼接 `content[].text`（`mcp.rs:691-713`、`extract_text` `:756-762`），丢弃 image/resource/structuredContent；工具结果类型是 `String`（`crates/pointer-core/src/tools/mod.rs:52`）；`Role::Tool` 只输出字符串（`crates/pointer-core/src/models/openai_convert.rs:430-434`）；`images_base64` 只对 User 消息处理（`:250-258`）。

**影响**：返回图片的 MCP 工具（截图、图表、OCR、设计预览）无法把图交给模型；技能即使拿到路径也无法按 MCP 原语义使用。

**当前包证据**：在已下载的 62 个专家包 + 106 个独立技能里，没有找到明确依赖 MCP 返回 image content 的样例；`health-checkup` 返回文本，`tencentmap` 返回二维码本地路径，`fapiao` 返回文件 URL，`designkit` 的预览图来自外部 CLI/事件而非 MCP。按现有包，图片结果**可后置**；若后续接入截图/图表类 MCP，再按 A 档做。

**建议**：按 A 档让工具结果支持 image content，转成模型 `image_url`；`present_files` 仍走文件交付，二者不要混。

### P0-7 MCP 长驻会话缺失（A 档）

**实测**：沙箱会话下 stdio MCP 每次调用重新连接（`mcp.rs:1090-1097`），有状态 MCP/REPL 会丢状态；没有 host-only 长驻会话。

**影响**：需要保持进程内状态的 MCP（浏览器、数据库会话、REPL）不可用，或每次冷启动很慢。

**建议**：按 A 档实现 host-only 长驻 MCP 会话；沙箱 stdio 才按会话重建。

### P0-8 MCP 鉴权与连接器凭据缺失

**实测**：

- `connect_http` 直接把 `headers` 原样放进请求头（`mcp.rs:246-254`），不解析 `${secrets.X}`；stdio 的 env 才解析密钥（`mcp.rs:162`）。
- 没有连接器注册表、OAuth 授权、token 刷新；市场侧有 531 个连接器目录（469 个 `mcp.json`、55 个 `cli.json`、7 个两者都有）。
- 17 个专家包提到 oauth；`lighthouse-ops` 是 HTTP MCP + auth oauth；`zhichang-friend` 依赖 `getnote` 连接器授权；`cloudbase-webdev-expert` 依赖 `cloudbase` 连接器。

**影响**：需要 OAuth 的远程 MCP 连不上；HTTP header 里的密钥只能明文写死，不能进密钥库。

**建议**：先做 HTTP headers 的 `${secrets.X}` 解析；再做连接器注册表 + OAuth 授权 + 凭据存储（按用户隔离）；CLI 型连接器（`cli.json`）可后置。

### P0-9 MCP 工具命名空间与动态工具列表缺失

**实测**：

- 插件内 MCP 工具注册为**裸工具名**（`mcp.rs:1068-1072`），多个 server 同名工具会冲突，也匹配不上技能里的 `mcp__server__tool`；全局 MCP 是 `mcp_<server>_<tool>`，也不是双下划线。
- `tools/list` 只请求一次，不处理 `nextCursor`（`mcp.rs:660-670`）；没有 `notifications/tools/list_changed` 刷新；`McpToolInfo` 只有 `name/description/input_schema`（`mcp.rs:35-40`），忽略 `annotations`。
- HTTP MCP 调用超时固定 60s（`mcp.rs:31`），市场包有 120s 的 server 声明。

**影响**：多 MCP 专家工具冲突/找不到；工具列表超过一页会漏工具；服务端动态增删工具后会话看不到；长任务 60s 被掐断。

**建议**：插件 MCP 工具统一命名 `mcp__<server>__<tool>`（或提供别名映射）；`tools/list` 支持分页与 `list_changed` 刷新；读取 `annotations` 辅助风险判断；支持 server 级 `timeout`。

### P0-10 技能运行时语义缺失

**实测**：

- `allowed-tools` 只进入 `SkillDef.tool_names`，再由 `progressive_context` 加到工具列表（`crates/pointer-core/src/skills/mod.rs:199-230`）；它不是“技能激活期间的工具限制”。且 agent 的 `allow_tools` 非空时，`resolve_tools` 直接使用它，**忽略技能带来的 `session_tools`**（`crates/pointer-core/src/agents/mod.rs:1341-1345`）。
- Pointer 工具白名单不支持 `Bash(cmd:*)` 命令模式（`crates/pointer-core/src/tools/mod.rs:174-194`）；市场包有 `Bash(browser-use:*)` 这类写法。
- `disable-model-invocation`/`user-invocable` 没有语义；`triggers` 不参与技能匹配。
- `SKILL_DIR` 在 Pointer 是**企业技能库根**（`crates/pointer-core/src/env/local.rs:197`、`crates/pointer-core/src/env/docker.rs:237`、`crates/pointer-core/src/skills/external.rs:256-283`）；市场包有 9 个把它当**当前技能目录**用（`$SKILL_DIR/scripts/...`、`$SKILL_DIR/ima_api.cjs`）。
- 参考实现的 `requires.env`/`primaryEnv` 未解析；54 个技能提到 api_key、17 个提到 oauth，但 Pointer 不会在启用时提示“缺哪个凭证”。

**影响**：技能声明“只能用这些工具”不生效；模型可调技能没声明的工具；`Bash(browser-use:*)` 无法限制；用户手动调用/模型自动调用的开关失效；按当前技能目录找脚本会失败；缺凭证时运行到一半才报错。

**建议**：明确 `allowed-tools` 为“收窄”语义（技能只能减少可用工具，不能扩权）；加 `Bash(pattern)` 命令级匹配；实现 `disable-model-invocation`/`user-invocable`；提供 per-skill 目录变量（不要复用 `SKILL_DIR` 的 org 根语义）；解析 `requires.env`/`primaryEnv` 并在启用/调用前提示。

### P0-11 技能依赖自动安装与运行时缺失

**实测**：

- 沙箱镜像只预装 python3/python3-venv/python3-pip/fonts-noto-cjk + Node 24（`docker/runtime.Dockerfile:37-42`、`:52-64`）；没有 LibreOffice、pandoc、ffmpeg、tesseract、ImageMagick、pdftoppm、dotnet。
- 没有技能依赖自动安装逻辑；只保留已有 `.venv`/`venv`，未发现自动执行 `pip install`/`npm install`/`requirements.txt`。
- 依赖扫描：python 64、api_key 54、node 29、curl 24、pip 21、mcp 16、npm 15、imagemagick 15、browser 14、powershell 14、git 10、chrome 9、libreoffice 9、oauth 6、pdftoppm 4、ffmpeg 3、pandoc 3、dotnet 1。
- 外部 CLI：`designkit` 要 `npm install -g`；`browser-use` 要 curl 安装；`westock` 安装到 `~/.local/bin` 且不改 PATH；`tcb`/`mcporter` 要 npm 全局命令；`minimax-docx` 要 `dotnet run`。
- 沙箱未配置全局 npm prefix；`~/.local/bin` 也不一定在 PATH。本机有 `soffice/pandoc/ffmpeg/tesseract/pdftoppm`，但沙箱没有；本机也没有 `dotnet`/`magick`。

**影响**：包能加载但不能执行；`minimax-docx`、`designkit-*`、`promo-page-designer` 等直接失败。

**建议**：

1. 技能启用/首次运行时执行 `setup.sh`/`requirements.txt`/`package.json`（带确认、超时、失败可见），或提供“安装依赖”按钮。
2. 沙箱镜像补常用办公/媒体命令，或按技能声明按需安装。
3. 统一全局 npm prefix 与 PATH（如 `~/.pointer/bin`），支持 `npm install -g` 到用户目录。
4. 对 `.NET`/Chrome/Playwright 这类重依赖，按需安装并明确提示，不要默认塞进基础镜像。

### P1-12 Hooks 生命周期能力缺失

**实测**：

- 只支持 `PreToolUse/PostToolUse/SessionStart/SessionEnd/PostUserLogin`（`crates/pointer-core/src/plugins/hooks.rs:48-67`）；`HookEntry` 只有 `matcher/command/fail_closed/timeout_ms/ondemand/requires_approval`（`:76-95`）。
- 缺 `UserPromptSubmit`、`SubagentStop`、`Interrupt`；缺 `type: "mcp_tool"`；缺插件根环境变量注入。
- `SessionStart` 在 Pointer 是 Run 级（`hooks.rs:54-58`），与参考实现的会话级语义不同。
- 实际样例：`long-manuscript-expert` 用 `UserPromptSubmit` + `SessionEnd`，命令依赖插件根变量和托管 Python。

**影响**：需要“每轮用户提交前注入/检查”“子智能体结束时收尾”“中断时清理”的插件无法迁移；会话级 hook 会每 Run 触发。

**建议**：加 `UserPromptSubmit`/`SubagentStop`/`Interrupt` 事件；加 `type: "mcp_tool"`（A 档）；注入插件根变量；明确 `SessionStart` 的 Run/会话语义。

### P1-13 `memory_recall` / `agent_md` 语义缺失

**实测**：至少 1 个金融包（`alice-financial-copilot`）依赖 `memory_recall(action="load", scope="agent_md")` / `memory_write` 跨会话保存凭据；Pointer `memory` 是 add/replace/remove，面向“用户/agent 笔记”，不是按 `agent_md` scope 的加载/写回。

**影响**：需要跨会话保存 OAuth/API Key 的专家无法在重启后恢复；只能每次重新登录。

**建议**：先给 `memory` 增加 `recall`/`agent_md` 兼容 scope，或提供 `memory_recall` 兼容工具；凭据本身应进密钥库，不要写进普通记忆。

### P1-14 市场搜索/安装/推荐工具缺失

**实测**：`search_plugins`/`suggest_plugin_install` 3 包、`search_and_install_skills` 1 包、`recommend-connectors`/`recommend-experts`；Pointer 没有市场搜索、插件推荐、技能安装工具。

**影响**：`qcc-company`、`tencentmap-map-assistant` 等会先搜索/推荐插件再继续；缺工具时流程中断。

**建议**：先做只读的 `search_plugins`/`search_and_install_skills` 查询接口，再做安装；安装必须走用户确认。

### P1-15 部署/PDF/内置服务缺失

**实测**：云 IDE 部署 1 包（`cloudstudio-deploy`）；PDF 处理 CLI；`skill-library` 资料库服务；`show_widget`/`widget_guidelines`（设计类技能）。

**影响**：`promo-page-designer` 的“发布为应用”、`workspace-builder` 的在线 page/数据表、设计类风格预览会缺能力。

**建议**：这些属于平台服务，优先级低于 MCP/运行时；可先提供“未配置”明确报错，避免技能静默失败。

### P2-16 连接器 CLI 管理与自更新

**实测**：连接器市场 55 个 `cli.json`（其中 7 个同时有 `mcp.json`）；`lighthouse-ops` 需要 `updates/installed.json`、`check_update.py` 自更新；`westock` 需要安装 CLI 后扫码授权；`designkit` 需要 `npm install -g` + `auth login` 轮询。

**影响**：CLI 型连接器需要安装、版本检查、登录态检查、更新，Pointer 目前没有这套生命周期。

**建议**：在连接器注册表之后做 CLI 型连接器：安装路径、版本检查、auth status、更新；先支持少量白名单，不要做通用包管理器。

## 3. 已有等价能力（不是功能缺口）

这些只需转换脚本做名称/参数映射，Pointer 已有运行时能力：

| 市场包工具 | Pointer 等价 |
|---|---|
| `Read`/`Write`/`Edit`/`Glob`/`Grep` | `file_read`/`file_write`/`file_edit`/`file_glob`/`file_grep` |
| `Bash` | `terminal` |
| `WebSearch`/`WebFetch` | `web_search`/`web_fetch` |
| `Agent`/`Task` | `run_subagent` |
| `Skill` | `skill_read`/`skill_import` |
| `ImageGen`/`VideoGen` | `image_generate`/`video_generate` |
| `AskUserQuestion` 基础问答 | `ask_user`（缺的是选项 `description`/`header` 映射、选项上限等） |
| `present_files` 的“文件交付”本身 | `MEDIA:`（缺的是 `files` 结果契约） |

## 4. 与 A 档的关系

A 档四项对应 P0-5/6/7/12 的 MCP 部分：

- MCP 工具策略/审批 → P0-5
- MCP 图片结果 → P0-6
- host-only 长驻会话 → P0-7
- `mcp_tool` hook → P1-12

但热门包还卡在 P0-1（`present_files`）、P0-2（`AskUserQuestion` 选项说明/上限）、P0-3（`ToolSearch`）、P0-8（MCP 鉴权）、P0-10（技能运行时语义）、P0-11（依赖安装）。**建议 A 档继续做，但不要把 A 档当成“支持热门专家/技能”的全部。**

## 5. 最小功能验证路径

1. **`fapiao-agent`**：`present_files` + `AskUserQuestion` + HTTP MCP（auth none）+ 本地文件；验证交付/交互/HTTP MCP 基础链路。
2. **`designkit-ppt-beautify`**：全局 npm CLI + `present_files` + `AskUserQuestion` 选项说明/正文预览图；验证外部 CLI + 交互 + 交付。
3. **`alice-financial-copilot`**：连接器凭据（或 API Key）+ `memory_recall`；验证鉴权 + 跨会话记忆。
4. **`lighthouse-ops`**：OAuth 连接器 + `tools/list` 动态刷新 + 120s 超时；验证远程 MCP + OAuth。
5. **`cloudbase-webdev-expert` / `qcc-company`**：`ToolSearch`/`DeferExecuteTool` + 多 MCP 工具；验证延迟工具与命名空间。

## 6. 待确认

- `allowed-tools` 语义：技能只能“收窄”还是可“扩权”？建议收窄，数字员工插件声明单独叠加。
- `present_files` 是新增独立工具，还是让 `MEDIA:` 同时返回 `files` 数组？建议独立工具，避免改变现有交付语义。
- `AskUserQuestion` 的选项 `description`/`header` 如何映射到 `ask_user`；单题选项上限是否放宽；正文远程预览图是否可渲染。
- `ToolSearch` 先做精确名称加载，还是直接做关键词检索；前者成本低。
- 连接器 OAuth/凭据存储与现有 `secret_store` 的关系；按用户隔离还是全局。
- `memory_recall` 是否兼容到现有 `memory`，还是独立工具；凭据不应进普通记忆。
