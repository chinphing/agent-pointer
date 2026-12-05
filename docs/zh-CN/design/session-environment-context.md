# 执行环境收口设计稿：ProcessCtx / SessionCtx

> **状态**：设计定稿，按阶段实施。阶段 1 进行中。

## 1. 背景

### 1.1 问题

容器档位下，模型循环、工具调度、子智能体 spawn 都在**宿主进程**里跑，只有 shell 命令和文件读写被转发进容器。于是「这个路径在不在」这类判断，问的是宿主文件系统，而路径可能是容器内的 guest 路径。

这个错配不会在本地档位暴露：本地档位下「没有会话环境」恰好等于「用宿主 fs」，而文件本来就在宿主上。所以本地测试全绿，容器才炸。

2026-12-03 的一次审计确认了 **13 处**仍会撞上该问题，其中 5 处是硬失败（`run_subagent` 工作区校验、terminal 显式 cwd、绝对路径 glob、插件 hooks、`MEDIA:` 产物）。这 5 处已修，但**根因未除**。

### 1.2 根因

当前绑定模型有两层：

```rust
thread_local! { static CURRENT_ENV: ... }        // 同步紧作用域内有效
tokio::task_local! { static TURN_SNAPSHOT: ... } // 挂在 task 上，跨 await 有效
```

- `current_session()` = 线程槽（token 匹配）→ 回合快照 → 都没有返回 `None`。
- **全仓只有一处安装快照**：`chat_service/session_inner.rs:113` 的 `run_turn`。

因此空档有四类机理：

| 类 | 机理 | 实例 |
|---|---|---|
| 1 | **生命周期错配**：绑定挂在回合上，工作在回合外 | 插件 PostUserLogin 钩子、设置页保存、插件 enable/disable/uninstall、MCP watchdog、curator 后台保洁 |
| 2 | **传播缺失**：`tokio::task_local` 不跨任务继承 | 80 处 `tokio::spawn` / `spawn_blocking` 中重放者屈指可数 |
| 3 | **解析时机**：环境在回合开头才解析 | 回合早期、沙箱尚未创建时的首批调用 |
| 4 | **路径没接进来**：历史代码只考虑本机档位 | 5 处 P0 全部属于此类 |

结论：**只要上下文靠「查」而不是「传」，空档就会持续存在**；静默回落则保证这些空档在本地永远看不见。

### 1.3 参照系

| | Codex | Hermes | Pointer |
|---|---|---|---|
| 形态 | 单用户本地 | 单用户 CLI + 网关 | 桌面单用户 **+** 服务端多租户 |
| 一个进程服务几个用户 | 1 | 1 | N |
| 沙箱 | 每条命令一个 OS 沙箱 | backend 抽象，按会话选 | 每用户常驻容器 + 桌面 |
| 上下文传递 | `Session` 对象显式传 | `session_id` 参数 + 状态显式重建 | 隐式绑定 + 回落 |

Codex 与 Hermes 的共同点：**没有「当前环境」这种隐式单例**。它们的「会话」在一个进程内天然唯一，所以显式传参几乎无成本。Pointer 的难点是桌面与服务端共用一套代码，一个进程里可能同时存在 N 个用户环境。

### 1.4 术语

| 术语 | 含义 |
|---|---|
| 宿主（host） | 运行 pointer-server / 桌面 App 的那台机器 |
| 会话环境（session env） | 某个用户会话的执行环境：本地档位是宿主，容器档位是容器 |
| guest 路径 | 只在会话环境内成立的路径，如 `/data/workspaces/default`、`/home/pointer/.pointer` |
| 环境对象 | `Arc<dyn Environment>`，文件与命令操作的唯一入口 |

## 2. 现状（代码事实）

| 项 | 数量/位置 |
|---|---|
| `*_in_session` 调用点 | 62 |
| `current_env()` / `require_env()` 调用点 | 61 |
| `tokio::spawn` / `spawn_blocking` | 80 |
| 裸宿主 fs 调用（含测试） | 约 640 |
| 已有架构守卫 | `env/mod.rs:1586` `tool_and_media_layers_do_not_bypass_environment` |
| 守卫扫描范围 | 仅 `tools`、`media`、`agents/coder` |
| 守卫匹配模式 | `std::fs::`、`tokio::fs::`、`fs::read`…**缺 `Path::exists` / `is_dir` / `is_file` / `canonicalize`** |
| 守卫豁免粒度 | 文件级 + 文字理由 |

