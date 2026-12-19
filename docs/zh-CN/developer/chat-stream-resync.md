# Web 端聊天流弱网对账（SSE gap）

[English](../../en/developer/chat-stream-resync.md) | 简体中文

## 问题

网页端通过 `GET /api/chat/:id/stream`（SSE）接收 `StreamEvent`。

路由：

| 订阅 | 收到的事件 |
| --- | --- |
| `global` | 无会话 id 的进程级事件（控制台 PTY、通道配对），以及 **当前登录用户自己的** 会话事件 |
| 具体 `conversationId` | **仅** 该会话（默认拒绝，不再把缺字段的 delta 推给所有连接） |

事件只在广播环里存活：

- 客户端慢 / 网络弱时，`tokio::broadcast` 会 **Lagged**，已发出的帧（含 `delta` / `done`）被丢掉且**不重放**
- SSE 断线重连后同样拿不到断线期间的事件

表现：

1. 服务端已落盘完整回复，界面要刷新才看到
2. UI 一直停在「执行中」（`generating` 未清，或工具 / agentTrace 仍 `running`）
3. 弱网丢 `done` 后当前会话仍显示执行中
4. **新会话首条**：`onStream` 未等 SSE 挂上就 `POST /api/chat`，广播零订阅丢帧，刷新后才看到回复
5. **后台 job 占用**：停止按钮 / 侧栏转圈 / Composer 条都认 JobSupervisor `jobs[]`（`background_jobs` 与队列快照；角标 = `jobs.length`）。`Done.backgroundRunningCount` 只在 0 时清空。**不是**只靠 `Done`，也**不是**父消息宿主行。进程重启后 JobSupervisor 为空，落盘宿主行仍可能是 `running`——对账快照是全量（未列出 = 0），禁止再用宿主行把占用灌回去。

桌面端走 Tauri 事件通道，无此 SSE 环；本对账逻辑对桌面无害（`onGap` 为空操作，`waitForChatStreamReady` 立即返回）。

## 现行策略

| 层 | 行为 |
|----|------|
| Server `chat_stream` | 广播缓冲 4096；按会话信封投递（见上文）；连接建立后立刻发一条 `: connected` 注释帧（避免 Vite/nginx 等缓冲代理拖到首个 keep-alive 才吐首字节）；可选大包 `sse_padding_*`（建连首帧 + 有真实事件后按 `sse_padding_interval_ms` 定时补发）；`Lagged` 时打 warn，并向该 SSE 连接发 `event: resync` |
| Web `onStream` | **`chat.init` 一开始就发起**（与拉项目/会话列表并行），同一 `conversationId` 多订阅者共用一条 fetch（工作区终端不再另开 `/global/stream`）；首次成功打开后才 resolve；断线期间 `waitForChatStreamReady` 为 false。收到 `resync`、流 body 结束、502/504/错误重连时调用 `onGap(reason)` |
| 发送闸门 | `dispatchChatTurn` 在 `POST /api/chat` 前 `await waitForChatStreamReady()`，避免新会话首条在零订阅时把帧丢掉 |
| 执行态对账 | `flags`：对照 dispatcher 清/置 `generating`，并用快照 `backgroundJobs` 重置后台占用（online、visibility、boot）。占用归零且宿主仍 `running` 时先按落盘句柄对齐，再处理僵尸行（见 `docs/ui/background-job-ui-consistency.md`） |
| **消息拉取** | SSE 断开类 reason 走全量 `catch_up`：`server_lagged` / `stream_ended*` / `stream_error` / `stream_gateway_error`（含兼容 `sse_gap`）。另外：（1）`flags` 清掉「服务端已结束、UI 仍 generating」时对该会话 `force` 水合；（2）`visibility` / `online` 且**当前会话仍在 generating** 时升为 `catch_up`（半开连接可能不触发 onGap）；（3）boot 恢复 generating 后补一次 `catch_up`（首连不开 onGap） |
| catch_up 水合 | `ensureMessagesLoaded({ force, silent })`，重新拉取最近回合窗口（非全量），不拨 hydrating UI。`force` 若撞上正在进行的水合，等其结束后**仍再拉一次**，避免返回竞态快照丢掉 gap 补齐 |
| 合并 | 强制水合时保留 live streaming 标志，正文/工具取与 DB 更完整的一侧 |
| Done 提示音 | `generating` 或仍有 active turn timing 时播放 |

不再做 generating 期间的定时轮询；僵死执行态依赖 SSE gap / online / visibility。


## 相关文件

- `server/src/main.rs` — `chat_stream`
- `src/lib/web.ts` — `onStream` / `waitForChatStreamReady`
- `src/stores/chat.ts` — `dispatchChatTurn` / `syncRunStateFromDispatcherQueue` / `resyncAfterStreamGap`
