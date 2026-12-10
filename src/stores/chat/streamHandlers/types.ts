import type { Ref } from 'vue'
import type {
  BackgroundJobView,
  ChatMessage,
  ComputerMonitorPickRequest,
  Conversation,
  TaskBoardDocument,
  TerminalInputRequest,
  ToolCall
} from '../../../types/chat'

export interface ContextCompressingState {
  scope: string
  messageId?: string
  insertBeforeMessageId?: string
  subAgentId?: string
  subAgentName?: string
  startedAt: number
}

export interface ConversationRunStatePatch {
  generating?: boolean
  activeMessageId?: string | null
  contextCompressing?: ContextCompressingState | null
  /** Ephemeral run-status line for the live turn; `null` clears it. */
  runStatusText?: string | null
}

export interface StreamHandlerContext {
  conversations: Ref<Conversation[]>
  currentId: Ref<string | null>
  computerMonitorPickRequest: Ref<ComputerMonitorPickRequest | null>
  terminalInputRequest: Ref<TerminalInputRequest | null>

  ensureImConversation(conversationId: string, title?: string): void
  ensureCronStreamConversation(conversationId: string): void
  findMessage(
    messageId: string,
    preferConversationId?: string
  ): { conv: Conversation; msg: ChatMessage } | null
  persistMeta(): void
  markMetaDirty(id: string): void
  persistAppend(conversationId: string): void
  /**
   * Drop stale error cards once a run completes: a failed turn's card is
   * transient noise, so it leaves both memory and disk.
   */
  pruneStaleErrorMessages(conversationId: string): void
  /**
   * Record a turn failure as run state instead of a transcript row. The strip
   * lives and dies with the turn it belongs to.
   */
  setRunError(conversationId: string, error: { text: string; userMessageId: string }): void
  /** Live check: capture rawContent (debug wire data) only while the raw-content view is enabled. */
  rawContentCaptureEnabled(): boolean
  showUiToast(message: string, level: 'success' | 'warning' | 'error'): void

  patchRunState(id: string, patch: ConversationRunStatePatch): void
  clearRunState(id: string): void
  clearAllRunStates(): void
  isConversationGenerating(id: string): boolean
  setBackgroundJobCount(id: string, count: number, jobs?: BackgroundJobView[]): void
  hasBackgroundJobs(id: string): boolean
  /**
   * Occupancy is 0: pull persisted host rows if memory still shows「后台执行中」,
   * then only mark true zombies interrupted.
   */
  reconcileBackgroundHostsWhenOccupancyEmpty(id: string): void
  hasInFlightToolCalls(msg: ChatMessage): boolean

  applyTaskBoardDocument(
    convId: string,
    storeKey: string,
    doc: TaskBoardDocument,
    anchorMessageId?: string
  ): void
  applyTaskBoardDocumentDebounced(
    convId: string,
    storeKey: string,
    doc: TaskBoardDocument,
    anchorMessageId?: string
  ): void
  refreshTaskBoard(
    conversationId: string,
    taskId?: string,
    anchorMessageId?: string
  ): Promise<void>

  handleTerminalToolCallStatus(
    messageId: string,
    toolCallId: string,
    status: ToolCall['status'],
    traceId?: string,
    scopedMessageId?: string
  ): void
  syncTerminalLivePopupOutput(
    messageId: string,
    toolCallId: string,
    traceId?: string,
    scopedMessageId?: string
  ): void
  dismissTerminalLivePopup(): void
  clearTerminalInputRequest(toolCallId: string): void

  scheduleDesktopNoticeRemoval(conversationId: string, messageId: string): void
  applySessionAgentToConversation(
    conv: Conversation,
    leadAgentId: string
  ): void
  loadActiveComposerDraft(conversationId: string | null): void
  refreshConversationMessages(conversationId: string): void
  /**
   * After force-send / stop interrupt: true when a newer turn is already active.
   * Peek only — Error must not consume the flag, or the trailing Done leaks through.
   */
  isStaleStreamAfterInterrupt(conversationId: string): boolean
  /**
   * 插队 / 停止后按 Done 自带的 startedAtMs 归属：早于打断时刻即属于被打断的那次运行，
   * 判残留并消费 watch；属于新回合则不吞、保留 watch。缺失时间戳时按旧兜底判定。
   */
  consumeStaleDoneAfterInterrupt(conversationId: string, startedAtMs?: number): boolean
  /** Mark a finished background conversation as awaiting user view (sidebar solid dot). */
  markConversationAwaitingView(conversationId: string): void
  /** Stamp a user message for in-memory history trim (load / send / viewport). */
  markUserMessageViewed(conversationId: string, messageId: string, at?: number): void

  /**
   * Bump the incremental live fingerprint for one sub-agent trace (P0 perf).
   *
   * `append` marks a chunk that only **grew** a row — pass the exact deltas and the store
   * takes the O(1) lane (`touchTextDelta`) instead of rescanning every row of the spawn.
   * Omit it for anything that can move a shape field (tool status / labels, row add /
   * remove, traces); those must rescan.
   */
  notifyScopedStreamWrite(
    conv: Conversation,
    anchorMsg: ChatMessage,
    target: ChatMessage | null,
    traceId?: string,
    append?: { textDelta?: number; payloadDelta?: number; shapeChanged?: boolean }
  ): void
  rebuildScopedTraceCache(convId: string, messages: readonly ChatMessage[]): void
  /** Host row is on disk. Mark it persisted and drop finished tool bodies. */
  retainDurableMessage(convId: string, msg: ChatMessage): void
  /** Drop one finished tool body when its host row is already on disk. */
  slimDurableToolCall(
    convId: string,
    messageId: string,
    toolCallId: string,
    traceId?: string,
    scopedMessageId?: string
  ): void
  /** Drop reasoning and thoughts on a legacy trace session after its round ends. */
  slimFinishedTraceSession(convId: string, messageId: string, traceId: string): void
}