已有守卫是最接近目标的机制，本方案**扩展它**，不另起一套。

## 3. 目标与非目标

### 3.1 目标

1. 任何文件/命令操作都必须持有一个环境对象，**不存在绕过通道**。
2. 「没有环境」在编译期不可表达，而不是运行期返回 `None` 后回落。
3. 回合外入口（登录、设置页、后台循环）有明确的构造路径。
4. 新增代码不可能再引入同类问题，且有门禁证明。

### 3.2 非目标

- 不引入第二套沙箱机制。
- 不改桌面端的单用户语义。
- 不在本方案内处理 P1 的功能缺陷（`read_lints` 工具链探测等），它们随阶段 3 顺带修。

## 4. 设计

### 4.1 核心原则

> **一次执行只有一个环境，且必须显式持有；环境只有一个来源——`Environment` 实现。**

宿主不是「绕过环境的通道」，而是**环境的一种实现**。因此不存在 `Ctx::Host` 分支，只有「哪个环境实例」。

### 4.2 类型

三层上下文，**嵌套委托**，不是三个平行类型：

```rust
/// 进程级：进程启动时构造一次，无身份。
pub struct ProcessCtx {
    env: Arc<dyn Environment>,   // 宿主环境
}

/// 用户级：某个用户的执行环境（容器档位是容器，本地档位就是宿主）。
pub struct UserCtx {
    process: Arc<ProcessCtx>,
    user_id: String,
    env: Arc<dyn Environment>,   // 该用户的环境
}

/// 会话级：每回合 / 每请求构造。
pub struct SessionCtx {
    user: Arc<UserCtx>,
    conversation_id: String,
    workspace: PathBuf,
}
```

规则只有一条：**从内层往外层找，能用内层就不用外层**。`SessionCtx.io()` 委托给 `user.env`，`UserCtx.home_root()` 委托给 `user.env`，只有读宿主专属资源时才用 `ProcessCtx`。

**三层 ctx ≠ 三个环境**。环境只有两个实例：宿主环境、用户环境。会话不换环境，只加会话信息。所以 `SessionCtx` 不需要重复持 `user_id`——从 `user` 取。

```rust
trait Environment {
    fn read(&self, path: &Path) -> Result<Vec<u8>>;
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    fn metadata(&self, path: &Path) -> Result<Metadata>;
    fn list_dir(&self, path: &Path) -> Result<Vec<PathBuf>>;
    fn canonicalize(&self, path: &Path) -> Result<PathBuf>;
    fn exec(&self, cmd: &Command) -> Result<Output>;
    // ...
}
```

### 4.2a 选哪个 ctx：按路径侧，不按资源类型

同一份内容在宿主和容器里各有一个路径，内容相同，路径不通用。选错必失败。

| 资源 | 宿主路径 | guest 路径 |
|---|---|---|
| system 技能 | `{app_data}/skills` | `/home/pointer/.pointer/skills/system` |
| org 技能 | `{app_data}/org-skills` | `/home/pointer/.pointer/skills/org` |
| user 技能 | `{app_data}/users/<key>/home/.pointer/skills` | `/home/pointer/.pointer/skills/user` |
| 用户插件 | 同上 user home 下 | 同上 |
| app data / 日志 / 配置 | 宿主专属 | 无 |

规则：

```rust
// 手里是 guest 路径 → 会话 / 用户 ctx
ctx.io().read("/home/pointer/.pointer/skills/system/x/SKILL.md")

// 手里是宿主路径 → ProcessCtx
process_ctx.io().read("{app_data}/skills/x/SKILL.md")
```

**共享技能不是"永远只读"**：挂载是 `ro`，但 **admin 会话是 rw**（`env/mounts.rs:115`）。所以管理员改 system/org 技能，走的也是会话环境——他容器里那份是读写挂载，改的就是宿主 `{app_data}/skills`。

**资源归属与可用 ctx**：

| 操作对象 | 用哪个 ctx | 说明 |
|---|---|---|
| app data、日志、配置、安装目录、server 插件 | `ProcessCtx` | 宿主专属，不在任何挂载点内 |
| system/org 技能（读，或 admin 写） | `SessionCtx` / `UserCtx` | 容器里已挂载，零映射 |
| user 技能、用户插件、用户 MCP | 该用户的 `UserCtx` | 不能借别人的身份 |
| 工作区、会话附件、回合产物 | `SessionCtx` | 会话内路径 |

**"借用用户身份"只在只读共享这一格成立，而且被 `ProcessCtx` 替代更好**——借用会把"读系统资源"绑死在"有人在线"上，是假依赖。

### 4.3 三个不变量

| # | 不变量 | 强制方式 |
|---|---|---|
| 1 | `std::fs` / `tokio::fs` / `Path::exists` 等只允许出现在 `env/` 实现内 | clippy `disallowed_methods`，crate 根 `deny`，`env/` 内 `allow` |
| 2 | `ProcessCtx` 只能在 `bootstrap` 构造 | 构造函数 `pub(crate)`，全仓唯一调用点 |
| 3 | `ProcessCtx` 只暴露具名资源，不暴露通用读写 | API 面快照测试 |

### 4.4 ProcessCtx 的边界

允许的具名资源（首批）：

| 资源 | 用途 |
|---|---|
| `app_data()` | 应用数据根 |
| `logs()` | 日志目录 |
| `config()` | 服务器配置文件 |
| `user_home(user_id)` | 用户数据树根（宿主侧） |
| `cache()` | 缓存目录 |
| `temp()` | 临时目录 |
| `install()` | 安装目录 / 可执行文件定位 |
| `media_store()` | 媒体库 |
| `skills_root()` | 技能宿主根 |
| `plugins_root()` | 插件宿主根 |

**不接受** `ProcessCtx::read(path)` 这类通用接口——一旦开放，所有代码都会走它，等同于没有收口。

### 4.5 长生命周期子系统：构造时注入

**实施时的修正**（2026-12-03，阶段 2 审计）：本节原先假设这四个子系统会查环境，实际不成立。

| 子系统 | `current_env()` | 实际的注入形状 |
|---|---|---|
| `conversation_store/` | 0 | `ConversationStore::open(path)`，路径由调用方给 |
| `task_board/` | 0 | `TaskBoardSqlite::open(path)` + `with_persistence(db)`，已是构造注入 |
| `logging` | 0 | `init_runtime_logging(log_dir)`，目录由调用方给 |
| `media/store.rs` | 5 | **per-call 会话作用域**，不是进程级资源，归阶段 3.4 |

所以「注入 `Arc<dyn Environment>`」在这里是错的目标：给它们塞一个 `ProcessCtx::env()`（即宿主环境）会把宿主路径视图带进会话命名空间，正是 §1.1 要消灭的错配。

**真正的注入点是 app_data 根**：四个子系统目前都直接调 `storage::app_data_dir()`（共约 18 处 / 6 个文件），应统一走 `host::app_data()`，行为完全等价，且把「宿主资源只有一个来源」落到实际调用上。

`media/store.rs` 的 5 处（`model_visible_path`、`session_display_path`、`resolve_user_rel_host`、`ensure_preview_stays_in_session`、`read_file_preview`）要的是**这一次调用的**会话环境，随阶段 3.4 改成显式 `&SessionCtx`。

门禁：`env/mod.rs` 的 `long_lived_subsystems_do_not_look_up_the_session_env` 冻结现状——前三个子系统期望 0（新增一处即红），`media/store.rs` 冻结 5 处并注明阶段 3.4 的出处。

### 4.6 与现有 API 的关系

| 现有 | 处置 |
|---|---|
| `env::current_env()` / `current_session()` | 阶段 3 删除 |
| `env::*_in_session()` 系列 | 阶段 3 删除，改 `ctx.io()` |
| `EnvironmentGuard` / `TURN_SNAPSHOT` | 阶段 3 删除 |
| `env::effective_env()` | 保留，作为 `ProcessCtx` 的构造来源 |
| `decide_session_io()`（2026-12-03 新增） | 阶段 1 保留，作为过渡期的显式失败点；阶段 3 随 `*_in_session` 一并删除 |

## 5. 分阶段实施

### 阶段 1：封宿主（3–4 天）

**目标**：让「裸碰宿主」在工具层不可能，并让清单可见。

| 步 | 内容 |
|---|---|
| 1.1 | 新建 `crates/pointer-core/src/host/`，实现上表 10 个具名资源，全部返回 `PathBuf` 或 `Arc<dyn Environment>`，不含通用读写 |
| 1.2 | `bootstrap` 构造唯一 `ProcessCtx`，`pub(crate)` 构造函数 |
| 1.3 | `clippy.toml` 增加 `disallowed-methods`：`std::fs::*`、`std::path::Path::exists/is_file/is_dir/canonicalize`、`tokio::fs::*`、`dirs::*`、`tempfile::*` |
| 1.4 | `lib.rs` 加 `#![deny(clippy::disallowed_methods)]`；`env/` 与 `host/` 模块内 `allow` |
| 1.5 | 扩展守卫测试：扫描范围扩到全 `src/`；模式补齐 `Path` 方法；豁免改为**模块路径 + 具名资源** |
| 1.6 | 加 API 面快照测试，冻结 `host` 模块的公开函数列表 |

**验收**：

- `cargo clippy --workspace --all-targets -- -D warnings` 通过（CI 需新增 clippy 步骤）。
- 守卫测试在全 `src/` 上通过，且故意在 `skills/` 里加一行 `std::fs::write` 会让它失败（红→绿验证）。
- `host` 模块公开函数集合与快照一致。
- 现有测试全绿，无行为变化。

**回滚**：只新增门禁与模块，不改业务逻辑，可单独 revert。

### 阶段 2：注入（3–5 天）

**实施结果**（2026-12-03）：目标按 §4.5 修正——注入点是 **app_data 根**，不是 `Environment`。

| 步 | 内容 |
|---|---|
| 2.1 | 审计四个子系统的环境查询：三个为 0，`media/store.rs` 的 5 处属会话作用域 |
| 2.2 | 四个子系统改走 `host::app_data()`（约 18 处 / 6 个文件），行为等价 |
| 2.3 | 守卫测试冻结现状：前三个期望 0，`media/store.rs` 冻结 5 处 |

**验收**：守卫测试红→绿双向验证通过；测试全绿；`media/store.rs` 的 5 处保留并注明阶段 3.4 出处。

### 阶段 3：传参（分六个子阶段）

**实施进度**（2026-12-03）：

| 子阶段 | 状态 | 结果 |
|---|---|---|
| 3A UserCtx 原语 | ✅ | `env_for_user` + `UserCtx` + 按用户缓存 + warm/evict；`SessionCtx` 改嵌套持有 |
| 3B A 类工具处理器 | ✅ | `read_lints` 5→0、`computer` 4→0、资源清单 4→0；后台 terminal 带 ctx |
| 3C 插件回合外入口 | ✅ | 五个入口接 `UserCtx`；修复 Local 档位也报「插件不存在」的回归 |
| 3D 后台循环按用户 | ✅ | watchdog 拆全局/插件两段；curator 服务端禁用、桌面按用户 |
| 3E skills/media/worktree | ✅ | `external.rs` 34→0、`provenance.rs` 9→0、`media/store.rs` 5 处隐式查询→0、`worktree` 时间戳 |
| 3F-1 工具路径收尾 | ✅ | `tools/` 生产代码隐式查找归零；删 `Option<&SessionCtx>` 与过渡 `None` 分支 |
| 3F-2 其余模块迁移 | ✅ | `env/` 外 `*_in_session` 64→0、`current_env`/`require_env` 17→0（剩余全在测试体） |
| 3F-3 删除环境侧死代码 | ✅ | 删 `*_in_session` 9 个、`decide_session_io` / `SessionIoDecision`、`require_env`；`current_env` / `SessionIo` 仍有生产调用，保留 |

3F-3 只清**环境侧**零调用 API。`current_session` / `EnvironmentGuard` / `TURN_SNAPSHOT` 承载的是**身份**
（`session_user_id`）与回合快照，不只是执行环境；`current_env` 是 `effective_env` / `session_io_env` 的取值原语；
`SessionIo` / `session_io` 仍被 `workspace_delegation::resolve_explicit_workspace_root` 与 `io_for_path` 的生产路径调用。
删它们属于独立的「身份显式化」改造，不在 3F-3 范围内。

附录里 13 处问题**全部覆盖**（3B/3C/3D/3E）。3F-2/3F-3 是纯收尾，消除回归风险，不修具体缺陷。

**残留事项**（3F 之后仍存在，需单独立项）：

| 事项 | 状态 | 说明 |
|---|---|---|
| 身份显式化 | ✅ 已完成 | 下游改显式传参；插件注册表 12 个方法收显式 `scope`，`current_plugin_scope` 删除。只剩入口（`scan_bound` / `AppState::plugin_scope`）与测试辅助读绑定 |
| `env::host_env()` 可重入死锁 | ✅ 已修复 | `host_env()` 构造只算路径（`LocalEnv::new(home)`），不读设置，初始化链不会回到自身；临时的 `host_io()` 已合并删除。子进程门禁测试在「设置加载即 panic」的探针下构造 `host_env()` |
| 单测兜底目录残留 | ✅ 已修复 | 挪到 `{target}/pointer-core-test-app-data/<pid>`，`cargo clean` 一并清掉 |
| `apply_plugins` 8 个参数 | 不处理 | 6 个是不同 registry，天然并列；收成结构体只是换写法，读起来多一层跳转 |
| server 缺 MCP `degraded` 叠加 | ✅ 已修复 | 抽出 `PluginView::from_record_with_degraded` + `AppState::plugin_view`，tauri 与 server 共用 |
| `pointer_skills_dir()` 仍走 `process_io()` | ✅ 已修复 | 拆成纯路径 `pointer_skills_dir()`（只读 `POINTER_SKILLS_DIR` / `POINTER_HOME` / home，不建目录、不碰环境）与 `ensure_pointer_skills_dir(env)`；`host::skills_root()` 与 `skills_dir` / `apply_skill_dir_env` 的宿主回落显式走确保版本 |


试点只覆盖 `tools/`。剩余工作按"风险从低到高"拆成六个子阶段，每个独立可回滚。

| 子阶段 | 内容 | 依赖 | 估时 |
|---|---|---|---|
| **3A** | `UserCtx` 原语：`env_for_user()` + `UserCtx` + 按用户缓存 + 登录预热 / 登出清理 | 无 | 4–6 天 |
| **3B** | A 类工具处理器：`agents/computer`、`session_search`、`task_board`、`read_lints` 改用现成 ctx | 无 | 2–3 天 |
| **3C** | B1 有身份入口：插件 `enable`/`disable`/`uninstall`、设置页改走 `UserCtx` | 3A | 1–2 天 |
| **3D** | B2 后台循环：curator、插件段 MCP watchdog 改成按用户遍历 | 3A | 2–3 天 |
| **3E** | `media/`、`worktree/` 收口（`media/store.rs` 的 5 处 per-call 作用域） | 3A | 2–3 天 |
| **3F** | 删除隐式绑定：`current_env` / `*_in_session` / `EnvironmentGuard` / `TURN_SNAPSHOT` / `decide_session_io`，并清掉 `path.rs`、`terminal.rs` 的过渡 `None` 分支 | 3B–3E | 3–4 天 |

合计 **15–20 人日**。

#### 3A：UserCtx 原语

| 步 | 内容 |
|---|---|
| 3A.1 | `session_env::env_for_user(user_key)`：按 `u:<user_key>` 前缀查缓存（或维护 user→cache_id 映射） |
| 3A.2 | `UserCtx { process: Arc<ProcessCtx>, user_id, env }`，`SessionCtx` 改为持有 `Arc<UserCtx>` 并去掉重复的 `user_id` |
| 3A.3 | `user_ctx::get_or_create(uid)` + 按用户缓存；拿不到环境即**报错**，不回落 |
| 3A.4 | `warm(uid)` 登录预热（失败退回懒创建）、`evict(uid)` 登出清理 |
| 3A.5 | 测试：缓存一致性、并发、登出清理、容器建失败 |

#### 3D 的关键判断

`mcp_watchdog_cycle` 里混了两类：全局 MCP（进程级，**不需要身份**，保持现状）与插件声明的 MCP（用户树，需要按用户）。拆分而不是整体加身份。

curator 只在桌面端有意义（服务端用户看不到归档结果，且每 30 分钟为每个用户起一次容器访问成本不低），**服务端直接禁用**，桌面保留。

#### 阶段 3 的试点结论（已完成部分）

| 指标 | 预估 | 实际 |
|---|---|---|
| `tools/` 环境调用点 | 15 | 15（9 `current_env` + 6 `require_env`） |
| 改动文件 | 「tools/ 全部」 | **41**（其中 14 个在 `tools/` 外） |
| 代码改动 | — | 601 插入 / 394 删除 + 新增 269 行 |

`ToolHandler` 是 `Arc<dyn Fn(Value) -> Result<String>>`，要显式传 ctx 就必须改类型，而它在 `tools/` 之外还有 14 个注册点，所以「只改 tools/」在物理上不成立。迁移后工具执行路径上的隐式查找为 0。

**试点的三个决策**：

1. `ToolHandler` 签名变更**接受**——双轨（另加 `session_handler`）会长期更难维护。
2. 过渡期 `None` 分支**接受**，作为 3F 的欠账。
3. `SessionCtx` 不持有 `SessionEnv`——后者正是 3F 要删除的隐式绑定机制。

**最终验收**：

- 全仓 `current_env()` 与 `*_in_session` 归零。
- 容器真机：`run_subagent`、带显式 `cwd` 的 terminal、绝对路径 glob、插件 hooks、`MEDIA:` 产物五项全部正常。
- 守卫测试在 `deny` 下编译通过。

## 6. 门禁

| 层 | 机制 | 覆盖 |
|---|---|---|
| 编译期 | clippy `disallowed_methods` + crate 根 `deny` | 新代码写不出裸宿主调用 |
| 测试期 | 扩展后的架构守卫测试 | 存量泄漏、clippy 看不见的宏内调用 |
| 评审期 | `host` API 面快照 | 新增宿主资源必须显式评审 |

## 7. 风险与对策

| 风险 | 对策 |
|---|---|
| clippy 漏掉宏内或别名调用 | 补 `disallowed-types`（`File`、`OpenOptions`）；守卫测试兜底 |
| `tokio::fs` 被漏禁 | 单独列入 `disallowed-methods`，不依赖 `std::fs` 覆盖 |
| 测试代码大量临时文件 | 按模块 `#[cfg(test)]` 内 `allow` |
| `ProcessCtx` 变成新后门 | 构造点唯一 + 只给具名资源 + API 面快照 |
| 阶段 3 期间测试长期红 | 按模块拆 PR，每 PR 独立可回滚 |
| 门禁过严导致开发效率下降 | 阶段 1 只对 `tools/ skills/ plugins/` 强制，其余模块阶段 3 再开 |

## 8. 整体验收

1. `cargo clippy --workspace --all-targets -- -D warnings` 通过。
2. `cargo test -p pointer-core --lib` 全绿，架构守卫测试覆盖全 `src/`。
3. 容器真机五项验证通过（见 5.3 验收）。
4. 全仓 `current_env()` / `*_in_session` / `TURN_SNAPSHOT` 归零。
5. 桌面端单用户行为不变：`entry=desktop` 时 `SessionCtx` 由宿主环境构造，行为与今日一致。

## 9. 附录：13 处问题与阶段映射

| # | 位置 | 机理 | 子阶段 |
|---|---|---|---|
| 1.1 | `app_state.rs:913/994/1009` 插件 enable/disable/uninstall | 回合外 | **3C** |
| 1.2 | `app_state.rs:794` MCP watchdog | 回合外 | **3D** |
| 1.3 | `skills/curator.rs:36` | 回合外 | **3D** |
| 1.4 | `plugins/external_probe.rs:41` | 回合外 | **3C** |
| 2.1 | `dispatch/terminal.rs:445` 后台 job | 传播缺失 | **3B** |
| 3.1 | `session_inner.rs:300` memory 早于环境解析 | 解析时机 | **3F** |
| 3.2 | `tools/file/path.rs:660` 无绑定直接放行 | 解析时机 | **3F** |
| 4.1 | `skills/external.rs:80/504/595/718` 导入链 | 路径未接入 | **3E** |
| 4.2 | `agents/mod.rs:1126` 资源清单 | 路径未接入 | **3B** |
| 4.3 | `plugins/activation.rs:96/134/190/205` | 路径未接入 | **3C** |
| 4.5 | `plugins/tool_provider.rs:85/149` | 路径未接入 | **3C** |
| 4.6 | `read_lints/mod.rs:301-316` | 路径未接入 | **3B** |
| 4.7 | `worktree/mod.rs:507` | 路径未接入 | **3E** |
| 4.8 | `skills/provenance.rs` 多处 | 路径未接入 | **3E** |

> 已修的 5 处 P0（`workspace_delegation`、`parse_terminal_cwd`、`resolve_absolute_glob_prefix`、`parse_hooks_file`、`media` 的 `MEDIA:` 产物）不在此表，它们由 2026-12-03 的 `fix(session-io)` 提交处理。

## 10. 同类结构问题（2026-12-03 扫描）

`host_env` 那个环暴露的是三类结构性毛病，全仓扫过一遍（60+ 处静态初始化逐个看）：

| 类型 | 判据 | 处置 |
|---|---|---|
| **A. 惰性初始化依赖运行时状态** | 初始化体读设置 / 身份 / 用户布局 / 环境对象 | A1 迁移 Once 被烧掉 ✅、A2 档位首次读取定型 ✅、A3 字体缓存 Err ✅、A4 沙箱探测缓存失败 ✅ |
| **B. 路径函数带副作用或要环境对象** | 名字是 `*_dir()` 却建目录 / 读设置 / 调 `process_io()` | B1 `pointer_skills_dir` 拆纯路径 ✅ |
| **C. 单例 + 线程级身份** | 全局缓存内容取决于当时线程绑定 | C1 跨 await 的 `thread_local` 工作区 ✅、C2 `media_abs_path` 隐式身份 ✅ |

**仍存在、已知未修**：

| 事项 | 说明 |
|---|---|
| `pointer_home_dir()` 仍会建 `~/.pointer` | 与 B1 同类；动它要改 `POINTER_HOME` 语义面，单独立项 |
| `sub_agent.rs` 的 `_env_guard` 跨整个子 agent 循环持有 | 与 C1 同类气味，本次只处理了 workspace |
| `token_usage_store` 单库无 user 列 | 多租户下无法按用户归属用量，属设计缺口，需产品确认 |
| `env::deployment_is_remote()` 的 `OnceLock` | 与 A2 同族，但只缓存成功值、不读设置/身份，已收口 |
| `pointer-channels` 3 条图表用例在本机（macOS 缺字体/渲染器）失败 | 改动前即红，与结构问题无关 |

**判据固化**：新增惰性初始化时，初始化体**只能**做纯计算（读 env var、拼路径、读编译期常量）；一旦需要设置 / 身份 / IO，必须改成显式参数或在 bootstrap 里按序完成。

## 11. 文件 IO 的收口：一个接口 + 一个能力位

**决策**：文件 IO 一律走 `Environment`。调用方不判断「是不是宿主」。唯一的能力位只用于接口表达不了的事，并且必须在白名单内。

### 11.1 能力位

```rust
pub trait Environment {
    /// 这个环境的存储就是宿主文件系统本身（没有第二处）。
    /// 默认 false；只有 LocalEnv 覆写为 true。
    /// 子类不继承：新增实现默认 false。
    fn uses_host_filesystem(&self) -> bool { false }
}
```

`kind()` 表示档位（Local / Headless / Desktop），能力位描述存储位置。`LocalEnv::for_user` 是 Local 档位，但只挂用户的两棵树：档位相同，存储不同，两件事不能合成一个判断。

生产实现只有三个：`LocalEnv` 覆写为 `true`；`EnvdBackedEnv` 取默认值 `false`，Docker 档位与远端档位都用它（`RemoteEnv` 就是 `EnvdBackedEnv<RemoteControl>`）。

### 11.2 三条调用规则

| # | 规则 |
|---|---|
| R1 | 文件 IO 一律走 `env.*`（`read_file` / `write_file` / `create_dir_all` / `rename` / `remove_file` / `remove_dir_all` / `canonicalize` / `walk` / `metadata`…），不写 `std::fs`。Local 环境内部自己碰宿主，调用方无感 |
| R2 | 不调 `uses_host_filesystem()` 做分支，除非在白名单内（宿主 git、ripgrep 快路径、LSP） |
| R3 | 不出现「拿不到环境」。每个入口都必须能解析出一个环境，解析失败即报错 |

### 11.3 后台任务取环境

```rust
pub enum EnvUse { Turn, Background, Bootstrap }
pub fn user_env(user_id: &str, use_: EnvUse) -> Result<Arc<dyn Environment>>;
```

| 用途 | Local 档位 | Docker 档位 | Remote 档位 |
|---|---|---|---|
| `Turn` | `SessionEnv::open_local` | 会话容器 | 远端会话 |
| `Background` | `SessionEnv::open_local` | **必须等容器**：复用已存在的容器；没有就报错 | 复用已存在的远端 |
| `Bootstrap` | `LocalEnv::for_user(layout)` | 同左 | 同左（仅建环境期） |

Docker 档位下后台任务必须等容器（用户已拍定），不用宿主视图兜底。理由是后台任务碰的是用户卷，就该在该用户的环境里碰；卷不在宿主上时，宿主视图会写到空处。代价是后台同步可能需要容器在场。

### 11.4 建环境期的物化：显式 `Bootstrap`

建环境流程里，技能物化发生在环境建好之前，先有鸡后有蛋。解法是给一个显式的 `Bootstrap` 用途：

```
ensure_user_layout(uid, conv)
  → bootstrap = LocalEnv::for_user(layout.home, layout.data, workspace)   // uses_host_filesystem = true
  → materialize_all(&bootstrap)                                            // 走接口写
  → SessionEnv::try_new(real_env, scope)
```

`Bootstrap` 的调用点只有三处，由守卫锁住：`SessionEnv::open_local`、`settings_user_env`、`org_sync` 的用户循环。

### 11.5 迁移形态

```rust
// 改前
fn materialize_all_for_user(uid: &str) {
    let home = user_data_paths::user_home(uid)?;
    std::fs::create_dir_all(home.join(".pointer/skills/user"))?;
    std::fs::copy(src, dst)?;
}

// 改后
fn materialize_all(env: &dyn Environment) {
    let home = env.home_root();
    env.create_dir_all(&home.join(".pointer/skills/user"))?;
    env.copy_file(src, dst)?;
}
```

Local 档位下 `env.create_dir_all` 内部就是 `std::fs::create_dir_all`。零开销，无分支，无两套代码。

### 11.6 守卫

| 守卫 | 现状 | 目标 |
|---|---|---|
| `HOST_ACCESS_EXEMPTIONS` 里 8 条 `UserVolume` | 全部豁免 | 只剩**明确保留项**（用户卷定义处 / 部署期迁移 / 宿主进程与运维目录 / 宿主概念），按理由长期保留；其余模块归零删行 |
| `uses_host_filesystem()` 调用点 | 不存在 | 白名单 3 处 |
| `env/` 外拼 `users/{key}` 路径 | 无检查 | 禁止；用户卷路径只能来自 `env.home_root()` / `data_root()` |

### 11.7 参照 Hermes 的理由

Codex 不把计算搬到容器，命令就在用户环境里跑，只用权限档案（`:read-only` / `:workspace` / `:danger-full-access`）限制。它没有第二处存储，所以不需要这层抽象；代价是做不到每用户独立持久化的数据卷。

Hermes Agent 有 7 种终端后端，统一在 `BaseEnvironment` 下，用 `uses_host_filesystem` 一个能力位区分「宿主就是存储」。文件工具一律走 `environment.execute()`，只有声明了该位为 `true` 的 Local 环境走宿主快路径，且子类不继承。

本项目已有 `Environment`（28 个方法，覆盖读写、建删、改名、列目录、`walk`、`exec`），所以不新增抽象，只补能力位并把调用点收进来。

### 11.8 分步

| 步 | 内容 | 处数 | 风险 | 状态 |
|---|---|---|---|---|
| 1 | 加能力位 + 三个实现 + 守卫 | ~10 行 | 无 | 已完成 |
| 2 | `user_env()` 入口 + Bootstrap 白名单 | ~40 行 | 无 | 已完成 |
| 3 | 媒体（`media/store.rs` 写路径，收尾时连读路径与 `register_sandbox_output_file` 一起迁完） | 35 | 中：上传主路径 | 已完成 |
| 4 | 记忆（`memory/store.rs`） | 9 | 低，但坏了静默 | 已完成 |
| 5 | 技能/插件 | 113 | 中：后台线程 | 已完成（只留 `skills/shared_link.rs` 4 处：`Environment` 缺 symlink API） |
| 6 | 工作区 / 其余 | 48 | 高：涉及 git、文件锁 | 已完成（只留 `tools/file/path.rs` 8 处、`workspace_service.rs` 7 处两条宿主概念保留项） |
| 7 | 守卫收紧到 `UserVolume` 只剩明确保留项 | — | — | 已完成：14 → 8 条 |

收尾后的 `UserVolume` 条目（8 条 / 90 处）：`user_data_paths.rs` 41、`storage_migration.rs` 12、`login_hooks.rs` 11、`tools/file/path.rs` 8、`workspace_service.rs` 7、`secret_store.rs` 4、`skills/shared_link.rs` 4、`console_session.rs` 3。媒体层（`media/*`、`webhook_attachment.rs`、`media_generation/save.rs`）与 `user_tree.rs` 已全部归零删行。
