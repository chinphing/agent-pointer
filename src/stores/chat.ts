import { defineStore } from 'pinia'
import { ref, computed, watch, nextTick } from 'vue'
import {
  sendChat, cancelChat, cancelBackgroundJobs, abortTerminalCommand, approveToolCall, onStream,
  waitForChatStreamReady,
  loadConversationMetas,
  loadConversationMeta,
  loadConversationMessagesPage,
  loadConversationMessage,
  loadScopedSubMessagesForTrace,
  DEFAULT_MESSAGE_PAGE_TURNS,
  saveConversationMeta,
  deleteConversation as deleteConversationApi,
  appendConversationMessages,
  deleteConversationMessages,
  saveChatAttachment,
  getDispatcherQueueSnapshot,
  loadProjects,
  loadProject as loadProjectApi,
  loadProjectConversationMetas,
  deleteProject as deleteProjectApi,
  createWorktree,
  inspectWorktree
} from '../lib/api'
import type {
  BackgroundJobView,
  ChatMessage,
  ComputerMonitorPickRequest,
  Conversation,
  ConversationCursor,
  ConversationMeta,
  ConversationMetaPage,
  PerformanceMode,
  Project,
  OutboundQueueItem,
  StreamEvent,
  TerminalInputRequest,
  ToolCall,
  TaskBoardDocument,
  ManagedWorktree,
  WorktreeInfo
} from '../types/chat'
import { DEFAULT_LEAD_AGENT_ID } from '../types/chat'
import type { RunQueueSnapshot } from '../types/automation'
import { t } from '../i18n'
import { CODER_AGENT_ID, GENERAL_AGENT_ID } from '../lib/agentUi'
import { promoteOutboundQueueItem } from '../lib/outboundQueue'
import { getTaskBoardSnapshot } from '../lib/api'
import { withRetries } from '../lib/retry'
import { resolveTraceTaskId, traceLookupId } from '../lib/subAgentStats'
import { resolveStreamWriteMessage, rehydrateAgentTracesFromScopedMessages, ensureHostLinkedSubTraces, isScopedSubMessage, findLiveScopedAssistant } from '../lib/subAgentMessages'
import { useConversationScopedStore } from '../lib/conversationScoped'
import { stripWireAttachmentFields } from '../lib/messageNormalizer'
import {
  capTerminalOutput,
  restoreFinishedAside,
  restoreToolCallBody,
  slimFinishedAside,
  slimMessageForMemory,
  slimMessagesForMemory,
  slimToolCallBody,
  toolCallOnMessage
} from '../lib/toolCallBody'
import { isPersistableAttachmentPreviewUrl } from '../lib/attachmentSupport'
import {
  clearLastConversationId,
  readLastConversationId,
  writeLastConversationId
} from '../lib/lastConversation'
import {
  conversationNeedsHydration,
  messagesForChatDispatch,
  messagesForPersistAppend,
  persistedCandidateMessageIds
} from '../lib/chatDispatchHistory'
import {
  ensureActiveTurnTiming,
  hasActiveTurn,
  peekActiveTurn,
  recordTurnDone,
  recordTurnStart
} from '../lib/turnElapsed'
import { recordTurnStatus } from '../lib/turnStatus'
import { isRealUserTaskMessage } from '../lib/threadLayoutGlue'
import {
  clearAllTurnExpandUiState,
  clearTurnExpandUiState
} from '../lib/turnExpandState'
import {
  clearStreamDeltaBuffers,
  flushStreamDeltaBuffers,
  setAssistantJsonPartialApplyHandler,
  setContentDeltaApplyHandler,
  setScopedMessageIdPredicate,
  setReasoningDeltaApplyHandler,
  setToolArgsDeltaApplyHandler,
  setToolOutputDeltaApplyHandler,
  setWebSearchOutputDeltaApplyHandler,
  type AssistantJsonPartialPatch
} from '../lib/reasoningDeltaBatch'
import { imConversationTitle, isImConversation } from '../lib/channel-labels'
import {
  defaultConversationTitle,
  isDefaultConversationTitle,
  maybeUpdateConversationTitle
} from '../lib/conversationTitle'
import { dedupeImInboundUserMessages } from '../lib/imMessageDedupe'
import {
  getComposerAttachmentContentBase64,
  getComposerAttachmentDataUrl,
  hydrateComposerAttachments,
  releaseComposerAttachment
} from '../lib/attachmentPayloadStore'
import type { ComposerAttachment, ComposerDraft } from '../types/chat'
import { chatRetryPayload } from '../lib/chatRetry'
import {
  createTaskBoardManager,
  type ConversationTaskBoardState
} from './chat/taskBoard'
import {
  createTerminalLiveManager,
  type TerminalLivePopup
} from './chat/terminalLive'
import { createDesktopNoticeScheduler } from './chat/desktopNotice'

export type { ConversationTaskBoardState, TerminalLivePopup }
import {
  isDiscardableEmptyAssistant,
  isDiscardableEmptyAssistantOnCancel,
  isEphemeralDesktopNoticeMessage
} from '../lib/assistantMessageKind'
import {
  ensureSubTrace,
  migrateLegacyTraceUiState
} from '../lib/subAgentSession'
import { isBackgroundJobHost, isJobAwaitCall, isToolCallInProgress } from '../lib/toolCallDisplay'
import { useSettingsStore } from './settings'
import { usePlatformAuthStore } from './platformAuth'
import { isTauriRuntime } from '../lib/runtime'
import {
  PERF_ACTIVITY_COMPOSER_DRAFT_FLUSH,
  PERF_MS_COMPOSER_DRAFT_FLUSH,
  beginPerfActivity,
  endPerfActivity,
  record,
  renderPerfEnabled
} from '../lib/renderPerf'
import { disarmTaskCompleteAudio, primeTaskCompleteAudio } from '../lib/taskCompleteSound'
import { dispatchStreamEvent, type StreamHandlerContext } from './chat/streamHandlers/dispatch'
import { applyAssistantJsonPartialEvent } from './chat/streamHandlers/messageHandlers'
import {
  assistantTurnActivelyRunning,
  computeHistoryTrimCutByViewedAt,
  hasInFlightToolCalls,
  conversationNeedsTailReload,
  hasDisconnectedLiveTail,
  mergeHydratedMessages,
  mergeMessagePage,
  messageIsLiveGenerating,
  applyPersistedBackgroundHostOutcomes,
  countRunningBackgroundSubagents,
  finalizeOrphanBackgroundHosts,
  finalizeStuckScopedAskUser,
  repairBackgroundHostsFromChildOutcomes,
  liveBackgroundHostMessageIds,
  normalizeInterruptedAssistantStatuses,
  normalizeInterruptedMessages,
  normalizeStaleEndedAssistantTurn,
  removeAssistantMessage,
  retainIncomingNewerMessages,
  takeStaleErrorMessages,
  uid
} from './chat/helpers'
import {
  activeConversationIdsFromQueueSnapshot,
  backgroundJobOccupancyFromQueueSnapshot,
  queuedConversationIdsFromQueueSnapshot,
  runningConversationIdsFromQueueSnapshot,
} from './chat/dispatcherRunSync'

/** Page rows entering the store: drop wire attachment bytes and oversized tool bodies. */
function pageMessagesForMemory(messages: ChatMessage[]): ChatMessage[] {
  return slimMessagesForMemory(
    stripWireAttachmentFields(
      messages.filter(m => !isEphemeralDesktopNoticeMessage(m))
    )
  )
}

function stripEphemeralDesktopNoticesForDisk(conversations: Conversation[]): Conversation[] {
  return conversations.map(c => ({
    ...c,
    messages: stripWireAttachmentFields(
      c.messages.filter(m => !isEphemeralDesktopNoticeMessage(m))
    )
  }))
}

/** Desktop shell with default title and no messages (duplicate-prone if we always insert new rows). */
function isBlankDesktopConversation(conv: Conversation): boolean {
  if (isImConversation(conv.id)) return false
  if (!isDefaultConversationTitle(conv.title)) return false
  // Meta-only boot path: messageCount is set from the DB row. Prefer it so we
  // can detect blanks without hydrating messages.
  if (typeof conv.messageCount === 'number') return conv.messageCount === 0
  const visible = conv.messages.filter(m => !isEphemeralDesktopNoticeMessage(m))
  return visible.length === 0
}

function pruneDuplicateBlankConversations(list: Conversation[]): {
  list: Conversation[]
  changed: boolean
  prunedBlankIds: string[]
} {
  const blanks = list.filter(isBlankDesktopConversation)
  if (blanks.length <= 1) return { list, changed: false, prunedBlankIds: [] }
  const keepId = blanks[0]!.id
  const prunedBlankIds = blanks.filter(b => b.id !== keepId).map(b => b.id)
  return {
    list: list.filter(c => !isBlankDesktopConversation(c) || c.id === keepId),
    changed: true,
    prunedBlankIds
  }
}

function normalizeSubAgentTraces(conversations: Conversation[]) {
  const scopedStore = useConversationScopedStore()
  for (const conv of conversations) {
    conv.messages = scopedStore.takeScopedFromMessages(conv.id, conv.messages)
    rehydrateAgentTracesFromScopedMessages(conv, scopedStore.listRows(conv.id))
    for (const msg of conv.messages) {
      ensureHostLinkedSubTraces(msg)
    }
    const repaired = repairBackgroundHostsFromChildOutcomes(conv)
    if (repaired > 0) {
      console.info('[chat] repaired background hosts from child traces', conv.id, repaired)
    }
    for (const msg of conv.messages) {
      for (const trace of msg.agentTrace ?? []) {
        if ((trace.depth ?? 0) === 0) continue
        migrateLegacyTraceUiState(trace)
        // Sub-agent frames default collapsed (running and terminal); keep user expands.
        if (!trace.userExpanded) {
          trace.collapsed = true
        }
      }
    }
  }
}

function removeDiscardableAssistant(conv: Conversation, messageId: string | null | undefined): boolean {
  if (!messageId) return false
  const msg = conv.messages.find(m => m.id === messageId)
  if (!msg || !isDiscardableEmptyAssistant(msg)) return false
  return removeAssistantMessage(conv, messageId)
}

function isPlatformLoginErrorMessage(msg: ChatMessage): boolean {
  if (msg.role !== 'assistant' || msg.status !== 'error') return false
  const text = msg.errorMessage ?? ''
  return (
    text.includes('登录已失效') ||
    text.includes('请先登录 Pointer 账户') ||
    text.includes('平台登录态刷新失败')
  )
}

interface ContextCompressingState {
  scope: string
  messageId?: string
  insertBeforeMessageId?: string
  subAgentId?: string
  subAgentName?: string
  startedAt: number
}

interface RunErrorState {
  /** Message shown to the user (provider text, or a friendly mapping). */
  text: string
  /**
   * The user turn this failure belongs to. The strip only renders while that
   * turn is still the last one, so a late `Error` for an older run cannot
   * surface under the current turn.
   */
  userMessageId: string
}

interface ConversationRunState {
  generating: boolean
  /**
   * Dispatcher has a run waiting for a lane (not executing yet).
   * Distinct from `generating` so Stop/refresh do not show a fake spinner.
   */
  queued: boolean
  activeMessageId: string | null
  /** Ephemeral in-thread marker while context compression LLM runs. */
  contextCompressing: ContextCompressingState | null
  /**
   * Ephemeral status line for the live turn (e.g. host retrying a failed
   * environment binding). Never persisted; cleared when the turn settles.
   */
  runStatusText: string | null
  /**
   * Failure of the current turn. Never a transcript row: a failed run must not
   * leave a message behind, or it outlives the turn it belongs to and piles up
   * across retries. Rendered as a strip at the end of the turn it failed on.
   */
  runError: RunErrorState | null
}

export const useChatStore = defineStore('chat', () => {
  const scopedStore = useConversationScopedStore()
  const conversations = ref<Conversation[]>([])
  /** Persisted project sidebar, independent of the loaded recent-conversation page. */
  const projects = ref<Project[]>([])
  /** First sidebar page is 5 projects; true when another page exists. */
  const SIDEBAR_PROJECT_PAGE_SIZE = 5
  const hasMoreProjects = ref(false)
  const loadingMoreProjects = ref(false)
  /** Project details loaded for active conversations without changing sidebar membership. */
  const projectDetails = ref<Record<string, Project>>({})
  const projectLoads = new Map<string, Promise<Project | null>>()
  const currentId = ref<string | null>(null)
  const runByConversation = ref<Record<string, ConversationRunState>>({})
  const backgroundJobItemsByConv = ref<Record<string, BackgroundJobView[]>>({})
  /** Occupancy received from the host (`background_jobs` / Done / queue snapshot). */
  const occupancyAuthoritative = new Set<string>()
  /** Full `backgroundJobs` snapshot applied; missing ids are 0. Do not seed from rows. */
  let occupancySnapshotApplied = false
  /**
   * Last dispatcher queue snapshot: conversation ids with live work (running or
   * queued) on the server, and when it was fetched. Hydration uses it to tell a
   * genuinely live turn from DB rows a dead process left `streaming`.
   */
  let lastQueueActiveIds: Set<string> | null = null
  let lastQueueSnapshotAt = 0
  const QUEUE_SNAPSHOT_FRESH_MS = 30_000

  /** FIFO outbound sends waiting while the session turn is still running (Hermes-style). */
  const outboundQueues = ref<Record<string, OutboundQueueItem[]>>({})
  /**
   * After interrupt / force-send, the cancelled run may still emit a late `Done`.
   * First Done while a newer turn is already active must not close that turn's timing
   * or clear its generating state.
   */
  const pendingInterruptDoneAt = new Map<string, number>()
  /** Conversations that finished while not focused — sidebar shows a solid dot until opened. */
  const awaitingViewIds = ref<Set<string>>(new Set())

  function isConversationAwaitingView(id: string): boolean {
    const key = id.trim()
    return !!key && awaitingViewIds.value.has(key)
  }

  function markConversationAwaitingView(conversationId: string) {
    const key = conversationId.trim()
    if (!key) return
    if (key === (currentId.value?.trim() || '')) return
    if (awaitingViewIds.value.has(key)) return
    const next = new Set(awaitingViewIds.value)
    next.add(key)
    awaitingViewIds.value = next
    console.info('[chat] mark conversation awaiting view', key)
  }

  function clearConversationAwaitingView(conversationId: string) {
    const key = conversationId.trim()
    if (!key || !awaitingViewIds.value.has(key)) return
    const next = new Set(awaitingViewIds.value)
    next.delete(key)
    awaitingViewIds.value = next
  }

  function outboundQueueItems(conversationId: string): OutboundQueueItem[] {
    const key = conversationId.trim()
    if (!key) return []
    return outboundQueues.value[key] ?? []
  }

  function outboundQueueCount(conversationId: string): number {
    return outboundQueueItems(conversationId).length
  }

  function enqueueOutbound(conversationId: string, item: OutboundQueueItem) {
    const key = conversationId.trim()
    if (!key) return
    const prev = outboundQueues.value[key] ?? []
    outboundQueues.value = { ...outboundQueues.value, [key]: [...prev, item] }
  }

  function dequeueOutbound(conversationId: string): OutboundQueueItem | null {
    const key = conversationId.trim()
    const queue = outboundQueues.value[key]
    if (!queue?.length) return null
    const [head, ...rest] = queue
    if (rest.length) {
      outboundQueues.value = { ...outboundQueues.value, [key]: rest }
    } else {
      const next = { ...outboundQueues.value }
      delete next[key]
      outboundQueues.value = next
    }
    return head ?? null
  }

  function removeOutboundQueueItem(conversationId: string, itemId: string) {
    const key = conversationId.trim()
    const id = itemId.trim()
    const queue = outboundQueues.value[key]
    if (!queue?.length) return
    const next = queue.filter(item => item.id !== id)
    if (next.length === queue.length) return
    if (next.length) {
      outboundQueues.value = { ...outboundQueues.value, [key]: next }
    } else {
      const map = { ...outboundQueues.value }
      delete map[key]
      outboundQueues.value = map
    }
  }

  function clearOutboundQueue(conversationId: string) {
    const key = conversationId.trim()
    if (!key || !outboundQueues.value[key]) return
    const next = { ...outboundQueues.value }
    delete next[key]
    outboundQueues.value = next
  }

  /**
   * Pause the active turn and send a queued item immediately (Hermes-style interrupt).
   * Promotes the item to the front, stops the current run (same as composer Stop), then drains.
   */
  async function forceSendOutbound(conversationId: string, itemId: string) {
    const key = conversationId.trim()
    const id = itemId.trim()
    if (!key || !id) return
    const queue = outboundQueues.value[key]
    if (!queue?.some(item => item.id === id)) return

    const promoted = promoteOutboundQueueItem(queue, id)
    outboundQueues.value = { ...outboundQueues.value, [key]: promoted }

    const conv = conversations.value.find(c => c.id === key)
    const hasActiveTurn =
      isConversationGenerating(key) ||
      (!!conv &&
        [...conv.messages]
          .reverse()
          .some(m => m.role === 'assistant' && assistantTurnActivelyRunning(m)))

    if (hasActiveTurn) {
      showUiToast(t('chat.pausedSendingNow'), 'warning')
      await interruptActiveTurn(key, { cancelBackgroundJobs: false, drainQueue: true })
      return
    }

    await drainOutboundQueue(key)
  }

  /**
   * End the active turn.
   * - Stop button: `cancelBackgroundJobs: true` (default) — kill lead + all background jobs.
   * - Enter force-send / end-wait: `cancelBackgroundJobs: false` — end sync (incl. job.await), keep background.
   */
  async function interruptActiveTurn(
    conversationId: string,
    options?: { cancelBackgroundJobs?: boolean; drainQueue?: boolean }
  ) {
    const key = conversationId.trim()
    if (!key) return
    const cancelBackgroundJobs = options?.cancelBackgroundJobs !== false
    const drainQueue = options?.drainQueue !== false
    const conv = conversations.value.find(c => c.id === key)
    const msgId = runStateFor(key).activeMessageId
    flushStreamDeltaBuffers(msgId ?? undefined)
    if (current.value?.id === key) {
      terminalLive.clear()
    }

    // Close work-time for the interrupted turn before the next dispatch overwrites it.
    // Capture the anchor first: `recordTurnDone` clears the active turn, and the
    // stop caption is recorded against the turn, not against a message row.
    // Fallback to a transcript scan: a turn restored after a reload may never
    // have re-armed the in-memory tracker.
    const interruptedTurnId =
      peekActiveTurn(key)?.turnId ??
      [...(conv?.messages ?? [])]
        .reverse()
        .find(m => m.role === 'user' && isRealUserTaskMessage(m) && !isScopedSubMessage(m))?.id ??
      null
    if (hasActiveTurn(key)) {
      recordTurnDone(key)
    }
    const interruptAt = Date.now()
    pendingInterruptDoneAt.set(key, interruptAt)

    // Optimistic UI: hide stop button / show cancelled while host cancel runs.
    patchRunState(key, {
      generating: false,
      queued: false,
      activeMessageId: null,
      contextCompressing: null,
      runStatusText: null
    })

    // Stop button = hard cancel. Record it on the turn unconditionally: the
    // caption must not depend on an assistant row existing (a run cancelled
    // before it emitted anything has none), nor on that row being findable.
    if (cancelBackgroundJobs && interruptedTurnId) {
      recordTurnStatus(key, interruptedTurnId, 'cancelled')
    }

    if (conv && msgId) {
      const row = conv.messages.find(m => m.id === msgId)
      if (row?.role === 'assistant') {
        const hasLiveBackgroundHosts = (row.toolCalls ?? []).some(
          tc => isBackgroundJobHost(tc) && isToolCallInProgress(tc.status)
        )
        const softKeepBackground =
          !cancelBackgroundJobs && (hasLiveBackgroundHosts || hasBackgroundJobs(key))

        row.contentStreaming = false
        if (softKeepBackground) {
          // Soft cancel (结束等待 / 立即发送): sync turn ends; background keeps running.
          row.status = 'done'
          row.errorMessage = undefined
        } else if (interruptedTurnId) {
          // Hard cancel without the stop-button flag (force-send with nothing
          // running in the background): still a turn-level cancel.
          recordTurnStatus(key, interruptedTurnId, 'cancelled')
        }
        for (const tc of row.toolCalls ?? []) {
          if (tc.status === 'pending_approval') {
            tc.status = 'rejected'
          } else if (tc.status === 'running' || tc.status === 'pending') {
            const keepRunning = isBackgroundJobHost(tc)
            if (keepRunning) {
              // Background host: keep running until job cancel/finish events arrive
              // (handle may arrive slightly after spawn on the wave path).
              continue
            }
            if (!cancelBackgroundJobs && isJobAwaitCall(tc)) {
              tc.status = 'success'
              tc.error = undefined
              if (!tc.result?.trim()) {
                tc.result = JSON.stringify({ ok: false, reason: 'wait_ended' })
              }
              continue
            }
            tc.status = tc.result?.trim() ? 'success' : 'failed'
            if (tc.status === 'failed' && !tc.error) tc.error = 'interrupted'
          }
        }
        if (!softKeepBackground) {
          // Nothing is left for this row to carry once the caption moved to the
          // turn. Keeping an empty shell replayed it to the model as an empty
          // assistant turn, and it had no `position`, so paging re-sorted it to
          // the bottom of the transcript.
          if (isDiscardableEmptyAssistantOnCancel(row)) {
            removeAssistantMessage(conv, row.id)
          } else {
            row.status = 'done'
            row.errorMessage = undefined
          }
        }
        markMetaDirty(key)
      }
    }

    try {
      await cancelChat(key, { cancelBackgroundJobs })
    } catch (e) {
      console.error('[chat] cancelChat failed', e)
    }

    // Hard stop: clear occupancy + orphan「后台执行中」hosts even if the
    // background_jobs stream event is missed (lead stream already gone).
    if (cancelBackgroundJobs) {
      setBackgroundJobCount(key, 0)
      const stopped = conversations.value.find(c => c.id === key)
      if (stopped && stopped.messages.length > 0) {
        const n = finalizeOrphanBackgroundHosts(stopped)
        if (n > 0) {
          console.info('[chat] hard-stop finalized orphan background hosts', key, n)
          markMetaDirty(key)
        }
        // The stop dropped every ask_user waiter in this conversation (and aborted
        // the background workers), so a scoped ask_user still pending here has no
        // one left to answer it — close it instead of leaving the banner stuck.
        const scopedRows = scopedStore.listRows(key)
        const closed = finalizeStuckScopedAskUser(scopedRows, stopped.messages)
        if (closed.length > 0) {
          for (const row of closed) scopedStore.touchRow(key, row.id)
          console.info('[chat] hard-stop closed stuck scoped ask_user rows', key, closed.length)
        }
      }
    }

    // 取消回执期间，被打断回合的晚到 Done/Error 可能已经结算过一次并开出了新回合。
    // 此时会话归新回合所有，这里既不能再改运行态，也不能再推进队列。
    if (!turnStartedAfterInterrupt(key, interruptAt)) {
      disarmTaskCompleteAudio()
      if (drainQueue) {
        // 回合结算的唯一入口：清运行态并推进队列。
        clearRunState(key)
      } else {
        // Host cancel is signaled; keep UI stopped even if a late stream event raced.
        patchRunState(key, {
          generating: false,
          queued: false,
          activeMessageId: null,
          contextCompressing: null,
          runStatusText: null
        })
      }
    }

    // If the cancelled run never emitted Done, drop the watch so the next turn's Done is kept.
    window.setTimeout(() => {
      if (pendingInterruptDoneAt.get(key) === interruptAt) {
        pendingInterruptDoneAt.delete(key)
        console.info('[chat] interrupt Done watch expired', key)
      }
    }, 3000)
  }
  /** Ephemeral banner (e.g. computer screenshot done); not persisted. */
  const uiToast = ref<{ message: string; level: 'success' | 'warning' | 'error' } | null>(null)
  const taskBoards = ref<Record<string, ConversationTaskBoardState>>({})
  const taskBoardMgr = createTaskBoardManager({
    taskBoards,
    getMessages: (id) => conversations.value.find(c => c.id === id)?.messages,
    fetchSnapshot: getTaskBoardSnapshot,
    showChildBoards: () => useSettingsStore().settings.taskBoardShowChildBoards === true
  })
  const desktopNotice = createDesktopNoticeScheduler({ conversations })
  /** One-shot composer draft from home experience suggestions. */
  const composerPrefill = ref<string | null>(null)
  /** In-memory composer drafts per conversation (survives layout / compact-mode remounts). */
  const composerDraftByConvId = ref<Record<string, ComposerDraft>>({})
  /** Active composer state (shared across inline/footer instances and compact-mode remounts). */
  const composerText = ref('')
  const composerAttachments = ref<ComposerAttachment[]>([])
  const composerDraftHydrating = ref(false)
  /** Set when a computer sub-agent needs monitor selection before it can start. */
  const computerMonitorPickRequest = ref<ComputerMonitorPickRequest | null>(null)
  const terminalInputRequest = ref<TerminalInputRequest | null>(null)
  const terminalLivePopup = ref<TerminalLivePopup | null>(null)
  /** Tool call id whose live-output「查看」is eligible (after 5s + has output). */
  const terminalLiveViewReadyToolCallId = ref<string | null>(null)
  let uiToastTimer: number | null = null
  let unlisten: (() => void) | null = null
  let saveTimer: number | null = null
  let composerDraftTimer: number | null = null
  /** Conversation ids whose meta changed and need persisting on next flush. */
  const dirtyMetaIds = ref(new Set<string>())

  /** Cursor pagination page size for the sidebar meta list. */
  const META_PAGE_SIZE = 50
  /** Cursor for the next page of conversation metas (null = no more / first page). */
  const nextCursor = ref<ConversationCursor | null>(null)
  /** True while a `loadMoreConversations` fetch is in flight (UI spinner guard). */
  const loadingMoreConversations = ref(false)
  /** Conversation ids whose messages have been loaded into memory this session. */
  const hydratedIds = ref<Set<string>>(new Set())
  /**
   * Turn-page window metadata per conversation (tail / around / prepend).
   * `hydratedIds` means the current window is ready — not that the full transcript is in RAM.
   */
  type MessagePageState = {
    hasMoreOlder: boolean
    hasMoreNewer: boolean
    oldestPosition: number | null
    newestPosition: number | null
    loadingOlder: boolean
    loadingNewer: boolean
  }
  const messagePageByConv = ref<Record<string, MessagePageState>>({})
  const olderLoadPromises = new Map<string, Promise<boolean>>()
  const newerLoadPromises = new Map<string, Promise<boolean>>()
  /**
   * Bumped whenever the in-memory turn window is replaced (around / tail).
   * In-flight older/newer pages must not append onto the new window.
   */
  const pageWindowEpoch = new Map<string, number>()

  function currentPageWindowEpoch(convId: string): number {
    return pageWindowEpoch.get(convId) ?? 0
  }

  function bumpPageWindowEpoch(convId: string): number {
    const next = currentPageWindowEpoch(convId) + 1
    pageWindowEpoch.set(convId, next)
    return next
  }
  /** Last-viewed timestamp per user message (current-conversation history trim). */
  const EMPTY_VIEWED_MAP: ReadonlyMap<string, number> = new Map()
  /** How long a user message can go unviewed before it becomes trim candidate. */
  const TRIM_HISTORY_STALE_MS = 10 * 60 * 1000
  /** Always keep at least this many user turns in memory (1 page × 8 turns). */
  const TRIM_HISTORY_MIN_KEEP_TURNS = 8
  const messageViewedAtByConv = new Map<string, Map<string, number>>()
  /**
   * Message ids already known to exist in SQLite for a hydrated conversation.
   * Used so `sendChat` only ships rows that still need `append_missing`.
   */
  const persistedMessageIdsByConv = new Map<string, Set<string>>()
  /** Conversation ids currently fetching messages from disk. */
  const messagesLoadingIds = ref<Set<string>>(new Set())
  /** Shared hydration promises let send paths wait for an in-flight project/shell load. */
  const messageHydrationPromises = new Map<string, Promise<boolean>>()

  function persistedIdsFor(convId: string): Set<string> {
    let set = persistedMessageIdsByConv.get(convId)
    if (!set) {
      set = new Set()
      persistedMessageIdsByConv.set(convId, set)
    }
    return set
  }

  function replacePersistedMessageIds(convId: string, ids: Iterable<string>) {
    persistedMessageIdsByConv.set(convId, new Set(ids))
  }

  function addPersistedMessageIds(convId: string, ids: Iterable<string>) {
    const set = persistedIdsFor(convId)
    for (const id of ids) {
      if (id) set.add(id)
    }
  }

  function clearPersistedMessageIds(convId: string) {
    persistedMessageIdsByConv.delete(convId)
  }

  /** Tool call whose body is currently restored for an open row. */
  let pinnedToolBodyId = ''
  let toolBodyLoadGen = 0

  function appendCappedTerminalOutput(tc: ToolCall, toolCallId: string, text: string) {
    const max = useSettingsStore().settings.terminalOutputMaxBytes ?? 16_384
    const capped = capTerminalOutput(tc.terminalOutput || '', text, max)
    if (capped.newlyTruncated) {
      console.info('[chat] terminal output capped', toolCallId, 'limit', max)
    }
    tc.terminalOutput = capped.text
  }

  function locateToolCall(toolCallId: string): { conv: Conversation; msg: ChatMessage; tc: ToolCall } | null {
    const id = toolCallId.trim()
    if (!id) return null
    const ordered: Conversation[] = []
    if (current.value) ordered.push(current.value)
    for (const conv of conversations.value) {
      if (!ordered.some(item => item.id === conv.id)) ordered.push(conv)
    }
    for (const conv of ordered) {
      for (const msg of conv.messages) {
        const tc = toolCallOnMessage(msg, id)
        if (tc) return { conv, msg, tc }
      }
      for (const msg of scopedStore.listRows(conv.id)) {
        const tc = toolCallOnMessage(msg, id)
        if (tc) return { conv, msg, tc }
      }
    }
    return null
  }

  function locateMessage(messageId: string): { conv: Conversation; msg: ChatMessage } | null {
    const id = messageId.trim()
    if (!id) return null
    const ordered: Conversation[] = []
    if (current.value) ordered.push(current.value)
    for (const conv of conversations.value) {
      if (!ordered.some(item => item.id === conv.id)) ordered.push(conv)
    }
    for (const conv of ordered) {
      const lead = conv.messages.find(m => m.id === id)
      if (lead) return { conv, msg: lead }
      const scoped = scopedStore.listRows(conv.id).find(m => m.id === id)
      if (scoped) return { conv, msg: scoped }
    }
    return null
  }

  function slimFinishedTraceSession(convId: string, messageId: string, traceId: string) {
    const r = findMessage(messageId, convId)
    if (!r) {
      console.warn('[chat] slimFinishedTraceSession: message missing', convId, messageId, traceId)
      return
    }
    const id = traceId.trim()
    const trace = r.msg.agentTrace?.find(t => t.id === id || t.agentInstanceId === id)
    const session = trace?.session
    if (!session) return
    session.contentStreaming = false
    const cleared = slimFinishedAside(session)
    if (cleared > 0) {
      console.info('[chat] evicted message aside', convId, r.msg.id, id, 'chars', cleared)
    }
  }

  async function ensureMessageAside(messageId: string): Promise<void> {
    const id = messageId.trim()
    if (!id) {
      console.warn('[chat] ensureMessageAside: empty messageId')
      return
    }
    const found = locateMessage(id)
    if (!found) {
      console.warn('[chat] ensureMessageAside: message not in memory', id)
      return
    }
    const sessionNeeds = found.msg.agentTrace?.some(t => t.session?.asideEvicted) === true
    if (!found.msg.asideEvicted && !sessionNeeds) return
    try {
      const loaded = await loadConversationMessage(found.conv.id, found.msg.id)
      if (!loaded) {
        console.warn('[chat] ensureMessageAside: message not on disk yet', found.conv.id, found.msg.id)
        return
      }
      if (found.msg.asideEvicted) restoreFinishedAside(found.msg, loaded)
      for (const trace of found.msg.agentTrace ?? []) {
        const session = trace.session
        if (!session?.asideEvicted) continue
        const source = loaded.agentTrace?.find(t => t.id === trace.id)?.session
        if (!source) {
          console.warn('[chat] ensureMessageAside: session aside missing on disk', found.msg.id, trace.id)
          continue
        }
        restoreFinishedAside(session, source)
      }
      console.info('[chat] restored message aside', found.conv.id, found.msg.id)
    } catch (err) {
      console.error('[chat] ensureMessageAside failed', found.conv.id, found.msg.id, err)
    }
  }

  function retainDurableMessage(convId: string, msg: ChatMessage) {
    const id = convId.trim()
    if (!id || !msg.id) return
    addPersistedMessageIds(id, [msg.id])
    const cleared = slimMessageForMemory(msg, pinnedToolBodyId)
    if (cleared > 0) {
      console.info('[chat] evicted tool bodies', id, msg.id, 'chars', cleared)
    }
  }

  function slimDurableToolCall(
    convId: string,
    messageId: string,
    toolCallId: string,
    traceId?: string,
    scopedMessageId?: string
  ) {
    const id = toolCallId.trim()
    if (!id || pinnedToolBodyId === id) return
    const r = findMessage(messageId, convId)
    if (!r) return
    const target = resolveStreamWriteMessage(r.conv, r.msg, traceId, scopedMessageId) ?? r.msg
    const host = persistedIdsFor(convId).has(target.id) ? target : r.msg
    if (!persistedIdsFor(convId).has(host.id)) return
    const tc = toolCallOnMessage(host, id)
    if (!tc) return
    const cleared = slimToolCallBody(tc)
    if (cleared > 0) {
      console.info('[chat] evicted tool body', convId, host.id, id, 'chars', cleared)
    }
  }

  function releasePinnedToolBody(toolCallId?: string) {
    const id = toolCallId?.trim() ?? ''
    if (id && pinnedToolBodyId && pinnedToolBodyId !== id) return
    const pinned = pinnedToolBodyId
    pinnedToolBodyId = ''
    toolBodyLoadGen += 1
    if (!pinned) return
    const found = locateToolCall(pinned)
    if (!found) return
    const cleared = slimToolCallBody(found.tc)
    if (cleared > 0) {
      console.info('[chat] evicted tool body', found.conv.id, found.msg.id, pinned, 'chars', cleared)
    }
  }

  async function ensureToolCallBody(toolCallId: string): Promise<void> {
    const id = toolCallId.trim()
    if (!id) {
      console.warn('[chat] ensureToolCallBody: empty toolCallId')
      return
    }
    const found = locateToolCall(id)
    if (!found) {
      console.warn('[chat] ensureToolCallBody: tool call not in memory', id)
      return
    }
    if (pinnedToolBodyId && pinnedToolBodyId !== id) releasePinnedToolBody(pinnedToolBodyId)
    pinnedToolBodyId = id
    if (!found.tc.bodyEvicted) return
    const gen = ++toolBodyLoadGen
    try {
      const loaded = await loadConversationMessage(found.conv.id, found.msg.id)
      if (gen !== toolBodyLoadGen || pinnedToolBodyId !== id) {
        console.info('[chat] ensureToolCallBody stale', found.conv.id, id)
        return
      }
      if (!loaded) {
        console.warn(
          '[chat] ensureToolCallBody: message not on disk yet',
          found.conv.id,
          found.msg.id,
          id
        )
        return
      }
      const source = toolCallOnMessage(loaded, id)
      if (!source) {
        console.warn('[chat] ensureToolCallBody: tool call missing on disk message', found.msg.id, id)
        return
      }
      restoreToolCallBody(found.tc, source)
      console.info('[chat] restored tool call body', found.conv.id, found.msg.id, id)
    } catch (err) {
      console.error('[chat] ensureToolCallBody failed', found.conv.id, found.msg.id, id, err)
    }
  }

  /** Sidebar search (or similar) asks MessageList to scroll to this message after open/hydrate. */
  const pendingFocusMessage = ref<{
    conversationId: string
    messageId: string
    queryTerm?: string
  } | null>(null)
  /** User-turn currently in view (导航 highlight); not a focus request. */
  const visibleNavMessageId = ref<string | null>(null)

  function setVisibleNavMessageId(id: string | null) {
    const next = id?.trim() || null
    if (visibleNavMessageId.value === next) return
    visibleNavMessageId.value = next
  }

  function clearPendingFocusMessage() {
    pendingFocusMessage.value = null
  }

  // ── Idle conversation eviction ──
  /** Minutes of inactivity before a conversation's messages are evicted from memory. Set to 0 to disable. */
  const IDLE_EVICTION_MINUTES = 120
  /** Timestamp (Date.now()) of the last time each conversation was selected. */
  const lastAccessed = new Map<string, number>()

  function touchConversation(id: string) {
    lastAccessed.set(id, Date.now())
  }

  function evictConversation(id: string) {
    const conv = conversations.value.find(c => c.id === id)
    if (!conv) return
    if (isConversationBusy(id)) return
    if (currentId.value === id) return
    if (conv.messages.length === 0) return
    console.info('[chat] evicting idle conversation', id, conv.title, 'messages', conv.messages.length)
    conv.messages = []
    scopedStore.clearConversation(id)
    hydratedIds.value.delete(id)
    clearPersistedMessageIds(id)
    pageWindowEpoch.delete(id)
    olderLoadPromises.delete(id)
    newerLoadPromises.delete(id)
    const nextPages = { ...messagePageByConv.value }
    delete nextPages[id]
    messagePageByConv.value = nextPages
    lastAccessed.delete(id)
    messageViewedAtByConv.delete(id)
    taskBoardMgr.clearConversation(id)
  }

  /** Evict all conversations idle longer than `IDLE_EVICTION_MINUTES`. Called on each conversation switch. */
  function evictIdleConversations() {
    if (IDLE_EVICTION_MINUTES <= 0) return
    const cutoff = Date.now() - IDLE_EVICTION_MINUTES * 60_000
    for (const conv of conversations.value) {
      const last = lastAccessed.get(conv.id)
      if (last !== undefined && last < cutoff) {
        evictConversation(conv.id)
      }
    }
  }

  const current = computed(() =>
    conversations.value.find(c => c.id === currentId.value) || null
  )

  const currentOutboundQueue = computed(() => {
    const id = currentId.value?.trim()
    if (!id) return [] as OutboundQueueItem[]
    return outboundQueues.value[id] ?? []
  })

  function conversationNeedsMessageHydration(conv: Conversation | null | undefined): boolean {
    if (!conv) return false
    return conversationNeedsHydration({
      messageCount: conv.messageCount ?? 0,
      messagesLength: conv.messages.length,
      hydrated: hydratedIds.value.has(conv.id),
      loading: messagesLoadingIds.value.has(conv.id)
    })
  }

  const isCurrentConversationHydrating = computed(() =>
    conversationNeedsMessageHydration(current.value)
  )

  /** True when there are more conversation metas to fetch from the DB. */
  const hasMoreConversations = computed(() => nextCursor.value !== null)

  function runStateFor(id: string): ConversationRunState {
    return (
      runByConversation.value[id] ?? {
        generating: false,
        queued: false,
        activeMessageId: null,
        contextCompressing: null,
        runStatusText: null,
        runError: null
      }
    )
  }

  /**
   * 回合结算的唯一入口：清运行态，再推进出站队列。
   * 插队 / 停止 / 流事件结束都走这里，避免两处各自 drain 把队列发两次。
   */
  function clearRunState(id: string) {
    const key = id.trim()
    if (!key) return
    patchRunState(key, {
      generating: false,
      queued: false,
      activeMessageId: null,
      contextCompressing: null,
      runStatusText: null
    })
    // 先让当前事件处理器把消息归一化完，再出队派发。
    queueMicrotask(() => {
      void drainOutboundQueue(key)
    })
  }

  function patchRunState(id: string, patch: Partial<ConversationRunState>) {
    const key = id.trim()
    runByConversation.value = {
      ...runByConversation.value,
      [key || id]: { ...runStateFor(id), ...patch }
    }
  }

  /** 正在「出队 + 派发」的会话。 */
  let drainingOutbound = new Set<string>()
  /** 派发进行中又被要求推进的会话，派发结束后补跑一次。 */
  let outboundDrainRequested = new Set<string>()

  async function drainOutboundQueue(conversationId: string) {
    const convId = conversationId.trim()
    if (!convId) return
    // 同一会话同时只跑一次出队派发；进行中再触发就记下来，结束后补跑。
    if (drainingOutbound.has(convId)) {
      outboundDrainRequested.add(convId)
      return
    }
    if (isConversationGenerating(convId)) return

    drainingOutbound.add(convId)
    try {
      await drainOutboundQueueOnce(convId)
    } finally {
      drainingOutbound.delete(convId)
    }
    if (outboundDrainRequested.delete(convId)) {
      void drainOutboundQueue(convId)
    }
  }

  async function drainOutboundQueueOnce(convId: string) {
    const conv = conversations.value.find(c => c.id === convId)
    if (!conv) {
      console.warn('[chat] outbound drain paused: missing conversation', convId)
      return
    }
    if (conversationNeedsMessageHydration(conv)) {
      const hydrated = await ensureMessagesLoaded(convId)
      if (!hydrated) {
        console.error('[chat] outbound drain paused: hydration failed', convId)
        showUiToast(t('chat.historyLoadFailedKept'), 'error')
        return
      }
    }
    if (messagePageState(convId)?.hasMoreNewer === true) {
      console.info('[chat] outbound drain: force tail before append', convId)
      const tailed = await ensureMessagesLoaded(convId, { force: true })
      if (!tailed) {
        console.error('[chat] outbound drain paused: force tail failed', convId)
        showUiToast(t('chat.historyLoadFailedKept'), 'error')
        return
      }
    }
    // 等历史加载期间可能已经开出新回合，出队前再确认一次空闲。
    if (isConversationGenerating(convId)) return

    const item = dequeueOutbound(convId)
    if (!item) {
      return
    }

    // Use dispatch time, not enqueue time — otherwise turn elapsed / time chips
    // include queue wait (especially visible after「立即发送」).
    const userMsg: ChatMessage = {
      id: item.id,
      role: 'user',
      content: item.content,
      status: 'done',
      createdAt: Date.now(),
      ...(item.attachments?.length ? { attachments: item.attachments } : {})
    }
    conv.messages.push(userMsg)
    markUserMessageViewed(convId, userMsg.id, userMsg.createdAt)
    maybeUpdateConversationTitle(conv)
    conv.updatedAt = Date.now()
    await dispatchChatTurn(conv)
  }

  async function dispatchChatTurn(conv: Conversation) {
    // Queue drain / force-send may not go through composer click; re-arm audio here.
    primeTaskCompleteAudio()
    const turnId = [...conv.messages].reverse().find(message => message.role === 'user')?.id
    if (turnId) recordTurnStart(conv.id, turnId)
    patchRunState(conv.id, {
      generating: true,
      queued: false,
      activeMessageId: null,
      contextCompressing: null,
      runStatusText: null,
      // A new turn supersedes the previous failure; the strip must not outlive it.
      runError: null
    })
    clearConversationAwaitingView(conv.id)
    await flushPersistMeta()
    await refreshTaskBoard(conv.id)

    const hydrated = hydratedIds.value.has(conv.id)
    const persistedIds = hydrated ? persistedIdsFor(conv.id) : undefined
    // Scoped rows are already upserted via persist_sub_message. Do not flatten
    // N×M store rows into the sendChat IPC payload.
    const history = messagesForChatDispatch(
      conv.messages,
      persistedIds ? { persistedIds } : undefined
    )
    if (hydrated) {
      console.info(
        '[chat] dispatch incremental lead history',
        conv.id,
        history.length,
        'of',
        conv.messages.length
      )
    }

    try {
      // Web: avoid POST before SSE has receivers (new chat first turn race).
      await waitForChatStreamReady()
      await withRetries(
        async () =>
          await sendChat({
            conversationId: conv.id,
            messages: history,
            // Skills resolve on the backend from user_settings.agentSkillState.
            leadAgentId: effectiveConversationLeadAgentId(conv),
            performanceMode: effectiveConversationPerformanceMode(conv),
            toolRoundsUsed: 0,
            workspaceRoot: conv.workspaceInheritDisabled ? '' : (conv.workspaceRoot ?? '').trim(),
            ...(conv.workspaceInheritDisabled ? { workspaceInheritDisabled: true } : {})
          }),
        {
          onRetry: (err, nextAttempt, delayMs) => {
            console.warn('[chat] sendChat retry', { nextAttempt, delayMs, err })
          }
        }
      )
      // begin() appends these ids before the stream runs; keep the watermark in sync.
      addPersistedMessageIds(conv.id, history.map(m => m.id))
    } catch (err) {
      clearRunState(conv.id)
      console.error('sendChat error', err)
      const errText = String(err)
      if (
        errText.includes('token_quota_exhausted') ||
        errText.includes('账户余额已用尽') ||
        errText.includes('账户余额不足')
      ) {
        usePlatformAuthStore().markTokenQuotaExhausted()
      }
      conv.messages.push({
        id: uid(),
        role: 'assistant',
        content: '',
        status: 'error',
        createdAt: Date.now(),
        errorMessage: errText.includes('token_quota_exhausted') || errText.includes('账户余额已用尽')
          ? t('chat.balanceExhausted')
          : errText
      })
      persistAppend(conv.id)
    }
  }

  function clearAllRunStates() {
    runByConversation.value = {}
  }

  function isConversationGenerating(id: string): boolean {
    return runStateFor(id).generating
  }

  function isConversationQueued(id: string): boolean {
    return runStateFor(id).queued
  }

  function applyBackgroundOccupancy(id: string, jobs: BackgroundJobView[]) {
    const key = id.trim()
    if (!key) return
    occupancyAuthoritative.add(key)
    if (jobs.length === 0) {
      if (!(key in backgroundJobItemsByConv.value)) return
      const { [key]: _, ...rest } = backgroundJobItemsByConv.value
      backgroundJobItemsByConv.value = rest
      return
    }
    backgroundJobItemsByConv.value = { ...backgroundJobItemsByConv.value, [key]: jobs }
  }

  /** Occupancy writes JobSupervisor `jobs[]` only. Count is `jobs.length`.
   *  Count-only updates with `runningCount > 0` must not invent rows. */
  function setBackgroundJobCount(id: string, count: number, jobs?: BackgroundJobView[]) {
    if (jobs) {
      applyBackgroundOccupancy(id, jobs)
      return
    }
    if (count <= 0) applyBackgroundOccupancy(id, [])
  }

  function hasBackgroundJobs(id: string): boolean {
    return backgroundJobCount(id) > 0
  }

  function backgroundJobCount(id: string): number {
    return backgroundJobItems(id).length
  }

  function backgroundJobItems(id: string): BackgroundJobView[] {
    return backgroundJobItemsByConv.value[id.trim()] ?? []
  }

  function finalizeOrphansIfOccupancyEmpty(conv: Conversation) {
    if (!occupancySnapshotApplied) return
    finalizeOrphansAfterEmptyOccupancy(conv)
  }

  /** Occupancy already known 0 (stream `background_jobs` or snapshot). */
  function finalizeOrphansAfterEmptyOccupancy(conv: Conversation) {
    if (hasBackgroundJobs(conv.id)) return
    const n = finalizeOrphanBackgroundHosts(conv)
    if (n > 0) {
      console.info('[chat] occupancy: finalize orphan background hosts', conv.id, n)
    }
  }

  const occupancyHostReconcileInFlight = new Set<string>()

  async function loadPersistedMessagesForBackgroundHostReconcile(
    conv: Conversation
  ): Promise<ChatMessage[]> {
    const convId = conv.id
    const page = await loadConversationMessagesPage(convId, {
      limitTurns: DEFAULT_MESSAGE_PAGE_TURNS
    })
    attachPagePositions(page)
    const byId = new Map<string, ChatMessage>()
    const take = (rows: ChatMessage[]) => {
      for (const row of stripWireAttachmentFields(
        rows.filter(m => !isEphemeralDesktopNoticeMessage(m))
      )) {
        byId.set(row.id, row)
      }
    }
    take(page.messages)
    const missing = liveBackgroundHostMessageIds(conv).filter(id => !byId.has(id))
    for (const messageId of missing) {
      try {
        const around = await loadConversationMessagesPage(convId, {
          limitTurns: DEFAULT_MESSAGE_PAGE_TURNS,
          aroundMessageId: messageId
        })
        attachPagePositions(around)
        take(around.messages)
      } catch (error) {
        console.warn(
          '[chat] occupancy: around-hydrate for background host failed',
          convId,
          messageId,
          error
        )
      }
    }
    return [...byId.values()]
  }

  function reconcileBackgroundHostsWhenOccupancyEmpty(id: string) {
    const convId = id.trim()
    if (!convId) return
    void (async () => {
      if (hasBackgroundJobs(convId)) return
      const conv = conversations.value.find(c => c.id === convId)
      if (!conv || conv.messages.length === 0) return
      if (countRunningBackgroundSubagents(conv) === 0) return
      if (occupancyHostReconcileInFlight.has(convId)) return
      occupancyHostReconcileInFlight.add(convId)
      try {
        const persisted = await loadPersistedMessagesForBackgroundHostReconcile(conv)
        normalizeSubAgentTraces([conv])
        const n = applyPersistedBackgroundHostOutcomes(conv, persisted)
        if (n > 0) {
          console.info('[chat] occupancy: hydrated background hosts from disk', convId, n)
        }
        for (const msg of conv.messages) {
          if (persistedIdsFor(convId).has(msg.id)) slimMessageForMemory(msg, pinnedToolBodyId)
        }
        finalizeOrphansAfterEmptyOccupancy(conv)
      } catch (error) {
        console.warn('[chat] occupancy: hydrate background hosts failed', convId, error)
        finalizeOrphansAfterEmptyOccupancy(conv)
      } finally {
        occupancyHostReconcileInFlight.delete(convId)
      }
    })()
  }

  function applyBackgroundJobOccupancyFromSnapshot(snapshot: RunQueueSnapshot) {
    const occupancy = backgroundJobOccupancyFromQueueSnapshot(snapshot)
    if (!occupancy) return
    occupancySnapshotApplied = true
    for (const [id, row] of occupancy) {
      applyBackgroundOccupancy(id, row.jobs)
    }
    const known = new Set<string>()
    for (const id of Object.keys(backgroundJobItemsByConv.value)) known.add(id)
    for (const conv of conversations.value) {
      const id = conv.id.trim()
      if (id) known.add(id)
    }
    const current = currentId.value?.trim()
    if (current) known.add(current)
    for (const id of known) {
      if (occupancy.has(id)) continue
      setBackgroundJobCount(id, 0)
      const conv = conversations.value.find(c => c.id === id)
      if (conv && conv.messages.length > 0) {
        reconcileBackgroundHostsWhenOccupancyEmpty(conv.id)
      }
    }
    console.info('[chat] occupancy snapshot', {
      runningConversations: occupancy.size,
      known: known.size
    })
  }

  function isConversationBusy(id: string): boolean {
    return isConversationGenerating(id) || isConversationQueued(id) || hasBackgroundJobs(id)
  }

  /** Restore generating UI from server dispatcher queue after page refresh / SSE gap. */
  async function syncRunStateFromDispatcherQueue(mode: 'flags' | 'catch_up' = 'flags') {
    try {
      const snapshot = await getDispatcherQueueSnapshot()
      const runningIds = runningConversationIdsFromQueueSnapshot(snapshot)
      const queuedIds = queuedConversationIdsFromQueueSnapshot(snapshot)
      const activeIds = activeConversationIdsFromQueueSnapshot(snapshot)
      lastQueueActiveIds = activeIds
      lastQueueSnapshotAt = Date.now()
      applyBackgroundJobOccupancyFromSnapshot(snapshot)
      const clearedStaleIds: string[] = []

      // Clear UI that still shows "running" after Done was dropped on a weak link.
      for (const [convId, state] of Object.entries(runByConversation.value)) {
        if (!state.generating && !state.queued) continue
        if (activeIds.has(convId)) continue
        clearRunState(convId)
        const conv = conversations.value.find(c => c.id === convId)
        if (conv) {
          normalizeInterruptedAssistantStatuses([conv])
          finalizeOrphansIfOccupancyEmpty(conv)
          finalizeStuckScopedAskUserIfIdle(conv)
        }
        clearedStaleIds.push(convId)
        console.info('[chat] syncRunStateFromDispatcherQueue: clear stale', convId)
      }

      for (const convId of runningIds) {
        const conv = conversations.value.find(c => c.id === convId)
        if (isConversationGenerating(convId)) {
          if (runStateFor(convId).queued) patchRunState(convId, { queued: false })
          if (conv) ensureLiveTurnTiming(conv)
          continue
        }
        patchRunState(convId, {
          generating: true,
          queued: false,
          activeMessageId: runStateFor(convId).activeMessageId,
        })
        if (conv) ensureLiveTurnTiming(conv)
        console.info('[chat] syncRunStateFromDispatcherQueue: active', convId)
      }

      for (const convId of queuedIds) {
        if (runningIds.has(convId)) continue
        const state = runStateFor(convId)
        if (state.queued && !state.generating) continue
        patchRunState(convId, {
          generating: false,
          queued: true,
          activeMessageId: state.activeMessageId,
        })
        console.info('[chat] syncRunStateFromDispatcherQueue: queued', convId)
      }

      // Run finished on server but UI never saw stream frames (e.g. first message
      // before SSE connected) — pull DB even on flags-only reconcile.
      for (const convId of clearedStaleIds) {
        if (!conversations.value.some(c => c.id === convId)) continue
        void ensureMessagesLoaded(convId, { force: true, silent: true })
      }

      // Pull messages only after a real SSE disconnect / lag — never on poll / visibility.
      if (mode !== 'catch_up') return

      const reloadIds = new Set<string>([...activeIds, ...clearedStaleIds])
      if (currentId.value) reloadIds.add(currentId.value)
      for (const convId of reloadIds) {
        if (!conversations.value.some(c => c.id === convId)) continue
        // clearedStaleIds already force-hydrated above; still fine to call again
        // (deduped by messageHydrationPromises / hydrated short-circuit with force).
        void ensureMessagesLoaded(convId, { force: true, silent: true })
      }
      console.info(
        '[chat] syncRunStateFromDispatcherQueue: catch_up reload',
        [...reloadIds]
      )
    } catch (err) {
      console.warn('[chat] syncRunStateFromDispatcherQueue failed', err)
    }
  }

  let streamGapResyncTimer: number | null = null
  let streamGapWired = false

  /** True only for SSE transport failures — the only paths that force-pull messages. */
  function streamGapNeedsMessageCatchUp(reason: string): boolean {
    return (
      reason === 'server_lagged'
      || reason === 'stream_ended'
      || reason === 'stream_ended_idle'
      || reason === 'stream_error'
      || reason === 'stream_gateway_error'
      || reason === 'sse_gap'
    )
  }

  /**
   * Reconcile run flags with the dispatcher.
   * Message catch-up (`force` hydrate) when SSE dropped / lagged, or when the
   * tab returns / network recovers while the current turn is still generating
   * (browser may keep a half-open stream without firing onGap).
   */
  function resyncAfterStreamGap(reason: string) {
    let mode: 'flags' | 'catch_up' = streamGapNeedsMessageCatchUp(reason)
      ? 'catch_up'
      : 'flags'
    if (
      mode === 'flags'
      && (reason === 'visibility' || reason === 'online')
      && currentId.value
      && isConversationGenerating(currentId.value)
    ) {
      mode = 'catch_up'
    }
    console.info('[chat] resyncAfterStreamGap', reason, mode)
    if (streamGapResyncTimer != null) {
      window.clearTimeout(streamGapResyncTimer)
    }
    streamGapResyncTimer = window.setTimeout(() => {
      streamGapResyncTimer = null
      void syncRunStateFromDispatcherQueue(mode)
    }, 300)
  }

  function wireStreamGapRecovery() {
    if (streamGapWired || typeof window === 'undefined') return
    streamGapWired = true
    // Online / visibility: always reconcile flags; catch_up when current turn
    // is still generating (see resyncAfterStreamGap).
    window.addEventListener('online', () => resyncAfterStreamGap('online'))
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') {
        resyncAfterStreamGap('visibility')
      }
    })
  }

  /**
   * Re-arm the collapse-chip live clock after refresh / SSE restore / conversation
   * switch. `recordTurnStart` only runs on dispatch, so without this the「工作」
   * label falls back to a static createdAt span and appears frozen.
   */
  function ensureLiveTurnTiming(conv: Conversation) {
    for (let i = conv.messages.length - 1; i >= 0; i--) {
      const msg = conv.messages[i]
      if (!msg || msg.role !== 'user' || !isRealUserTaskMessage(msg)) continue
      ensureActiveTurnTiming(conv.id, msg.id, msg.createdAt)
      return
    }
  }

  /** Restore run UI when switching back to a conversation still streaming in the background. */
  function reconcileRunStateForConversation(conversationId: string) {
    const convId = conversationId.trim()
    if (!convId) return
    const conv = conversations.value.find(c => c.id === convId)
    if (!conv) return
    // Already flagged generating (e.g. after SSE restore): still re-arm the
    // collapse-chip clock — memory timing does not survive a full page reload.
    if (isConversationGenerating(convId)) {
      ensureLiveTurnTiming(conv)
      return
    }
    // A fresh dispatcher queue snapshot says this conversation has no live run:
    // DB rows still marked streaming / pending tool calls are leftovers of a
    // dead process (server restart / crash), not a live turn. Finalize them in
    // memory instead of reviving 「执行中」 — cancel cannot clear such a ghost
    // (the server has no run to cancel) and every refresh would resurrect it.
    if (
      lastQueueActiveIds &&
      Date.now() - lastQueueSnapshotAt <= QUEUE_SNAPSHOT_FRESH_MS &&
      !lastQueueActiveIds.has(convId)
    ) {
      normalizeInterruptedMessages(conv.messages)
      return
    }
    for (let i = conv.messages.length - 1; i >= 0; i--) {
      const msg = conv.messages[i]
      if (msg.role !== 'assistant') continue
      normalizeStaleEndedAssistantTurn(msg)
      if (assistantTurnActivelyRunning(msg) || messageIsLiveGenerating(msg)) {
        // Prefer streaming status when tools are still live but the flag was lost.
        if (msg.status !== 'streaming' && msg.status !== 'pending') {
          msg.status = 'streaming'
        }
        patchRunState(convId, { generating: true, queued: false, activeMessageId: msg.id })
        ensureLiveTurnTiming(conv)
        console.info('[chat] reconcileRunState: restored generating', convId, msg.id)
        return
      }
      break
    }
  }

  /**
   * Finalize stuck streaming rows only when this conversation is truly idle.
   * Must run *after* reconcile — otherwise a lost `generating` flag lets
   * normalize wipe in-flight tools, and the next paint looks like a finished turn
   * (「工作」chip + no live tool line) until the next stream event.
   */
  function normalizeInterruptedIfIdle(conv: Conversation) {
    if (isConversationGenerating(conv.id)) return
    if (conv.messages.some(m => messageIsLiveGenerating(m))) {
      reconcileRunStateForConversation(conv.id)
      if (isConversationGenerating(conv.id)) return
    }
    normalizeInterruptedAssistantStatuses([conv])
  }

  /**
   * Scoped sub-agent rows never pass through `normalizeInterruptedMessages`, so an
   * `ask_user` whose waiter died stays pending and keeps the composer banner stuck.
   * Close them once the conversation is known idle (no turn running, no live job).
   */
  function finalizeStuckScopedAskUserIfIdle(conv: Conversation) {
    if (isConversationGenerating(conv.id)) return
    const rows = scopedStore.listRows(conv.id)
    if (rows.length === 0) return
    const closed = finalizeStuckScopedAskUser(rows, conv.messages)
    if (closed.length === 0) return
    for (const row of closed) scopedStore.touchRow(conv.id, row.id)
    console.info('[chat] closed stuck scoped ask_user rows', conv.id, closed.length)
  }

  const generating = computed(() => {
    const id = currentId.value
    return id ? isConversationGenerating(id) : false
  })

  const activeGeneratingMessageId = computed(() => {
    const id = currentId.value
    return id ? runStateFor(id).activeMessageId : null
  })

  /** Current conversation's ephemeral context-compression marker (auto-clears when done). */
  const contextCompressing = computed(() => {
    const id = currentId.value
    return id ? runStateFor(id).contextCompressing : null
  })

  /**
   * Current conversation's ephemeral run-status line (host retry / reconnect
   * progress). Empty unless the live turn reported one; cleared on Done/Error.
   */
  const runStatusText = computed(() => {
    const id = currentId.value
    return id ? runStateFor(id).runStatusText : null
  })

  /**
   * Current conversation's turn failure, shown as a strip at the end of the
   * turn it belongs to. Empty when the run succeeded or a new turn started.
   */
  const runError = computed(() => {
    const id = currentId.value
    return id ? runStateFor(id).runError : null
  })

  function effectiveConversationLeadAgentId(conv?: Conversation | null): string {
    const id = conv?.leadAgentId?.trim()
    return id || DEFAULT_LEAD_AGENT_ID
  }

  /** Per-conversation performance mode; falls back to the global default for the effective lead agent. */
  function effectiveConversationPerformanceMode(conv?: Conversation | null): PerformanceMode | undefined {
    if (conv?.performanceMode === 'fast' || conv?.performanceMode === 'standard' || conv?.performanceMode === 'expert') {
      return conv.performanceMode
    }
    return undefined
  }

  function applySessionAgentToConversation(
    conv: Conversation,
    leadAgentId: string
  ) {
    conv.leadAgentId = leadAgentId.trim() || DEFAULT_LEAD_AGENT_ID
    conv.updatedAt = Date.now()
  }

  function applySessionPerformanceModeToConversation(conv: Conversation, mode: PerformanceMode) {
    conv.performanceMode = mode
    conv.updatedAt = Date.now()
  }

  async function refreshSubAgentTaskBoards(conversationId: string) {
    const conv = conversations.value.find(c => c.id === conversationId)
    if (!conv) return
    const jobs: Promise<void>[] = []
    for (const msg of conv.messages) {
      for (const trace of msg.agentTrace ?? []) {
        if ((trace.depth ?? 0) === 0) continue
        const taskId = resolveTraceTaskId(trace)
        if (!taskId) continue
        jobs.push(refreshTaskBoard(conversationId, taskId, traceLookupId(trace)))
      }
    }
    await Promise.all(jobs)
  }

  /** Child task board for a delegated trace (`{taskId}:{agentId}`). */
  function lookupChildTaskBoard(
    convId: string | null,
    traceId: string,
    legacyLeadMessageId?: string | null
  ): TaskBoardDocument | null {
    return taskBoardMgr.lookupChildTaskBoard(convId, traceId, legacyLeadMessageId)
  }

  function ensureImConversation(conversationId: string, title?: string) {
    if (!isImConversation(conversationId)) return
    if (conversations.value.some(c => c.id === conversationId)) return
    conversations.value = [
      {
        id: conversationId,
        title: title ?? imConversationTitle(conversationId),
        messages: [],
        createdAt: Date.now(),
        updatedAt: Date.now(),
        skillIds: [],
        toolRoundsUsed: 0,
        leadAgentId: DEFAULT_LEAD_AGENT_ID
      },
      ...conversations.value
    ]
    markMetaDirty(conversationId)
  }

  /** Ensure an automation session shell exists when stream events target the active view. */
  function ensureCronStreamConversation(conversationId: string) {
    if (!conversationId.startsWith('cron:') && !conversationId.startsWith('webhook:')) return
    if (currentId.value !== conversationId) return
    if (conversations.value.some(c => c.id === conversationId)) return
    const title = conversationId.startsWith('webhook:')
      ? `[Webhook] ${conversationId.slice('webhook:'.length)}`
      : '[定时] cron 会话'
    conversations.value.unshift({
      id: conversationId,
      title,
      createdAt: Date.now(),
      updatedAt: Date.now(),
      messages: [],
      skillIds: [],
      toolRoundsUsed: 0,
      workspaceRoot: '',
      workspaceUserSet: false,
      workspaceInheritDisabled: false,
      leadAgentId: DEFAULT_LEAD_AGENT_ID
    })
  }

  function compareConversationsByPinThenActivity(
    a: { isPinned?: boolean; updatedAt: number; id: string },
    b: { isPinned?: boolean; updatedAt: number; id: string }
  ): number {
    return Number(!!b.isPinned) - Number(!!a.isPinned)
      || b.updatedAt - a.updatedAt
      || b.id.localeCompare(a.id)
  }

  function sortConversationsInPlace(): void {
    conversations.value = [...conversations.value].sort(compareConversationsByPinThenActivity)
  }

  function metaToConversationShell(m: ConversationMeta): Conversation {
    return {
      id: m.id,
      title: m.title,
      createdAt: m.createdAt,
      updatedAt: m.updatedAt,
      isPinned: !!m.isPinned,
      messages: [],
      skillIds: m.skillIds ?? [],
      toolRoundsUsed: m.toolRoundsUsed,
      computerMonitorId: m.computerMonitorId,
      projectId: m.projectId,
      workspaceRoot: m.workspaceRoot,
      workspaceUserSet: m.workspaceUserSet,
      workspaceInheritDisabled: m.workspaceInheritDisabled,
      leadAgentId: m.leadAgentId,
      performanceMode: m.performanceMode,
      messageCount: m.messageCount
    }
  }

  /**
   * Prefer the last selected conversation on boot. If it is outside the first
   * meta page, fetch its meta and inject a shell; otherwise fall back to the
   * newest sidebar row.
   */
  async function resolveBootConversationId(shells: Conversation[]): Promise<string> {
    const fallback = shells[0]!.id
    const lastId = readLastConversationId()
    if (!lastId) return fallback
    if (conversations.value.some(c => c.id === lastId)) {
      console.info('[chat] boot: restore last conversation from loaded metas', lastId)
      return lastId
    }
    try {
      const meta = await loadConversationMeta(lastId)
      if (!meta) {
        console.info('[chat] boot: last conversation missing; using newest', lastId)
        clearLastConversationId(lastId)
        return fallback
      }
      const shell = metaToConversationShell(meta)
      if (!shell.leadAgentId?.trim()) shell.leadAgentId = DEFAULT_LEAD_AGENT_ID
      conversations.value = [shell, ...conversations.value]
      sortConversationsInPlace()
      console.info('[chat] boot: restored last conversation outside first page', lastId)
      return lastId
    } catch (err) {
      console.warn('[chat] boot: loadConversationMeta failed; using newest', lastId, err)
      return fallback
    }
  }

  async function init() {
    // Kick off global SSE immediately so the handshake overlaps project/meta
    // hydration — otherwise first send waits on a late connect.
    const streamSetup = !unlisten
      ? onStream(handleEvent, 'global', reason => resyncAfterStreamGap(reason))
          .then(fn => {
            unlisten = fn
          })
          .catch(err => {
            console.error('[chat] onStream failed at boot', err)
          })
      : Promise.resolve()
    wireStreamGapRecovery()

    await refreshProjects()
    // Boot path: load only the first page of conversation metas (no messages).
    // The active conversation's messages are hydrated on demand below; other
    // conversations are hydrated when the user selects them.
    const firstPage = await loadConversationMetas(null, META_PAGE_SIZE).catch(err => {
      console.error('[chat] loadConversationMetas failed at boot', err)
      return { items: [] as ConversationMeta[], nextCursor: null } as ConversationMetaPage
    })
    const metas = firstPage.items
    const pruned = pruneDuplicateBlankConversations(metas.map(metaToConversationShell))
    const shells = pruned.list
    for (const conv of shells) {
      if (!conv.leadAgentId?.trim()) conv.leadAgentId = DEFAULT_LEAD_AGENT_ID
    }
    conversations.value = shells
    sortConversationsInPlace()
    nextCursor.value = firstPage.nextCursor
    // 置顶 section renders every pinned meta (5-row scroll viewport only).
    // Drain further pages while the trailing row is still pinned.
    await ensureAllPinnedMetasLoaded()
    // IM conversations can derive a title purely from their id (no messages
    // needed); persist any such title fixes as targeted delta writes. Desktop
    // blank pruning needs no upsert here — pruned blanks are deleted explicitly
    // below via deleteConversationApi, and retained conversations are unchanged.
    for (const conv of conversations.value) {
      if (maybeUpdateConversationTitle(conv)) markMetaDirty(conv.id)
    }
    // Explicitly delete any duplicate blank conversations pruned above (only
    // those we actually saw this boot).
    for (const blankId of pruned.prunedBlankIds) {
      clearLastConversationId(blankId)
      void deleteConversationApi(blankId).catch(err =>
        console.error('[chat] boot prune: deleteConversation failed', blankId, err)
      )
    }

    if (shells.length === 0) {
      newConversation()
    } else {
      const bootId = await resolveBootConversationId(shells)
      const bootConv =
        conversations.value.find(c => c.id === bootId) ?? shells[0]!
      currentId.value = bootConv.id
      writeLastConversationId(bootConv.id)
      touchConversation(bootConv.id)
      await ensureConversationProjectLoaded(bootConv)
      await syncRunStateFromDispatcherQueue()
      await ensureMessagesLoaded(bootConv.id)
      // Full reload does not emit SSE onGap on the first open; if a turn is still
      // running, force one catch_up so DB writes during unload/handshake land.
      if (isConversationGenerating(bootConv.id)) {
        void syncRunStateFromDispatcherQueue('catch_up')
      }
      loadActiveComposerDraft(currentId.value)
    }

    await streamSetup
    if (currentId.value) {
      void refreshTaskBoard(currentId.value)
      void refreshSubAgentTaskBoards(currentId.value)
    }
  }

  function projectById(projectId?: string): Project | undefined {
    const id = projectId?.trim()
    if (!id) return undefined
    return projects.value.find(project => project.id === id) ?? projectDetails.value[id]
  }

  function compareProjectsByActivity(a: Project, b: Project): number {
    return Number(b.isPinned) - Number(a.isPinned)
      || b.lastActivityAt - a.lastActivityAt
      || b.id.localeCompare(a.id)
  }

  function syncProjectActivityInMemory(conv: Conversation): void {
    const projectId = conv.projectId?.trim()
    if (!projectId) return
    const sidebarProject = projects.value.find(project => project.id === projectId)
    if (sidebarProject && conv.updatedAt > sidebarProject.lastActivityAt) {
      sidebarProject.lastActivityAt = conv.updatedAt
      projects.value = [...projects.value].sort(compareProjectsByActivity)
    }
    const detail = projectDetails.value[projectId]
    if (detail && conv.updatedAt > detail.lastActivityAt) {
      projectDetails.value = {
        ...projectDetails.value,
        [projectId]: { ...detail, lastActivityAt: conv.updatedAt }
      }
    }
  }

  async function ensureProjectLoaded(projectId: string): Promise<Project | null> {
    const id = projectId.trim()
    if (!id) return null
    const existing = projectById(id)
    if (existing) return existing
    const inFlight = projectLoads.get(id)
    if (inFlight) return inFlight

    const load = loadProjectApi(id)
      .then(project => {
        if (!project) {
          console.warn('[chat] conversation project is unavailable', { projectId: id })
          return null
        }
        projectDetails.value = { ...projectDetails.value, [id]: project }
        return project
      })
      .catch(err => {
        console.warn('[chat] load conversation project failed', { projectId: id, error: err })
        return null
      })
      .finally(() => projectLoads.delete(id))
    projectLoads.set(id, load)
    return load
  }

  async function ensureConversationProjectLoaded(conv: Conversation): Promise<void> {
    if (!conv.projectId) return
    const project = await ensureProjectLoaded(conv.projectId)
    if (project) syncConversationProjectWorkspace(conv)
  }

  async function refreshProjects() {
    try {
      // Same first page as「加载更多项目」so hasMoreProjects is correct without a click.
      const page = await loadProjects(null, SIDEBAR_PROJECT_PAGE_SIZE)
      projects.value = page.items.sort(compareProjectsByActivity)
      hasMoreProjects.value = page.nextCursor !== null
      console.info(
        '[chat] refreshProjects: count=%s hasMore=%s',
        projects.value.length,
        hasMoreProjects.value
      )
    } catch (err) {
      console.error('[chat] loadProjects (sidebar page) failed', err)
      projects.value = []
      hasMoreProjects.value = false
    }
  }

  async function loadMoreProjects() {
    if (loadingMoreProjects.value || !hasMoreProjects.value) return
    const lastProject = projects.value[projects.value.length - 1]
    loadingMoreProjects.value = true
    try {
      const page = await loadProjects(
        lastProject
          ? { lastActivityAt: lastProject.lastActivityAt, id: lastProject.id }
          : null,
        SIDEBAR_PROJECT_PAGE_SIZE
      )
      const knownIds = new Set(projects.value.map(project => project.id))
      const fresh = page.items.filter(project => !knownIds.has(project.id))
      if (fresh.length > 0) {
        projects.value = [...projects.value, ...fresh].sort(compareProjectsByActivity)
      }
      hasMoreProjects.value = page.nextCursor !== null
      console.info(
        '[chat] loadMoreProjects: appended=%s hasMore=%s',
        fresh.length,
        hasMoreProjects.value
      )
    } catch (err) {
      console.error('[chat] loadMoreProjects failed', err)
      throw err
    } finally {
      loadingMoreProjects.value = false
    }
  }

  /** Delete a project and reconcile the active conversation with a valid fallback. */
  async function deleteProject(projectId: string): Promise<void> {
    const id = projectId.trim()
    if (!id) return

    await deleteProjectApi(id)
    const remainingProjectDetails = { ...projectDetails.value }
    delete remainingProjectDetails[id]
    projectDetails.value = remainingProjectDetails
    await refreshProjects()

    const deletedCurrent = current.value?.projectId === id
    conversations.value = conversations.value.filter(conv => conv.projectId !== id)

    // A deleted project's conversation can no longer be the active row. Select
    // an existing fallback project first; otherwise create an unowned session.
    if (deletedCurrent || !current.value || current.value.projectId === id) {
      const fallbackProject = projects.value.find(project => !project.isArchived)
        ?? projects.value.find(project => project.isDefault)
      const fallbackConversation = fallbackProject
        ? conversations.value
          .filter(conv => conv.projectId === fallbackProject.id)
          .sort((a, b) => b.updatedAt - a.updatedAt)[0]
        : undefined

      if (fallbackConversation) {
        openConversation(fallbackConversation.id)
      } else {
        newConversation(fallbackProject?.id, fallbackProject?.workspaceRoot)
      }
    }
  }

  /**
   * Load messages for a conversation if not already hydrated this session.
   * Runs the per-conversation normalizers that previously ran once over every
   * conversation at boot. Skips conversations currently generating unless
   * `force` is set (automation "查看会话" while a webhook/cron run is active).
   */
  function applyMessagePageState(
    convId: string,
    page: {
      hasMoreOlder: boolean
      hasMoreNewer: boolean
      oldestPosition: number | null
      newestPosition: number | null
    },
    extra?: Partial<MessagePageState>
  ) {
    messagePageByConv.value = {
      ...messagePageByConv.value,
      [convId]: {
        hasMoreOlder: page.hasMoreOlder,
        hasMoreNewer: page.hasMoreNewer,
        oldestPosition: page.oldestPosition,
        newestPosition: page.newestPosition,
        loadingOlder: false,
        loadingNewer: false,
        ...extra
      }
    }
  }

  function messagePageState(convId: string): MessagePageState | null {
    return messagePageByConv.value[convId] ?? null
  }

  function prependMessagesById(existing: ChatMessage[], older: ChatMessage[]): ChatMessage[] {
    return mergeMessagePage(existing, older, 'older')
  }

  function appendMessagesById(
    existing: ChatMessage[],
    newer: ChatMessage[],
    afterPosition?: number | null
  ): ChatMessage[] {
    return mergeMessagePage(existing, newer, 'newer', { afterPosition })
  }

  /** Copy wire-only `positions` (parallel to `page.messages`) onto the message objects. */
  function attachPagePositions(page: { messages: ChatMessage[]; positions?: number[] }): void {
    if (!page.positions || page.positions.length === 0) return
    page.messages.forEach((m, i) => {
      const pos = page.positions?.[i]
      if (pos != null) m.position = pos
    })
  }

  async function ensureMessagesLoaded(
    id: string,
    options?: { force?: boolean; silent?: boolean }
  ): Promise<boolean> {
    const convId = id.trim()
    if (!convId) return false
    const conv = conversations.value.find(c => c.id === convId)
    if (!conv) {
      console.warn('[chat] ensureMessagesLoaded: missing conversation', convId)
      return false
    }
    const staleHydration =
      hydratedIds.value.has(convId)
      && (conv.messageCount ?? 0) > 0
      && conv.messages.length === 0
    if (!options?.force && hydratedIds.value.has(convId) && !staleHydration) return true
    if (staleHydration) {
      console.warn('[chat] ensureMessagesLoaded: stale hydration, reloading', convId)
    }
    if (
      !options?.force
      && !staleHydration
      && isConversationGenerating(convId)
      && conv.messages.length > 0
    ) {
      console.info('[chat] ensureMessagesLoaded: skip hydrating generating conversation', convId)
      return true
    }
    const existing = messageHydrationPromises.get(convId)
    if (existing) {
      if (!options?.force) return existing
      // Wait out the in-flight load, then always start a fresh force fetch.
      // Returning the raced snapshot here dropped SSE catch_up / boot reloads
      // when another hydrate was already running (common right after refresh).
      await existing
      if (messagePageState(convId)?.hasMoreNewer) {
        console.info('[chat] ensureMessagesLoaded: force tail after around hydrate', convId)
      } else {
        console.info('[chat] ensureMessagesLoaded: force refetch after in-flight hydrate', convId)
      }
    }

    const hydration = (async (): Promise<boolean> => {
      // silent: background SSE catch-up — avoid toggling hydrating UI (page flash).
      if (!options?.silent) {
        messagesLoadingIds.value = new Set([...messagesLoadingIds.value, convId])
      }
      try {
        // Always page by user turns. `force` only means re-fetch even if already
        // hydrated (SSE catch-up / cron refresh) — not "load entire transcript".
        // LLM history still comes from SQLite in run_chat; UI window is independent.
        const page = await loadConversationMessagesPage(convId, {
          limitTurns: DEFAULT_MESSAGE_PAGE_TURNS
        })
        attachPagePositions(page)
        const stripped = pageMessagesForMemory(page.messages)
        const dbPersistedIds = persistedCandidateMessageIds(stripped)
        let next = stripped
        if (isImConversation(convId)) {
          next = dedupeImInboundUserMessages(convId, stripped)
        }
        if (isConversationGenerating(convId) && conv.messages.length > 0) {
          const holeWindow = messagePageState(convId)?.hasMoreNewer === true
          const mode = holeWindow ? 'in-flight-tail' : 'keep-older'
          next = mergeHydratedMessages(conv.messages, next, mode)
          addPersistedMessageIds(convId, dbPersistedIds)
          console.info(
            '[chat] ensureMessagesLoaded: merged DB rows with in-memory stream',
            convId,
            mode,
            next.length
          )
        } else {
          replacePersistedMessageIds(convId, persistedCandidateMessageIds(next))
        }
        bumpPageWindowEpoch(convId)
        conv.messages = scopedStore.takeScopedFromMessages(convId, next)
        if (typeof page.messageCount === 'number') {
          conv.messageCount = page.messageCount
        }
        applyMessagePageState(convId, page)
        reconcileRunStateForConversation(convId)
        normalizeInterruptedIfIdle(conv)
        normalizeSubAgentTraces([conv])
        if (!hasBackgroundJobs(convId)) {
          applyPersistedBackgroundHostOutcomes(conv, stripped)
        }
        finalizeOrphansIfOccupancyEmpty(conv)
        finalizeStuckScopedAskUserIfIdle(conv)
        // Load-time stamp so trim does not treat missing viewedAt as forever-keep.
        stampLoadedUserMessages(convId, next, { onlyMissing: true })
        hydratedIds.value.add(convId)
        console.info(
          '[chat] ensureMessagesLoaded: hydrated',
          convId,
          next.length,
          'of',
          page.messageCount,
          'hasMoreOlder',
          page.hasMoreOlder
        )
        return true
      } catch (err) {
        console.error('[chat] ensureMessagesLoaded: load messages failed', convId, err)
        return false
      } finally {
        if (!options?.silent) {
          const next = new Set(messagesLoadingIds.value)
          next.delete(convId)
          messagesLoadingIds.value = next
        }
        messageHydrationPromises.delete(convId)
      }
    })()
    messageHydrationPromises.set(convId, hydration)
    return hydration
  }

  /** Prepend older complete user turns. Returns true when rows were added. */
  async function loadOlderMessages(id?: string): Promise<boolean> {
    const convId = (id ?? currentId.value ?? '').trim()
    if (!convId) return false
    const conv = conversations.value.find(c => c.id === convId)
    if (!conv) {
      console.warn('[chat] loadOlderMessages: missing conversation', convId)
      return false
    }
    let state = messagePageState(convId)
    // Self-heal: newConversation marks the conversation hydrated without ever
    // running a paging baseline, so a long-lived session (streamed for hours,
    // context-compressed many times) has no messagePageState. Without this,
    // scrolling up short-circuits on `!state?.hasMoreOlder` and never fetches
    // earlier history. Establish an authoritative tail baseline first.
    if (!state && conv.messages.length > 0) {
      console.info('[chat] loadOlderMessages: no paging baseline, hydrating first', convId)
      const ok = await ensureMessagesLoaded(convId, { force: true })
      if (!ok) return false
      state = messagePageState(convId)
      if (!state) return false
    }
    // hasMoreOlder with no cursor cannot page; rebuild from SQLite instead of
    // returning false forever (UI would neither load nor show「没有更早的消息」).
    if (state?.hasMoreOlder && state.oldestPosition == null && conv.messages.length > 0) {
      console.info('[chat] loadOlderMessages: missing oldestPosition, hydrating', convId)
      const ok = await ensureMessagesLoaded(convId, { force: true })
      if (!ok) return false
      state = messagePageState(convId)
    }
    if (!state?.hasMoreOlder || state.oldestPosition == null) {
      console.info('[chat] loadOlderMessages: nothing older', convId)
      if (state?.hasMoreOlder) {
        applyMessagePageState(convId, {
          hasMoreOlder: false,
          hasMoreNewer: state.hasMoreNewer,
          oldestPosition: state.oldestPosition,
          newestPosition: state.newestPosition
        })
      }
      return false
    }
    // Strict serial: never start a second page while one is in flight.
    // Do not join the in-flight promise — callers must wait and retry later.
    if (
      state.loadingOlder
      || state.loadingNewer
      || olderLoadPromises.has(convId)
      || newerLoadPromises.has(convId)
    ) {
      console.info('[chat] loadOlderMessages: busy, skip concurrent', convId)
      return false
    }

    applyMessagePageState(convId, state, { loadingOlder: true })
    const oldestAtStart = state.oldestPosition
    const epochAtStart = currentPageWindowEpoch(convId)
    const load = (async (): Promise<boolean> => {
      try {
        const page = await loadConversationMessagesPage(convId, {
          limitTurns: DEFAULT_MESSAGE_PAGE_TURNS,
          beforePosition: oldestAtStart
        })
        if (currentPageWindowEpoch(convId) !== epochAtStart) {
          console.warn('[chat] loadOlderMessages: discarded stale page after window replace', convId)
          return false
        }
        attachPagePositions(page)
        const stripped = pageMessagesForMemory(page.messages)
        if (stripped.length === 0) {
          const moreOlder = page.hasMoreOlder === true
          const nextOldest = page.oldestPosition ?? oldestAtStart
          applyMessagePageState(convId, {
            hasMoreOlder: moreOlder,
            hasMoreNewer: state.hasMoreNewer,
            oldestPosition: moreOlder ? nextOldest : oldestAtStart,
            newestPosition: state.newestPosition
          })
          if (!moreOlder) {
            console.info('[chat] loadOlderMessages: empty older page, at start', convId)
          } else {
            console.warn(
              '[chat] loadOlderMessages: empty older page but backend has more',
              convId,
              'oldest',
              nextOldest
            )
          }
          return false
        }
        const beforeLen = conv.messages.length
        conv.messages = scopedStore.takeScopedFromMessages(
          convId,
          prependMessagesById(conv.messages, stripped)
        )
        addPersistedMessageIds(convId, persistedCandidateMessageIds(stripped))
        normalizeSubAgentTraces([conv])
        // Older pages are historical. Stuck streaming/pending rows would be
        // classified as active turns and skip collapse when「默认收缩」is off
        // (hiddenCount=0 → full process, no elapsed chip).
        // Scope to the page just prepended: `[conv]` also rewrote the live tail,
        // which finalizes a still-blocked tool (ask_user) into `interrupted`
        // while the backend is still waiting.
        normalizeInterruptedMessages(stripped)
        stampLoadedUserMessages(convId, stripped)
        applyMessagePageState(convId, {
          hasMoreOlder: page.hasMoreOlder,
          hasMoreNewer: state.hasMoreNewer,
          oldestPosition: page.oldestPosition ?? oldestAtStart,
          newestPosition: state.newestPosition
        })
        console.info(
          '[chat] loadOlderMessages: prepended',
          convId,
          conv.messages.length - beforeLen,
          'hasMoreOlder',
          page.hasMoreOlder
        )
        return conv.messages.length > beforeLen
      } catch (err) {
        console.error('[chat] loadOlderMessages failed', convId, err)
        applyMessagePageState(convId, state, { loadingOlder: false })
        return false
      } finally {
        olderLoadPromises.delete(convId)
        const cur = messagePageByConv.value[convId]
        if (cur?.loadingOlder) {
          messagePageByConv.value = {
            ...messagePageByConv.value,
            [convId]: { ...cur, loadingOlder: false }
          }
        }
      }
    })()
    olderLoadPromises.set(convId, load)
    return load
  }

  /**
   * Drop a stale `loadingOlder` flag when no request is in flight (e.g. after
   * WebView OOM left the button stuck on「加载中…」).
   */
  function clearStuckOlderLoading(id?: string): void {
    const convId = (id ?? currentId.value ?? '').trim()
    if (!convId) return
    const state = messagePageState(convId)
    if (!state?.loadingOlder || olderLoadPromises.has(convId)) return
    console.warn('[chat] clearStuckOlderLoading', convId)
    applyMessagePageState(convId, state, { loadingOlder: false })
  }

  /** Append newer complete user turns (toward the transcript tail). Returns true when rows were added. */
  async function loadNewerMessages(id?: string): Promise<boolean> {
    const convId = (id ?? currentId.value ?? '').trim()
    if (!convId) return false
    const conv = conversations.value.find(c => c.id === convId)
    if (!conv) {
      console.warn('[chat] loadNewerMessages: missing conversation', convId)
      return false
    }
    const state = messagePageState(convId)
    if (!state?.hasMoreNewer || state.newestPosition == null) {
      console.info('[chat] loadNewerMessages: nothing newer', convId)
      return false
    }
    if (
      state.loadingOlder
      || state.loadingNewer
      || olderLoadPromises.has(convId)
      || newerLoadPromises.has(convId)
    ) {
      console.info('[chat] loadNewerMessages: busy, skip concurrent', convId)
      return false
    }

    applyMessagePageState(convId, state, { loadingNewer: true })
    const newestAtStart = state.newestPosition
    const epochAtStart = currentPageWindowEpoch(convId)
    const load = (async (): Promise<boolean> => {
      try {
        const page = await loadConversationMessagesPage(convId, {
          limitTurns: DEFAULT_MESSAGE_PAGE_TURNS,
          afterPosition: newestAtStart
        })
        if (currentPageWindowEpoch(convId) !== epochAtStart) {
          console.warn('[chat] loadNewerMessages: discarded stale page after window replace', convId)
          return false
        }
        attachPagePositions(page)
        const stripped = pageMessagesForMemory(page.messages)
        if (stripped.length === 0) {
          applyMessagePageState(convId, {
            hasMoreOlder: state.hasMoreOlder,
            hasMoreNewer: false,
            oldestPosition: state.oldestPosition,
            newestPosition: newestAtStart
          })
          return false
        }
        const retained = retainIncomingNewerMessages(conv.messages, stripped, {
          afterPosition: newestAtStart
        })
        if (retained.length === 0) {
          const stillHole = hasDisconnectedLiveTail(conv.messages, newestAtStart)
          applyMessagePageState(convId, {
            hasMoreOlder: state.hasMoreOlder,
            hasMoreNewer: stillHole,
            oldestPosition: state.oldestPosition,
            newestPosition: newestAtStart
          })
          console.warn(
            '[chat] loadNewerMessages: ignored older page at bottom',
            convId,
            'afterPosition',
            newestAtStart,
            'dropped',
            stripped.length,
            'stillHole',
            stillHole
          )
          return false
        }
        const beforeLen = conv.messages.length
        conv.messages = scopedStore.takeScopedFromMessages(
          convId,
          appendMessagesById(conv.messages, retained, newestAtStart)
        )
        addPersistedMessageIds(convId, persistedCandidateMessageIds(retained))
        normalizeSubAgentTraces([conv])
        normalizeInterruptedIfIdle(conv)
        finalizeStuckScopedAskUserIfIdle(conv)
        stampLoadedUserMessages(convId, retained)
        applyMessagePageState(convId, {
          hasMoreOlder: state.hasMoreOlder,
          hasMoreNewer: page.hasMoreNewer,
          oldestPosition: state.oldestPosition,
          newestPosition: page.newestPosition ?? newestAtStart
        })
        console.info(
          '[chat] loadNewerMessages: appended',
          convId,
          conv.messages.length - beforeLen,
          'hasMoreNewer',
          page.hasMoreNewer
        )
        return conv.messages.length > beforeLen
      } catch (err) {
        console.error('[chat] loadNewerMessages failed', convId, err)
        applyMessagePageState(convId, state, { loadingNewer: false })
        return false
      } finally {
        newerLoadPromises.delete(convId)
        const cur = messagePageByConv.value[convId]
        if (cur?.loadingNewer) {
          messagePageByConv.value = {
            ...messagePageByConv.value,
            [convId]: { ...cur, loadingNewer: false }
          }
        }
      }
    })()
    newerLoadPromises.set(convId, load)
    return load
  }

  /**
   * Drop a stale `loadingNewer` flag when no request is in flight.
   */
  function clearStuckNewerLoading(id?: string): void {
    const convId = (id ?? currentId.value ?? '').trim()
    if (!convId) return
    const state = messagePageState(convId)
    if (!state?.loadingNewer || newerLoadPromises.has(convId)) return
    console.warn('[chat] clearStuckNewerLoading', convId)
    applyMessagePageState(convId, state, { loadingNewer: false })
  }

  /**
   * Trim the oldest in-memory messages of the *current* conversation so a very
   * long thread does not keep every loaded turn in RAM forever. Only user
   * messages not viewed within `TRIM_HISTORY_STALE_MS` (and their preceding
   * rows) are removed; the paging cursor is moved forward so scrolling back up
   * reloads them from disk via `loadOlderMessages`. Streamed / not-yet-
   * persisted rows are never cut.
   * @returns number of messages removed.
   */
  function trimConversationHistory(id: string): number {
    const convId = id.trim()
    if (!convId) return 0
    const conv = conversations.value.find(c => c.id === convId)
    if (!conv || conv.messages.length === 0) return 0

    const messages = conv.messages
    const cut = computeHistoryTrimCutByViewedAt(
      messages,
      messageViewedAtByConv.get(convId) ?? EMPTY_VIEWED_MAP,
      Date.now(),
      TRIM_HISTORY_STALE_MS,
      TRIM_HISTORY_MIN_KEEP_TURNS
    )
    if (cut <= 0) return 0

    scopedStore.evictForRemovedMessages(convId, messages.slice(0, cut))
    conv.messages = messages.slice(cut)
    // Drop viewedAt records for removed rows so the map does not grow unbounded.
    const viewed = messageViewedAtByConv.get(convId)
    if (viewed) {
      for (const msg of messages.slice(0, cut)) {
        viewed.delete(msg.id)
      }
    }
    const newFirst = conv.messages[0]
    if (newFirst?.position != null) {
      const state = messagePageByConv.value[convId]
      if (state) {
        messagePageByConv.value = {
          ...messagePageByConv.value,
          [convId]: {
            ...state,
            // The removed rows still exist in SQLite before this position, so
            // scrolling up re-fetches them (hasMoreOlder must stay true).
            oldestPosition: newFirst.position,
            hasMoreOlder: true
          }
        }
      }
    } else if (conv.messages.length > 0 && messagePageByConv.value[convId]) {
      // 方案B兜底：trim 发生在 append 落库写回 position 之前（stream 消息
      // 尚未带 position）。丢弃建会话时的假分页基线，让 loadOlderMessages
      // 用权威分页自愈重建。
      console.info(
        '[chat] trimmed history without positions; dropping paging baseline',
        convId
      )
      const next = { ...messagePageByConv.value }
      delete next[convId]
      messagePageByConv.value = next
    }
    console.info(
      '[chat] trimmed conversation history',
      convId,
      'removed',
      cut,
      'kept',
      conv.messages.length,
      'oldestPosition',
      newFirst?.position
    )
    return cut
  }

  /**
   * Record that a user message entered memory or the viewport.
   * Used by the history trimmer to decide which turns may leave RAM.
   * @param at — stamp time; defaults to now (viewport renewal). Load/send
   *   paths pass load time or `createdAt`.
   */
  function markUserMessageViewed(convId: string, messageId: string, at?: number): void {
    const key = convId.trim()
    if (!key || !messageId) return
    let map = messageViewedAtByConv.get(key)
    if (!map) {
      map = new Map()
      messageViewedAtByConv.set(key, map)
    }
    map.set(messageId, at ?? Date.now())
  }

  /**
   * Stamp user rows that just entered memory (hydrate / load-older / load-newer / around).
   * `onlyMissing` preserves newer viewport renewals when merging with an
   * in-flight stream.
   */
  function stampLoadedUserMessages(
    convId: string,
    messages: ChatMessage[],
    options?: { onlyMissing?: boolean; at?: number }
  ): void {
    const key = convId.trim()
    if (!key || messages.length === 0) return
    const at = options?.at ?? Date.now()
    const onlyMissing = options?.onlyMissing === true
    const existing = onlyMissing ? messageViewedAtByConv.get(key) : undefined
    for (const msg of messages) {
      if (msg.role !== 'user' || !msg.id) continue
      if (onlyMissing && existing?.has(msg.id)) continue
      markUserMessageViewed(key, msg.id, at)
    }
  }

  /** Load a turn window around a message (sidebar FTS jump). */
  async function ensureMessagesAround(
    id: string,
    messageId: string,
    options?: { silent?: boolean }
  ): Promise<boolean> {
    const convId = id.trim()
    const targetId = messageId.trim()
    if (!convId || !targetId) return false
    const conv = conversations.value.find(c => c.id === convId)
    if (!conv) {
      console.warn('[chat] ensureMessagesAround: missing conversation', convId)
      return false
    }
    if (conv.messages.some(m => m.id === targetId) && hydratedIds.value.has(convId)) {
      console.info('[chat] ensureMessagesAround: target already loaded', convId, targetId)
      return true
    }

    const existing = messageHydrationPromises.get(convId)
    if (existing) {
      await existing
      if (conv.messages.some(m => m.id === targetId)) return true
    }

    const hydration = (async (): Promise<boolean> => {
      if (!options?.silent) {
        messagesLoadingIds.value = new Set([...messagesLoadingIds.value, convId])
      }
      try {
        const page = await loadConversationMessagesPage(convId, {
          limitTurns: DEFAULT_MESSAGE_PAGE_TURNS,
          aroundMessageId: targetId
        })
        attachPagePositions(page)
        const stripped = pageMessagesForMemory(page.messages)
        let next = stripped
        if (isImConversation(convId)) {
          next = dedupeImInboundUserMessages(convId, stripped)
        }
        if (!next.some(m => !m.anchorMessageId?.trim())) {
          console.warn(
            '[chat] ensureMessagesAround: empty lead page, keep current window',
            convId,
            targetId
          )
          return false
        }
        if (isConversationGenerating(convId) && conv.messages.length > 0) {
          next = mergeHydratedMessages(conv.messages, next, 'in-flight-tail')
          addPersistedMessageIds(convId, persistedCandidateMessageIds(stripped))
        } else {
          replacePersistedMessageIds(convId, persistedCandidateMessageIds(next))
        }
        bumpPageWindowEpoch(convId)
        conv.messages = scopedStore.takeScopedFromMessages(convId, next)
        if (typeof page.messageCount === 'number') {
          conv.messageCount = page.messageCount
        }
        applyMessagePageState(convId, page)
        reconcileRunStateForConversation(convId)
        normalizeInterruptedIfIdle(conv)
        normalizeSubAgentTraces([conv])
        if (!hasBackgroundJobs(convId)) {
          applyPersistedBackgroundHostOutcomes(conv, stripped)
        }
        finalizeOrphansIfOccupancyEmpty(conv)
        finalizeStuckScopedAskUserIfIdle(conv)
        stampLoadedUserMessages(convId, next, { onlyMissing: true })
        hydratedIds.value.add(convId)
        console.info(
          '[chat] ensureMessagesAround: hydrated',
          convId,
          targetId,
          next.length,
          'hasMoreOlder',
          page.hasMoreOlder,
          'hasMoreNewer',
          page.hasMoreNewer
        )
        return next.some(m => m.id === targetId)
      } catch (err) {
        console.error('[chat] ensureMessagesAround failed', convId, targetId, err)
        return false
      } finally {
        if (!options?.silent) {
          const next = new Set(messagesLoadingIds.value)
          next.delete(convId)
          messagesLoadingIds.value = next
        }
        messageHydrationPromises.delete(convId)
      }
    })()

    messageHydrationPromises.set(convId, hydration)
    return hydration
  }

  /** Fetch the next page of conversation metas and append to the sidebar. */
  async function loadMoreConversations(): Promise<void> {
    if (!nextCursor.value || loadingMoreConversations.value) return
    loadingMoreConversations.value = true
    try {
      const page = await loadConversationMetas(nextCursor.value, META_PAGE_SIZE)
      const existingIds = new Set(conversations.value.map(c => c.id))
      const fresh = page.items
        .map(metaToConversationShell)
        .filter(c => !existingIds.has(c.id))
      if (fresh.length > 0) {
        for (const conv of fresh) {
          if (!conv.leadAgentId?.trim()) conv.leadAgentId = DEFAULT_LEAD_AGENT_ID
        }
        conversations.value = [...conversations.value, ...fresh]
        sortConversationsInPlace()
      }
      nextCursor.value = page.nextCursor
      console.info('[chat] loadMoreConversations: appended', fresh.length, 'nextCursor=', page.nextCursor)
    } catch (err) {
      console.error('[chat] loadMoreConversations failed', err)
    } finally {
      loadingMoreConversations.value = false
    }
  }

  /**
   * Pinned metas sort first. Keep fetching pages until the trailing loaded row
   * is unpinned (or there is no next page), so the 置顶 section always has the
   * full pinned set even when it spans more than META_PAGE_SIZE.
   */
  async function ensureAllPinnedMetasLoaded(): Promise<void> {
    const maxPages = 100
    let pages = 0
    while (nextCursor.value && pages < maxPages) {
      const last = conversations.value[conversations.value.length - 1]
      if (!last?.isPinned) break
      pages += 1
      await loadMoreConversations()
    }
    const pinnedCount = conversations.value.filter(c => c.isPinned).length
    if (pages >= maxPages && nextCursor.value) {
      console.warn(
        '[chat] ensureAllPinnedMetasLoaded: stopped at page guard',
        maxPages,
        'pinned=',
        pinnedCount
      )
    } else {
      console.info('[chat] ensureAllPinnedMetasLoaded: pinned=', pinnedCount, 'extraPages=', pages)
    }
  }

  function toConversationMeta(c: Conversation): ConversationMeta {
    return {
      id: c.id,
      title: c.title,
      createdAt: c.createdAt,
      updatedAt: c.updatedAt,
      isPinned: !!c.isPinned,
      skillIds: c.skillIds,
      toolRoundsUsed: c.toolRoundsUsed,
      computerMonitorId: c.computerMonitorId,
      projectId: c.projectId,
      workspaceRoot: c.workspaceRoot,
      workspaceUserSet: c.workspaceUserSet,
      workspaceInheritDisabled: c.workspaceInheritDisabled,
      leadAgentId: c.leadAgentId,
      performanceMode: c.performanceMode
    }
  }

  function persistMeta() {
    // Mark ALL loaded conversations dirty and schedule a flush. Use this only
    // for rare multi-conversation changes (e.g. boot pruning). The hot path
    // (stream handlers, single-conversation edits) uses markMetaDirty(id) so
    // we don't upsert every loaded meta on every chat event.
    for (const c of conversations.value) dirtyMetaIds.value.add(c.id)
    scheduleMetaFlush()
  }

  function markMetaDirty(id: string) {
    dirtyMetaIds.value.add(id)
    const conv = conversations.value.find(conversation => conversation.id === id)
    if (conv) syncProjectActivityInMemory(conv)
    scheduleMetaFlush()
  }

  function scheduleMetaFlush() {
    if (saveTimer) window.clearTimeout(saveTimer)
    saveTimer = window.setTimeout(() => {
      void flushPersistMeta()
    }, 400)
  }

  async function flushPersistMeta(throwOnError = false) {
    if (saveTimer) {
      window.clearTimeout(saveTimer)
      saveTimer = null
    }
    const ids = dirtyMetaIds.value
    if (ids.size === 0) return
    // Snapshot+clear before the await so concurrent mutations queue a new flush.
    const pending = Array.from(ids)
    dirtyMetaIds.value = new Set()
    const byId = new Map(conversations.value.map(c => [c.id, c] as const))
    const metas: ConversationMeta[] = []
    for (const id of pending) {
      const c = byId.get(id)
      if (c) metas.push(toConversationMeta(c))
    }
    if (metas.length === 0) return
    try {
      await saveConversationMeta(metas)
    } catch (e) {
      // Preserve failed writes for the next flush instead of silently dropping them.
      const retry = new Set(dirtyMetaIds.value)
      for (const id of pending) retry.add(id)
      dirtyMetaIds.value = retry
      console.error('save meta error', e)
      if (throwOnError) throw e
      scheduleMetaFlush()
    }
  }

  /** P0: append client-held messages missing from DB (never deletes tool rows). */
  function persistAppend(conversationId: string) {
    const conv = conversations.value.find(c => c.id === conversationId)
    if (!conv) return
    const [stripped] = stripEphemeralDesktopNoticesForDisk([conv])
    const hydrated = hydratedIds.value.has(conversationId)
    const persistedIds = hydrated ? persistedIdsFor(conversationId) : undefined
    const leadAndScoped = [
      ...stripped.messages,
      ...scopedStore.listUnpersistedRows(conversationId, persistedIds)
    ]
    const messages = messagesForPersistAppend(leadAndScoped)
    if (messages.length === 0) {
      if (hydrated) {
        console.info(
          '[chat] persistAppend incremental empty',
          conversationId,
          'of',
          stripped.messages.length
        )
      }
      return
    }
    addPersistedMessageIds(conversationId, messages.map(m => m.id))
    if (hydrated) {
      console.info(
        '[chat] persistAppend incremental',
        conversationId,
        messages.length,
        'of',
        stripped.messages.length
      )
    }
    appendConversationMessages(conversationId, messages)
      .then(rows => {
        // 方案B：落库返回写入行的 SQLite position，写回内存消息对象，
        // 让 trimConversationHistory 的分页游标维护对新建会话生效。
        if (!rows?.length) return
        const conv = conversations.value.find(c => c.id === conversationId)
        if (!conv) return
        for (const row of rows) {
          const pos = row.position
          if (pos == null) continue
          const lead = conv.messages.find(m => m.id === row.messageId)
          if (lead) {
            lead.position = pos
            continue
          }
          const scoped = scopedStore.findRow(conversationId, row.messageId)
          if (scoped) scoped.position = pos
        }
      })
      .catch(e => console.error('append messages error', e))
  }

  /**
   * A failed run leaves an error card in the transcript. Once a later run
   * completes, that card is stale noise: drop it from memory and from disk so
   * it does not reappear after reload.
   */
  function pruneStaleErrorMessages(conversationId: string) {
    const conv = conversations.value.find(c => c.id === conversationId)
    if (!conv) return
    const staleIds = takeStaleErrorMessages(conv)
    if (staleIds.length === 0) return
    // Delete unconditionally: the persisted watermark is written before the
    // append round-trip, so a row can be marked persisted without ever landing
    // on disk — trusting the watermark would leak those rows back on reload.
    void deleteConversationMessages(conversationId, staleIds).catch(e =>
      console.warn('[chat] prune stale error messages failed', e)
    )
  }

  function setRunError(conversationId: string, error: RunErrorState) {
    patchRunState(conversationId, { runError: error })
  }

  function nextConversationActivityAt(now: number): number {
    const latestActivityAt = conversations.value.reduce(
      (latest, conversation) => Math.max(latest, conversation.updatedAt),
      0
    )
    return Math.max(now, latestActivityAt + 1)
  }

  function newConversation(
    projectId?: string,
    workspaceRoot?: string,
    options?: { forceNew?: boolean }
  ): Conversation {
    // Global creation starts unowned. Project-menu creation passes an explicit
    // id and therefore remains directly bound to that project.
    const resolvedProjectId = projectId
    const project = resolvedProjectId ? projects.value.find(p => p.id === resolvedProjectId) : undefined
    const resolvedWorkspaceRoot = workspaceRoot ?? project?.workspaceRoot ?? ''
    const existingBlank = resolvedProjectId && !options?.forceNew
      ? conversations.value.find(c => isBlankDesktopConversation(c) && c.projectId === resolvedProjectId)
      : undefined
    if (existingBlank) {
      existingBlank.updatedAt = Date.now()
      existingBlank.projectId = resolvedProjectId
      if (!resolvedProjectId) {
        existingBlank.pendingProjectId = undefined
        existingBlank.workspaceRoot = ''
        existingBlank.workspaceUserSet = false
        existingBlank.workspaceInheritDisabled = false
      } else if (resolvedWorkspaceRoot && !existingBlank.workspaceUserSet && !existingBlank.workspaceInheritDisabled) {
        existingBlank.workspaceRoot = resolvedWorkspaceRoot
      }
      conversations.value = [
        existingBlank,
        ...conversations.value.filter(c => c.id !== existingBlank.id)
      ]
      flushActiveComposerDraft()
      currentId.value = existingBlank.id
      loadActiveComposerDraft(existingBlank.id)
      hydratedIds.value.add(existingBlank.id)
      replacePersistedMessageIds(existingBlank.id, [])
      markMetaDirty(existingBlank.id)
      applyMessagePageState(existingBlank.id, {
        hasMoreOlder: false,
        hasMoreNewer: false,
        oldestPosition: null,
        newestPosition: null
      })
      return existingBlank
    }
    const createdAt = Date.now()
    const c: Conversation = {
      id: uid(),
      title: defaultConversationTitle(),
      createdAt,
      updatedAt: nextConversationActivityAt(createdAt),
      isPinned: false,
      messages: [],
      skillIds: [],
      toolRoundsUsed: 0,
      workspaceRoot: resolvedWorkspaceRoot,
      workspaceUserSet: false,
      workspaceInheritDisabled: false,
      leadAgentId: DEFAULT_LEAD_AGENT_ID,
      projectId: resolvedProjectId
    }
    conversations.value.unshift(c)
    sortConversationsInPlace()
    flushActiveComposerDraft()
    currentId.value = c.id
    loadActiveComposerDraft(c.id)
    hydratedIds.value.add(c.id)
    replacePersistedMessageIds(c.id, [])
    markMetaDirty(c.id)
    // 方案B：新建会话即建假分页基线。stream 消息经 persistAppend 落库写回
    // position 后，trim 直接维护 oldestPosition/hasMoreOlder；若在写回前
    // trim，fallback 会丢弃该基线并走自愈。
    applyMessagePageState(c.id, {
      hasMoreOlder: false,
      hasMoreNewer: false,
      oldestPosition: null,
      newestPosition: null
    })
    return c
  }

  function syncConversationProjectWorkspace(conv: Conversation): void {
    if (!conv.projectId || conv.workspaceUserSet || conv.workspaceInheritDisabled) return
    const project = projectById(conv.projectId)
    const workspaceRoot = project?.workspaceRoot?.trim()
    if (!workspaceRoot || conv.workspaceRoot?.trim() === workspaceRoot) return
    conv.workspaceRoot = workspaceRoot
    markMetaDirty(conv.id)
  }

  /** Open a conversation from any sidebar entry while keeping project context coherent. */
  function openConversation(
    id: string,
    options?: {
      focusMessageId?: string
      focusQueryTerm?: string
      ensureShell?: { title?: string; updatedAt?: number; messageCount?: number; projectId?: string }
    }
  ): Conversation | null {
    const conv = conversations.value.find(c => c.id === id)
    if (!conv && !options?.ensureShell) return null
    selectConversation(id, options)
    const opened = conversations.value.find(c => c.id === id) ?? null
    if (opened) {
      syncConversationProjectWorkspace(opened)
      void ensureConversationProjectLoaded(opened)
    }
    return opened
  }

  async function switchProject(projectId: string): Promise<Conversation | null> {
    const project = projects.value.find(p => p.id === projectId && !p.isArchived)
    if (!project) return null

    const loaded = conversations.value
      .filter(c => c.projectId === projectId)
      .sort((a, b) => b.updatedAt - a.updatedAt)
    if (loaded.length === 0) {
      await loadProjectConversations(projectId, null)
    }
    const latest = conversations.value
      .filter(c => c.projectId === projectId)
      .sort((a, b) => b.updatedAt - a.updatedAt)[0]
    if (latest) {
      openConversation(latest.id)
      return latest
    }
    return newConversation(projectId, project.workspaceRoot)
  }

  async function loadProjectConversations(projectId: string, cursor: ConversationCursor | null) {
    const page = await loadProjectConversationMetas(projectId, cursor, 20)
    const existing = new Set(conversations.value.map(c => c.id))
    const fresh = page.items.map(metaToConversationShell).filter(c => !existing.has(c.id))
    if (fresh.length) {
      conversations.value = [...conversations.value, ...fresh]
      sortConversationsInPlace()
    }
    return page
  }

  /**
   * Open a cron job's active isolated session in the main panel. Cron sessions
   * are excluded from the sidebar list (see AppShell's filteredConversations)
   * and from the backend meta pagination, so they are only reachable through
   * this entry. The active session id is `cron:{jobId}:{yyyymmdd}` (advanced on
   * daily rollover); prior ids' transcripts remain on disk but are not exposed
   * here. If the session shell is not yet in the store, a transient shell is
   * built from the job's label/agent fields and injected so the main panel can
   * render it; its real messages are hydrated on demand by selectConversation
   * → ensureMessagesLoaded.
   */
  function openCronConversation(
    sessionId: string,
    label: string,
    leadAgentId?: string | null
  ): void {
    if (!sessionId) {
      console.warn('[chat] openCronConversation: empty sessionId')
      return
    }
    let conv = conversations.value.find(c => c.id === sessionId)
    if (!conv) {
      conv = {
        id: sessionId,
        title: label?.trim() ? `[定时] ${label}` : '[定时] cron 会话',
        createdAt: Date.now(),
        updatedAt: Date.now(),
        messages: [],
        skillIds: [],
        toolRoundsUsed: 0,
        workspaceRoot: '',
        workspaceUserSet: false,
        workspaceInheritDisabled: false,
        leadAgentId: leadAgentId?.trim() || DEFAULT_LEAD_AGENT_ID
      }
      conversations.value.unshift(conv)
    } else if (label?.trim()) {
      // Refresh the title/agent on re-open so a stale shell picks up the
      // task's current label (e.g. after rename) instead of keeping an old one.
      conv.title = `[定时] ${label}`
      conv.leadAgentId = leadAgentId?.trim() || DEFAULT_LEAD_AGENT_ID
    }
    // Always re-hydrate from DB: cron shells are transient, hydratedIds may
    // cache an empty snapshot from before the first tick finished, and
    // selectConversation skips work when currentId is already this session.
    hydratedIds.value.delete(sessionId)
    clearPersistedMessageIds(sessionId)
    flushActiveComposerDraft()
    currentId.value = sessionId
    reconcileRunStateForConversation(sessionId)
    loadActiveComposerDraft(sessionId)
    void ensureMessagesLoaded(sessionId, { force: true })
    void refreshTaskBoard(sessionId)
    void refreshSubAgentTaskBoards(sessionId)
  }

  /**
   * Open a webhook source's dedicated session in the main panel. Webhook
   * sessions are excluded from the sidebar list and only reachable via the
   * automation panel's view-session entry.
   */
  function openWebhookConversation(sessionId: string, src: string): void {
    if (!sessionId) {
      console.warn('[chat] openWebhookConversation: empty sessionId')
      return
    }
    const label = src?.trim() || sessionId.slice('webhook:'.length)
    let conv = conversations.value.find(c => c.id === sessionId)
    if (!conv) {
      conv = {
        id: sessionId,
        title: label ? `[Webhook] ${label}` : '[Webhook] 会话',
        createdAt: Date.now(),
        updatedAt: Date.now(),
        messages: [],
        skillIds: [],
        toolRoundsUsed: 0,
        workspaceRoot: '',
        workspaceUserSet: false,
        workspaceInheritDisabled: false,
        leadAgentId: DEFAULT_LEAD_AGENT_ID
      }
      conversations.value.unshift(conv)
    } else if (label) {
      conv.title = `[Webhook] ${label}`
    }
    hydratedIds.value.delete(sessionId)
    clearPersistedMessageIds(sessionId)
    flushActiveComposerDraft()
    currentId.value = sessionId
    reconcileRunStateForConversation(sessionId)
    loadActiveComposerDraft(sessionId)
    void ensureMessagesLoaded(sessionId, { force: true })
    void refreshTaskBoard(sessionId)
    void refreshSubAgentTaskBoards(sessionId)
  }

  /**
   * Ensure a conversation shell exists in memory before select/hydrate.
   * Search can return hits outside the paginated sidebar meta list; without a
   * shell, `current` stays null and ChatView shows the empty welcome home.
   */
  function ensureConversationShell(meta: {
    id: string
    title?: string
    updatedAt?: number
    messageCount?: number
    projectId?: string
  }): Conversation {
    const id = meta.id.trim()
    const existing = conversations.value.find(c => c.id === id)
    if (existing) return existing
    const shell = metaToConversationShell({
      id,
      title: meta.title?.trim() || defaultConversationTitle(),
      createdAt: meta.updatedAt ?? Date.now(),
      updatedAt: meta.updatedAt ?? Date.now(),
      skillIds: [],
      messageCount: meta.messageCount ?? 0,
      projectId: meta.projectId
    })
    conversations.value = [shell, ...conversations.value]
    console.info(
      '[chat] injected conversation shell for out-of-page select',
      id,
      shell.title,
      'messageCount',
      shell.messageCount
    )
    return shell
  }

  function selectConversation(
    id: string,
    options?: {
      focusMessageId?: string
      focusQueryTerm?: string
      /** When opening a search hit (or other out-of-page id), pass meta to inject a shell. */
      ensureShell?: { title?: string; updatedAt?: number; messageCount?: number; projectId?: string }
    }
  ) {
    const focusMessageId = options?.focusMessageId?.trim()
    if (focusMessageId) {
      const queryTerm = options?.focusQueryTerm?.trim() || undefined
      pendingFocusMessage.value = { conversationId: id, messageId: focusMessageId, queryTerm }
      setVisibleNavMessageId(focusMessageId)
      console.info('[chat] pending focus message', id, focusMessageId)
    } else if (pendingFocusMessage.value?.conversationId === id) {
      // Re-open without a search hit must not replay the around window.
      pendingFocusMessage.value = null
      console.info('[chat] cleared stale pending focus', id)
    }
    if (!focusMessageId) {
      // Drop the previous conversation's rail marker so the fisheye does not
      // stay parked on a middle tick until the first scroll stamp.
      setVisibleNavMessageId(null)
    }
    if (options?.ensureShell || !conversations.value.some(c => c.id === id)) {
      ensureConversationShell({
        id,
        title: options?.ensureShell?.title,
        updatedAt: options?.ensureShell?.updatedAt,
        messageCount: options?.ensureShell?.messageCount,
        projectId: options?.ensureShell?.projectId
      })
    }
    const conv = conversations.value.find(c => c.id === id)
    const needsHydration = conversationNeedsMessageHydration(conv)
    // Around-window hydrate leaves hasMoreNewer. Opening without a hit must
    // replace that window with the real tail (scroll-down paging stays on the hit).
    // A live generating turn spliced onto the hole can poison hasMoreNewer; still
    // reload the tail so the user can reach the running turn.
    const pageState = messagePageState(id)
    const needsTailReload =
      !focusMessageId
      && conversationNeedsTailReload(
        Boolean(pageState?.hasMoreNewer),
        conv?.messages ?? [],
        pageState?.newestPosition
      )
    if (currentId.value === id && !needsHydration) {
      touchConversation(id)
      clearConversationAwaitingView(id)
      if (focusMessageId && !(conv?.messages.some(m => m.id === focusMessageId))) {
        queueMicrotask(() => {
          if (currentId.value !== id) return
          void ensureMessagesAround(id, focusMessageId)
        })
      } else if (needsTailReload) {
        queueMicrotask(() => {
          if (currentId.value !== id) return
          void ensureMessagesLoaded(id, { force: true })
        })
      }
      return
    }
    // Persist the previous composer draft before switching selection.
    flushActiveComposerDraft()
    // Commit selection first so the sidebar can paint is-active before heavy UI work.
    currentId.value = id
    clearConversationAwaitingView(id)
    touchConversation(id)

    const selectedId = id
    const focusIdForHydrate = focusMessageId
    const reloadTail = needsTailReload
    // Defer transcript hydrate / draft load / boards so they do not block the highlight frame.
    // First paint uses the default turn page (not force/full transcript).
    queueMicrotask(() => {
      if (currentId.value !== selectedId) return
      if (focusIdForHydrate) {
        void ensureMessagesAround(selectedId, focusIdForHydrate)
      } else if (reloadTail) {
        void ensureMessagesLoaded(selectedId, { force: true })
      } else {
        void ensureMessagesLoaded(selectedId)
      }
      reconcileRunStateForConversation(selectedId)
      loadActiveComposerDraft(selectedId)
    })
    requestAnimationFrame(() => {
      if (currentId.value !== selectedId) return
      evictIdleConversations()
      void refreshTaskBoard(selectedId)
      void refreshSubAgentTaskBoards(selectedId)
    })
  }

  function renameConversation(id: string, newTitle: string): void {
    const conv = conversations.value.find(c => c.id === id)
    if (!conv) return
    const trimmed = newTitle.trim()
    if (!trimmed || trimmed === conv.title) return
    conv.title = trimmed
    conv.updatedAt = Date.now()
    sortConversationsInPlace()
    markMetaDirty(id)
  }

  function toggleConversationPin(id: string): void {
    const conv = conversations.value.find(c => c.id === id)
    if (!conv) {
      console.warn('[chat] toggleConversationPin: conversation not found', id)
      return
    }
    conv.isPinned = !conv.isPinned
    sortConversationsInPlace()
    markMetaDirty(id)
    console.info('[chat] toggleConversationPin', id, conv.isPinned)
  }

  async function deleteConversation(id: string) {
    const conv = conversations.value.find(c => c.id === id)
    if (conv) {
      for (const m of conv.messages) {
        desktopNotice.clearSchedule(m.id)
      }
    }
    const i = conversations.value.findIndex(c => c.id === id)
    if (i >= 0) conversations.value.splice(i, 1)
    hydratedIds.value.delete(id)
    clearConversationAwaitingView(id)
    clearPersistedMessageIds(id)
    pageWindowEpoch.delete(id)
    olderLoadPromises.delete(id)
    newerLoadPromises.delete(id)
    const nextPages = { ...messagePageByConv.value }
    delete nextPages[id]
    messagePageByConv.value = nextPages
    clearOutboundQueue(id)
    const nextRuns = { ...runByConversation.value }
    delete nextRuns[id]
    runByConversation.value = nextRuns
    clearOutboundQueue(id)
    clearRunState(id)
    messageViewedAtByConv.delete(id)
    scopedStore.clearConversation(id)
    taskBoardMgr.clearConversation(id)
    // Explicitly delete the row + its messages + sandbox. persistMeta() is a
    // pure upsert now (paginated subset), so it can no longer delete for us.
    await deleteConversationApi(id).catch(err =>
      console.error('[chat] deleteConversation api failed', id, err)
    )
    clearLastConversationId(id)
    if (currentId.value === id) {
      clearComposerDraft(id)
      currentId.value = conversations.value[0]?.id || null
      if (!currentId.value) newConversation()
      else {
        loadActiveComposerDraft(currentId.value)
        void ensureMessagesLoaded(currentId.value)
      }
    } else {
      clearComposerDraft(id)
    }
    // After currentId watch may have re-saved expand UI for this id — drop it.
    clearTurnExpandUiState(id)
    // The deleted row is removed via deleteConversationApi above; remaining
    // conversations are unchanged. Only flush any other pending dirty metas.
    void flushPersistMeta()
  }

  function mergeScopedMessagesIntoConv(
    conv: Conversation,
    scoped: ChatMessage[],
    lookup: { anchorMessageId: string; traceId: string; agentInstanceId?: string }
  ) {
    if (!scoped.length) return
    scopedStore.assignLoaded(conv.id, lookup, scoped)
    finalizeStuckScopedAskUserIfIdle(conv)
  }

  async function ensureScopedMessagesForTrace(
    anchorMessageId: string,
    traceId: string,
    agentInstanceId?: string
  ): Promise<void> {
    const conv = current.value
    const convId = currentId.value?.trim()
    if (!conv || !convId) return
    const lookup = { anchorMessageId, traceId, agentInstanceId }
    const existing = scopedStore.getTranscript(convId, lookup)
    if (existing?.loadState === 'streaming') return
    if (scopedStore.hasLoadedRows(convId, lookup)) return
    try {
      const rows = await loadScopedSubMessagesForTrace(convId, {
        anchorMessageId: lookup.anchorMessageId.trim(),
        traceId: lookup.traceId.trim(),
        agentInstanceId
      })
      mergeScopedMessagesIntoConv(conv, pageMessagesForMemory(rows), lookup)
      addPersistedMessageIds(convId, persistedCandidateMessageIds(rows))
    } catch (err) {
      console.warn('[chat] ensureScopedMessagesForTrace failed', convId, traceId, err)
    }
  }

  function rebuildScopedTraceCache(convId: string, messages: readonly ChatMessage[]) {
    scopedStore.ingestRows(convId.trim(), messages)
  }

  function notifyScopedStreamWrite(
    conv: Conversation,
    anchorMsg: ChatMessage,
    target: ChatMessage | null,
    traceId?: string,
    append?: { textDelta?: number; payloadDelta?: number; shapeChanged?: boolean }
  ) {
    if (target && isScopedSubMessage(target)) {
      if (append && !append.shapeChanged) {
        scopedStore.touchTextDelta(conv.id, target.id, append.textDelta ?? 0, {
          payloadDelta: append.payloadDelta
        })
        return
      }
      scopedStore.touchRow(conv.id, target.id)
      return
    }
    const tid = traceId?.trim()
    if (!tid) return
    const trace = anchorMsg.agentTrace?.find(t => t.id === tid || t.agentInstanceId === tid)
    scopedStore.touchLookup(
      conv.id,
      {
        agentInstanceId: trace?.agentInstanceId,
        anchorMessageId: anchorMsg.id,
        traceId: tid
      },
      trace?.session
    )
  }

  function scopedMessagesForTraceCached(
    anchorMessageId: string,
    traceId: string,
    agentInstanceId?: string
  ): ChatMessage[] {
    const conv = current.value
    if (!conv) return []
    const instance = agentInstanceId?.trim()
    if (instance) void scopedStore.getLiveSignal(conv.id, instance)
    void scopedStore.getLiveSignal(conv.id, traceId)
    // Return a copy: getRows() returns the same array reference, and Vue 3.4+
    // computed stability (Object.is) would skip downstream re-evaluation even
    // when the live signal bumped.
    return scopedStore.getRows(conv.id, { anchorMessageId, traceId, agentInstanceId }).slice()
  }

  function getSubAgentLiveSignal(traceId: string): string {
    return scopedStore.getLiveSignal(currentId.value, traceId)
  }

  function findMessage(
    messageId: string,
    preferConversationId?: string
  ): { conv: Conversation; msg: ChatMessage } | null {
    const prefer = preferConversationId?.trim() || currentId.value?.trim()
    if (prefer) {
      const conv = conversations.value.find(c => c.id === prefer)
      if (conv) {
        const msg = conv.messages.find(m => m.id === messageId)
          ?? scopedStore.findRow(conv.id, messageId)
        if (msg) return { conv, msg }
      }
    }
    for (const conv of conversations.value) {
      if (!isConversationGenerating(conv.id)) continue
      const msg = conv.messages.find(m => m.id === messageId)
        ?? scopedStore.findRow(conv.id, messageId)
      if (msg) return { conv, msg }
    }
    for (const conv of conversations.value) {
      const msg = conv.messages.find(m => m.id === messageId)
        ?? scopedStore.findRow(conv.id, messageId)
      if (msg) return { conv, msg }
    }
    const anywhere = scopedStore.findRowInAny(messageId)
    if (anywhere) {
      const conv = conversations.value.find(c => c.id === anywhere.convId)
      if (conv) return { conv, msg: anywhere.row }
    }
    return null
  }

  function resolveToolCall(
    messageId: string,
    toolCallId: string,
    traceId?: string,
    scopedMessageId?: string
  ): ToolCall | null {
    const r = findMessage(messageId)
    if (!r) return null
    const scopedTarget = resolveStreamWriteMessage(r.conv, r.msg, traceId, scopedMessageId)
    if (scopedTarget) {
      return scopedTarget.toolCalls?.find(t => t.id === toolCallId) ?? null
    }
    if (traceId?.trim()) {
      const trace = ensureSubTrace(r.msg, traceId.trim())
      const scoped = scopedStore.getRows(r.conv.id, {
        anchorMessageId: r.msg.id,
        traceId: traceId.trim(),
        agentInstanceId: trace.agentInstanceId
      })
      for (let i = scoped.length - 1; i >= 0; i--) {
        const tc = scoped[i].toolCalls?.find(t => t.id === toolCallId)
        if (tc) return tc
      }
      return trace.session?.toolCalls?.find(t => t.id === toolCallId) ?? null
    }
    return r.msg.toolCalls?.find(t => t.id === toolCallId) ?? null
  }

  const terminalLive = createTerminalLiveManager({
    popup: terminalLivePopup,
    viewReadyToolCallId: terminalLiveViewReadyToolCallId,
    resolveToolCall
  })

  function applyReasoningDeltaBatch(
    messageId: string,
    traceId: string | undefined,
    scopedMessageId: string | undefined,
    text: string
  ) {
    const r = findMessage(messageId)
    if (!r) return
    const target = resolveStreamWriteMessage(r.conv, r.msg, traceId, scopedMessageId)
    if (target) {
      target.reasoning = (target.reasoning || '') + text
      // Late flush after Done must not revive executing UI.
      let shapeChanged = false
      if (target.status !== 'cancelled' && target.status !== 'error' && target.status !== 'done') {
        if (target.status !== 'streaming' || target.contentStreaming !== true) shapeChanged = true
        target.contentStreaming = true
        target.status = 'streaming'
      }
      if (isScopedSubMessage(target)) {
        // Per-**token** path: must stay O(1) — this call site is what used to rebuild
        // ~32.7 KB of scoped signatures per chunk (97.3 µs; see `computeScopedSignals`).
        // The only shape field a text append can carry is the streaming-flag flip, which
        // happens once per row. Guard: `conversationScoped/store.test.ts` →
        // `a text delta moves only the live length, never structure`.
        scopedStore.touchTextDelta(r.conv.id, target.id, text.length, { shapeChanged })
      }
      return
    }
    if (traceId?.trim()) {
      const trace = ensureSubTrace(r.msg, traceId.trim())
      const session = trace.session
      if (session) {
        session.reasoning = (session.reasoning || '') + text
        if (r.msg.status !== 'done' && r.msg.status !== 'cancelled' && r.msg.status !== 'error') {
          session.contentStreaming = true
        }
      }
      const live = findLiveScopedAssistant(r.conv, {
        agentInstanceId: trace.agentInstanceId,
        anchorMessageId: r.msg.id,
        traceId: traceId.trim()
      })
      if (live) {
        live.reasoning = (live.reasoning || '') + text
        if (live.status !== 'cancelled' && live.status !== 'error' && live.status !== 'done') {
          live.contentStreaming = true
          live.status = 'streaming'
        }
        scopedStore.touchRow(r.conv.id, live.id, session)
        return
      }
      if (session) {
        scopedStore.touchLookup(
          r.conv.id,
          {
            agentInstanceId: trace.agentInstanceId,
            anchorMessageId: r.msg.id,
            traceId: traceId.trim()
          },
          session
        )
      }
      return
    }
    r.msg.reasoning = (r.msg.reasoning || '') + text
    if (r.msg.status !== 'cancelled' && r.msg.status !== 'error' && r.msg.status !== 'done') {
      r.msg.status = 'streaming'
      r.msg.contentStreaming = true
    }
  }

  function applyContentDeltaBatch(
    messageId: string,
    _traceId: string | undefined,
    _scopedMessageId: string | undefined,
    text: string
  ) {
    const r = findMessage(messageId)
    if (!r) return
    r.msg.content += text
    // Keep text if a buffered delta lands after Done; do not flip back to streaming.
    if (r.msg.status !== 'cancelled' && r.msg.status !== 'error' && r.msg.status !== 'done') {
      if (r.msg.status !== 'streaming' || r.msg.contentStreaming !== true) {
        r.msg.status = 'streaming'
        r.msg.contentStreaming = true
      }
    }
  }

  function applyAssistantJsonPartialBatch(
    messageId: string,
    traceId: string | undefined,
    scopedMessageId: string | undefined,
    patch: AssistantJsonPartialPatch
  ) {
    applyAssistantJsonPartialEvent(
      streamHandlerContext(),
      messageId,
      traceId,
      scopedMessageId,
      patch
    )
  }

  setContentDeltaApplyHandler(applyContentDeltaBatch)
  setReasoningDeltaApplyHandler(applyReasoningDeltaBatch)
  setAssistantJsonPartialApplyHandler(applyAssistantJsonPartialBatch)
  // The `content` channel's event carries no identity, so its lane is decided by this
  // O(1) lookup into the scoped store's global row index. Default-false on the store
  // side too: an unknown id is a lead row and keeps the fast lane.
  setScopedMessageIdPredicate(scopedStore.isScopedMessageId)

  function applyToolArgsDeltaBatch(
    messageId: string,
    toolCallId: string,
    traceId: string | undefined,
    scopedMessageId: string | undefined,
    text: string
  ) {
    const r = findMessage(messageId)
    if (!r) return
    const target = resolveStreamWriteMessage(r.conv, r.msg, traceId, scopedMessageId)
    if (target) {
      const tc = target.toolCalls?.find(t => t.id === toolCallId)
      if (tc) tc.arguments += text
      if (isScopedSubMessage(target)) {
        // Per-**token** path: a tool-call payload append only moves `live`'s payload
        // accumulator — `structure` and `askUser` stay put — so it takes the O(1) lane
        // instead of rescanning every row of the spawn.
        scopedStore.touchTextDelta(r.conv.id, target.id, 0, { payloadDelta: text.length })
      }
      return
    }
    if (traceId?.trim()) {
      const trace = ensureSubTrace(r.msg, traceId.trim())
      const tc = trace.session?.toolCalls?.find(t => t.id === toolCallId)
      if (tc) tc.arguments += text
      scopedStore.touchLookup(
        r.conv.id,
        {
          agentInstanceId: trace.agentInstanceId,
          anchorMessageId: r.msg.id,
          traceId: traceId.trim()
        },
        trace.session
      )
      return
    }
    const tc = r.msg.toolCalls?.find(t => t.id === toolCallId)
    if (tc) tc.arguments += text
  }

  function applyToolOutputDeltaBatch(
    messageId: string,
    toolCallId: string,
    traceId: string | undefined,
    scopedMessageId: string | undefined,
    text: string
  ) {
    const r = findMessage(messageId)
    if (!r) return
    const target = resolveStreamWriteMessage(r.conv, r.msg, traceId, scopedMessageId)
    if (target) {
      const tc = target.toolCalls?.find(t => t.id === toolCallId)
      if (tc) appendCappedTerminalOutput(tc, toolCallId, text)
      if (isScopedSubMessage(target)) {
        // Same O(1) lane as tool arguments: `result` feeds `live`'s payload
        // accumulator only, never `structure` / `askUser`.
        scopedStore.touchTextDelta(r.conv.id, target.id, 0, { payloadDelta: text.length })
      }
      return
    }
    if (traceId?.trim()) {
      const trace = ensureSubTrace(r.msg, traceId.trim())
      const tc = trace.session?.toolCalls?.find(t => t.id === toolCallId)
      if (tc) appendCappedTerminalOutput(tc, toolCallId, text)
      scopedStore.touchLookup(
        r.conv.id,
        {
          agentInstanceId: trace.agentInstanceId,
          anchorMessageId: r.msg.id,
          traceId: traceId.trim()
        },
        trace.session
      )
      return
    }
    const tc = r.msg.toolCalls?.find(t => t.id === toolCallId)
    if (tc) appendCappedTerminalOutput(tc, toolCallId, text)
  }

  function applyWebSearchOutputDeltaBatch(
    messageId: string,
    toolCallId: string,
    traceId: string | undefined,
    scopedMessageId: string | undefined,
    text: string
  ) {
    const r = findMessage(messageId)
    if (!r) return
    const target = resolveStreamWriteMessage(r.conv, r.msg, traceId, scopedMessageId)
    if (target) {
      const tc = target.toolCalls?.find(t => t.id === toolCallId)
      if (tc) tc.webSearchOutput = (tc.webSearchOutput || '') + text
      // `webSearchOutput` appears in **no** published signature (`live` / `askUser` /
      // `structure` all ignore it), so the scan this used to run rebuilt ~32.7 KB of
      // strings per chunk and published a fingerprint that had not moved — `publishLive`
      // then early-returned. Skipping it is byte-for-byte equivalent, and the web-search
      // card re-renders off the row object itself.
      if (!isScopedSubMessage(target)) notifyScopedStreamWrite(r.conv, r.msg, target, traceId)
      return
    }
    if (traceId?.trim()) {
      const trace = ensureSubTrace(r.msg, traceId.trim())
      const tc = trace.session?.toolCalls?.find(t => t.id === toolCallId)
      if (tc) tc.webSearchOutput = (tc.webSearchOutput || '') + text
      notifyScopedStreamWrite(r.conv, r.msg, null, traceId.trim())
      return
    }
    const tc = r.msg.toolCalls?.find(t => t.id === toolCallId)
    if (tc) tc.webSearchOutput = (tc.webSearchOutput || '') + text
  }

  setToolArgsDeltaApplyHandler(applyToolArgsDeltaBatch)
  setToolOutputDeltaApplyHandler(applyToolOutputDeltaBatch)
  setWebSearchOutputDeltaApplyHandler(applyWebSearchOutputDeltaBatch)

  function scheduleDesktopNoticeRemoval(conversationId: string, messageId: string) {
    desktopNotice.scheduleRemoval(conversationId, messageId)
  }

  function handleEvent(e: StreamEvent) {
    try {
      handleEventInner(e)
    } catch (err) {
      console.error('[chat stream] handleEvent failed', err, e)
    }
  }

  const {
    applyTaskBoardDocument,
    applyTaskBoardDocumentDebounced,
    refreshTaskBoard,
    activeParentBoardDocument,
    activeParentBoardBinding,
    compactTaskBoardDocument,
    parentBoardsBoundToMessage,
    childBoardBindingForTrace,
    taskBoardForConversation,
    childBoardsForParent
  } = taskBoardMgr

  function emptyComposerDraft(): ComposerDraft {
    return { text: '', attachments: [] }
  }

  function getComposerDraft(conversationId: string | null): ComposerDraft {
    if (!conversationId) return emptyComposerDraft()
    return composerDraftByConvId.value[conversationId] ?? emptyComposerDraft()
  }

  function setComposerDraft(conversationId: string | null, draft: ComposerDraft) {
    if (!conversationId) return
    const next = { ...composerDraftByConvId.value }
    const isEmpty = !draft.text && draft.attachments.length === 0
    if (isEmpty) delete next[conversationId]
    else {
      next[conversationId] = {
        text: draft.text,
        attachments: draft.attachments.map(a => ({ ...a }))
      }
    }
    composerDraftByConvId.value = next
  }

  function clearComposerDraft(conversationId: string | null) {
    if (!conversationId) return
    const draft = composerDraftByConvId.value[conversationId]
    if (draft) {
      for (const att of draft.attachments) {
        releaseComposerAttachment(att.id)
      }
    }
    const next = { ...composerDraftByConvId.value }
    delete next[conversationId]
    composerDraftByConvId.value = next
  }

  function clearActiveComposer() {
    composerDraftHydrating.value = true
    composerText.value = ''
    // Web video stream previews are blob URLs; release them once the draft is gone.
    for (const att of composerAttachments.value) {
      if (att.previewUrl?.startsWith('blob:')) URL.revokeObjectURL(att.previewUrl)
    }
    composerAttachments.value = []
    if (currentId.value) {
      const next = { ...composerDraftByConvId.value }
      delete next[currentId.value]
      composerDraftByConvId.value = next
    }
    nextTick(() => {
      composerDraftHydrating.value = false
    })
  }

  function flushActiveComposerDraft() {
    if (composerDraftTimer != null) {
      window.clearTimeout(composerDraftTimer)
      composerDraftTimer = null
    }
    const id = currentId.value
    if (!id) return
    // Dev-only render-perf marker: the draft write is the tail of a keystroke, so
    // a frame gap it causes must be blamed on it instead of reading `@ idle`. The
    // guard is one boolean read while the HUD is off; the write itself is untouched.
    const perf = renderPerfEnabled()
    const startedAt = perf ? performance.now() : 0
    if (perf) beginPerfActivity(PERF_ACTIVITY_COMPOSER_DRAFT_FLUSH)
    try {
      setComposerDraft(id, {
        text: composerText.value,
        attachments: composerAttachments.value.map(a => ({ ...a }))
      })
    } finally {
      if (perf) {
        endPerfActivity(PERF_ACTIVITY_COMPOSER_DRAFT_FLUSH)
        record(PERF_MS_COMPOSER_DRAFT_FLUSH, performance.now() - startedAt)
      }
    }
  }

  function scheduleComposerDraftFlush() {
    if (composerDraftHydrating.value) return
    if (composerDraftTimer != null) window.clearTimeout(composerDraftTimer)
    composerDraftTimer = window.setTimeout(() => {
      composerDraftTimer = null
      flushActiveComposerDraft()
    }, 200)
  }

  function loadActiveComposerDraft(conversationId: string | null) {
    composerDraftHydrating.value = true
    const draft = getComposerDraft(conversationId)
    composerText.value = draft.text
    composerAttachments.value = hydrateComposerAttachments(draft.attachments)
    nextTick(() => {
      composerDraftHydrating.value = false
    })
  }

  watch(currentId, (id, previousId) => {
    if (id !== previousId) {
      flushStreamDeltaBuffers()
      visibleNavMessageId.value = null
    }
    if (id) {
      clearConversationAwaitingView(id)
      writeLastConversationId(id)
    }
  }, { flush: 'sync' })

  watch(composerText, () => {
    scheduleComposerDraftFlush()
  })

  watch(composerAttachments, () => {
    scheduleComposerDraftFlush()
  }, { deep: true })

  function consumeComposerPrefill(): string | null {
    const v = composerPrefill.value
    composerPrefill.value = null
    return v
  }

  function showUiToast(message: string, level: 'success' | 'warning' | 'error') {
    uiToast.value = { message, level }
    if (uiToastTimer != null) window.clearTimeout(uiToastTimer)
    uiToastTimer = window.setTimeout(() => {
      uiToast.value = null
      uiToastTimer = null
    }, 4500)
  }

  /** 该会话是否已有 interruptAt 之后新开的回合接管（插队 / 停止后新回合已开跑）。 */
  function turnStartedAfterInterrupt(conversationId: string, interruptAt: number): boolean {
    const active = peekActiveTurn(conversationId.trim())
    return !!active && active.startedAt >= interruptAt
  }

  function isStaleStreamAfterInterrupt(conversationId: string): boolean {
    const key = conversationId.trim()
    if (!key) return false
    const interruptAt = pendingInterruptDoneAt.get(key)
    if (interruptAt == null) return false
    // 新回合已经开起来 → 晚到的 Error/Done 来自被打断的那次运行。
    return turnStartedAfterInterrupt(key, interruptAt)
  }

  function consumeStaleDoneAfterInterrupt(conversationId: string, startedAtMs?: number): boolean {
    const key = conversationId.trim()
    if (!key) return false
    const interruptAt = pendingInterruptDoneAt.get(key)
    if (interruptAt == null) return false
    if (startedAtMs != null) {
      // 事件自带运行开始时刻：早于打断时刻即属于被打断的那次运行，判残留并消费 watch。
      if (startedAtMs < interruptAt) {
        pendingInterruptDoneAt.delete(key)
        return true
      }
      // 晚于打断时刻属于新回合，不能吞掉，watch 留给被打断那次（或等 3s 过期）。
      return false
    }
    // 后端未给 startedAtMs 时的退化路径：按「新回合是否已开」判定并只消费一次 watch。
    const stale = turnStartedAfterInterrupt(key, interruptAt)
    pendingInterruptDoneAt.delete(key)
    return stale
  }

  function streamHandlerContext(): StreamHandlerContext {
    return {
      conversations,
      currentId,
      computerMonitorPickRequest,
      terminalInputRequest,
      ensureImConversation,
      ensureCronStreamConversation,
      findMessage,
      persistMeta,
      markMetaDirty,
      persistAppend,
      pruneStaleErrorMessages,
      setRunError,
      rawContentCaptureEnabled: () => useSettingsStore().settings.rawContentViewEnabled === true,
      showUiToast,
      patchRunState,
      clearRunState,
      clearAllRunStates,
      isConversationGenerating,
      setBackgroundJobCount,
      hasBackgroundJobs,
      reconcileBackgroundHostsWhenOccupancyEmpty,
      hasInFlightToolCalls,
      applyTaskBoardDocument,
      applyTaskBoardDocumentDebounced,
      refreshTaskBoard,
      handleTerminalToolCallStatus: terminalLive.handleToolCallStatus,
      syncTerminalLivePopupOutput: terminalLive.syncPopupOutput,
      dismissTerminalLivePopup: () => terminalLive.dismiss(),
      clearTerminalInputRequest,
      scheduleDesktopNoticeRemoval,
      applySessionAgentToConversation,
      loadActiveComposerDraft,
      refreshConversationMessages: (conversationId: string) => {
        void ensureMessagesLoaded(conversationId, { force: true })
      },
      consumeStaleDoneAfterInterrupt,
      isStaleStreamAfterInterrupt,
      markConversationAwaitingView,
      markUserMessageViewed,
      notifyScopedStreamWrite,
      rebuildScopedTraceCache,
      retainDurableMessage,
      slimDurableToolCall,
      slimFinishedTraceSession
    }
  }

  function handleEventInner(e: StreamEvent) {
    dispatchStreamEvent(streamHandlerContext(), e)
  }

  async function bindProjectForFirstSend(conv: Conversation): Promise<boolean> {
    if (conv.messages.length > 0) return true

    const previous = {
      projectId: conv.projectId,
      pendingProjectId: conv.pendingProjectId,
      workspaceRoot: conv.workspaceRoot,
      workspaceUserSet: conv.workspaceUserSet,
      workspaceInheritDisabled: conv.workspaceInheritDisabled
    }
    const pendingProject = conv.pendingProjectId
      ? projects.value.find(project => project.id === conv.pendingProjectId && !project.isArchived)
      : undefined
    // A user-selected raw directory is already represented by workspaceUserSet;
    // only a truly unselected conversation inherits the default project.
    const defaultProject = !conv.projectId && !pendingProject && !conv.workspaceUserSet
      ? projects.value.find(project => project.isDefault && !project.isArchived)
      : undefined
    const resolvedProject = pendingProject ?? defaultProject

    if (resolvedProject) {
      conv.projectId = resolvedProject.id
      conv.workspaceRoot = resolvedProject.workspaceRoot
      conv.workspaceUserSet = false
      conv.workspaceInheritDisabled = false
    }
    conv.pendingProjectId = undefined
    markMetaDirty(conv.id)

    try {
      // Project/workspace ownership must reach persistence before any user row
      // can be appended or dispatched to terminal/tool execution.
      await flushPersistMeta(true)
      return true
    } catch (e) {
      Object.assign(conv, previous)
      markMetaDirty(conv.id)
      console.error('[chat] first-send project binding failed', e)
      showUiToast(t('chat.projectBindFailed'), 'error')
      return false
    }
  }

  async function sendUserMessage(content: string, attachments: ComposerAttachment[] = []) {
    if (!current.value) newConversation()
    const conv = current.value!
    const hasAttachments = attachments.length > 0
    if ((!content.trim() && !hasAttachments)) return
    // User gesture: unlock Web Audio so Done-time chime is not blocked by WKWebView.
    primeTaskCompleteAudio()
    if (conversationNeedsMessageHydration(conv)) {
      const hydrated = await ensureMessagesLoaded(conv.id)
      if (!hydrated) {
        console.error('[chat] send blocked because message hydration failed', conv.id)
        showUiToast(t('chat.historyLoadFailed'), 'error')
        return
      }
    }
    const platformAuth = usePlatformAuthStore()
    try {
      await platformAuth.requireSession({ onTransient: 'error' })
    } catch (e) {
      console.error('[chat] platform session required failed', e)
      conv.messages.push({
        id: uid(),
        role: 'assistant',
        content: '',
        status: 'error',
        createdAt: Date.now(),
        errorMessage: e instanceof Error ? e.message : platformAuth.loginHint()
      })
      return
    }
    if (platformAuth.tokenQuotaExhausted) {
      platformAuth.markTokenQuotaExhausted()
      conv.messages.push({
        id: uid(),
        role: 'assistant',
        content: '',
        status: 'error',
        createdAt: Date.now(),
        errorMessage: t('chat.balanceExhausted')
      })
      return
    }
    if (!await bindProjectForFirstSend(conv)) return
    const wireAttachments = []
    for (const a of attachments) {
      const isOssVideo = a.kind === 'video' && !!a.remoteUrl?.trim()
      const contentBase64 = isOssVideo ? undefined : getComposerAttachmentContentBase64(a) ?? undefined
      // data: preview URLs are UI-only (base64 in memory + disk); keep http(s) only.
      // Bubble previews fall back to the lazy previewChatMedia path via storageRelPath.
      const previewRaw = getComposerAttachmentDataUrl(a) ?? a.previewUrl
      const previewUrl = isPersistableAttachmentPreviewUrl(previewRaw)
        ? previewRaw!.trim()
        : undefined
      let storageRelPath = a.storageRelPath?.trim() || undefined
      // Composer should already persist on add; keep a last-chance save for older drafts.
      if (!isOssVideo && !storageRelPath) {
        try {
          const sourcePath = a.localSourcePath?.trim()
          if (sourcePath && isTauriRuntime()) {
            storageRelPath = await withRetries(async () =>
              await saveChatAttachment({
                conversationId: conv.id,
                attachmentId: a.id,
                fileName: a.fileName,
                sourcePath
              })
            )
          } else if (contentBase64) {
            storageRelPath = await withRetries(async () =>
              await saveChatAttachment({
                conversationId: conv.id,
                attachmentId: a.id,
                contentBase64,
                fileName: a.fileName
              })
            )
          } else {
            throw new Error(t('chat.attachmentNotReady', { name: a.fileName }))
          }
        } catch (e) {
          console.warn('[chat] saveChatAttachment failed', e)
          const errText = e instanceof Error ? e.message : String(e)
          conv.messages.push({
            id: uid(),
            role: 'assistant',
            content: '',
            status: 'error',
            createdAt: Date.now(),
            errorMessage: errText
          })
          return
        }
      }
      const { previewUrl: _p, contentBase64: _c, uploadState: _u, uploadProgress: _up, uploadError: _ue, localSourcePath: _lp, ...rest } = a
      wireAttachments.push({
        ...rest,
        ...(!storageRelPath && contentBase64 ? { contentBase64 } : {}),
        ...(previewUrl ? { previewUrl } : {}),
        ...(storageRelPath ? { storageRelPath } : {}),
        ...(a.remoteUrl ? { remoteUrl: a.remoteUrl } : {}),
        ...(a.ossObjectKey ? { ossObjectKey: a.ossObjectKey } : {})
      })
    }
    const userMsg: ChatMessage = {
      id: uid(), role: 'user', content,
      status: 'done', createdAt: Date.now(),
      ...(wireAttachments.length ? { attachments: wireAttachments } : {})
    }

    if (isConversationGenerating(conv.id)) {
      enqueueOutbound(conv.id, {
        id: userMsg.id,
        content,
        createdAt: userMsg.createdAt,
        ...(wireAttachments.length ? { attachments: wireAttachments } : {})
      })
      for (const att of attachments) {
        releaseComposerAttachment(att.id)
      }
      showUiToast(t('chat.queuedPending', { count: outboundQueueCount(conv.id) }), 'success')
      return
    }

    if (messagePageState(conv.id)?.hasMoreNewer === true) {
      console.info('[chat] send: force tail before append', conv.id)
      const tailed = await ensureMessagesLoaded(conv.id, { force: true })
      if (!tailed) {
        console.error('[chat] send blocked because force tail failed', conv.id)
        showUiToast(t('chat.historyLoadFailed'), 'error')
        return
      }
    }

    conv.messages.push(userMsg)
    markUserMessageViewed(conv.id, userMsg.id, userMsg.createdAt)
    maybeUpdateConversationTitle(conv)
    for (const att of attachments) {
      releaseComposerAttachment(att.id)
    }
    conv.updatedAt = Date.now()

    await dispatchChatTurn(conv)
  }

  /**
   * Replay the user turn a failed assistant row belongs to: same text, same
   * attachment references (no re-upload, no new attachment entities).
   *
   * Returns `false` — without sending anything — when the turn is already
   * running, when the failed row has no user turn in front of it, or when that
   * user turn carries neither text nor attachments.
   */
  async function retryFailedTurn(failedMessageId: string): Promise<boolean> {
    const conv = current.value
    if (!conv) return false
    if (isConversationGenerating(conv.id)) return false
    const payload = chatRetryPayload(conv.messages, failedMessageId)
    if (!payload) return false
    await sendUserMessage(payload.content, payload.attachments)
    return true
  }

  /**
   * Replay a turn by its user anchor. The run-state error strip knows exactly
   * which turn failed, so it does not need the transcript scan that
   * [`retryFailedTurn`] performs for a failed assistant row.
   */
  async function retryUserTurn(userMessageId: string): Promise<boolean> {
    const conv = current.value
    if (!conv) return false
    if (isConversationGenerating(conv.id)) return false
    const source = conv.messages.find(m => m.id === userMessageId && m.role === 'user')
    if (!source) return false
    const attachments = source.attachments ?? []
    const content = source.content ?? ''
    if (!content.trim() && attachments.length === 0) return false
    await sendUserMessage(content, [...attachments])
    return true
  }

  async function stop() {
    if (!current.value) return
    await interruptActiveTurn(current.value.id, {
      cancelBackgroundJobs: true,
      drainQueue: true,
    })
  }

  /** End wait / sync turn only; background jobs keep running. */
  async function endWaitKeepBackground() {
    if (!current.value) return
    await interruptActiveTurn(current.value.id, {
      cancelBackgroundJobs: false,
      drainQueue: false,
    })
  }

  async function abortTerminalOnly(toolCallId?: string) {
    if (!current.value) return
    await abortTerminalCommand(current.value.id, toolCallId).catch(e => console.error(e))
  }

  async function cancelBackgroundJob(jobId: string) {
    if (!current.value) return
    const id = jobId.trim()
    if (!id) return
    try {
      await cancelBackgroundJobs(current.value.id, [id])
    } catch (e) {
      console.error('[chat] cancelBackgroundJobs failed', e)
      showUiToast(t('chat.endTaskFailed'), 'error')
    }
  }

  async function approve(toolCall: ToolCall, approved: boolean) {
    if (!current.value) return
    await approveToolCall(current.value.id, toolCall.id, approved)
      .catch(e => console.error(e))
  }

  function setConversationAgent(leadAgentId: string) {
    const conv = current.value ?? newConversation()
    applySessionAgentToConversation(conv, leadAgentId)
    markMetaDirty(conv.id)
  }

  function setConversationPerformanceMode(mode: PerformanceMode) {
    const conv = current.value ?? newConversation()
    applySessionPerformanceModeToConversation(conv, mode)
    markMetaDirty(conv.id)
  }

  function clearPlatformLoginErrorMessages() {
    const conv = current.value
    if (!conv) return
    const before = conv.messages.length
    conv.messages = conv.messages.filter(m => !isPlatformLoginErrorMessage(m))
    if (conv.messages.length !== before) {
      conv.updatedAt = Date.now()
    }
  }

  function setConversationProject(projectId: string): boolean {
    const conv = current.value ?? newConversation()
    if (!conv || conv.projectId || conv.messages.length > 0) return false
    const project = projects.value.find(p => p.id === projectId && !p.isArchived)
    if (!project) return false
    conv.pendingProjectId = project.id
    conv.workspaceRoot = project.workspaceRoot
    conv.workspaceUserSet = false
    conv.workspaceInheritDisabled = false
    return true
  }

  function setConversationWorkspace(root: string) {
    if (!current.value) newConversation()
    if (!current.value) return
    if (current.value.projectId || current.value.messages.length > 0) return
    const trimmed = root.trim()
    current.value.pendingProjectId = undefined
    current.value.workspaceRoot = trimmed
    if (trimmed.length > 0) {
      current.value.workspaceUserSet = true
      current.value.workspaceInheritDisabled = false
    } else {
      current.value.workspaceUserSet = false
      current.value.workspaceInheritDisabled = true
    }
    markMetaDirty(current.value.id)
  }

  /**
   * Linked-worktree descriptions by conversation id. Not persisted: `inspectWorktree`
   * re-reads the truth from git, so a stale entry can only be cosmetic.
   */
  const worktreeInfoById = ref<Record<string, WorktreeInfo | null>>({})

  function worktreeInfoForConversation(conversationId: string | null | undefined): WorktreeInfo | null {
    if (!conversationId) return null
    return worktreeInfoById.value[conversationId] ?? null
  }

  /** Ask git whether this conversation's workspace is a linked worktree. */
  async function refreshWorktreeInfo(conversationId?: string): Promise<void> {
    const conv = conversationId
      ? conversations.value.find(candidate => candidate.id === conversationId)
      : current.value
    if (!conv) return
    const root = conv.workspaceRoot?.trim() ?? ''
    if (!root) {
      if (conv.id in worktreeInfoById.value) {
        const next = { ...worktreeInfoById.value }
        delete next[conv.id]
        worktreeInfoById.value = next
      }
      return
    }
    try {
      const info = await inspectWorktree(root, conv.id)
      worktreeInfoById.value = { ...worktreeInfoById.value, [conv.id]: info }
    } catch (error) {
      // A non-repository workspace is the normal case, not an error worth surfacing.
      console.warn('[chat] inspect worktree failed', { conversationId: conv.id, root, error })
      worktreeInfoById.value = { ...worktreeInfoById.value, [conv.id]: null }
    }
  }

  /**
   * Create a managed worktree for the current conversation.
   * Source is resolved server-side from the conversation workspace; the argument
   * is only a local hint when the conversation has no persisted root yet.
   */
  async function startWorktreeConversation(sourceWorkspaceRoot?: string): Promise<ManagedWorktree | null> {
    const source = sourceWorkspaceRoot?.trim() || current.value?.workspaceRoot?.trim() || ''
    if (!current.value) newConversation()
    const conv = current.value
    if (!conv) throw new Error('no conversation to bind the worktree to')
    if (conv.messages.length > 0) {
      throw new Error('worktree must be created before the first message')
    }
    // Reuse: a second tree for the same conversation would leak (the old one keeps
    // this conversation as owner and therefore never gets pruned).
    if (worktreeInfoById.value[conv.id]?.managed) return null
    const created = await createWorktree(conv.id, source || undefined)
    conv.workspaceRoot = created.cwd
    conv.workspaceUserSet = true
    conv.workspaceInheritDisabled = false
    if (conv.pendingProjectId && !conv.projectId) {
      conv.projectId = conv.pendingProjectId
      conv.pendingProjectId = undefined
    }
    worktreeInfoById.value = {
      ...worktreeInfoById.value,
      [conv.id]: {
        root: created.root,
        cwd: created.cwd,
        sourceRoot: created.sourceRoot,
        headSha: created.headSha,
        branch: created.branch,
        detached: !created.branch,
        managed: true
      }
    }
    markMetaDirty(conv.id)
    return created
  }

  function clearComputerMonitorPickRequest() {
    computerMonitorPickRequest.value = null
  }

  function clearTerminalInputRequest(toolCallId?: string) {
    const req = terminalInputRequest.value
    if (!req) return
    if (!toolCallId || req.toolCallId === toolCallId) {
      terminalInputRequest.value = null
    }
  }

  function dismissTerminalInputModal() {
    terminalInputRequest.value = null
  }

  function dismissTerminalLivePopup() {
    terminalLive.dismiss()
  }

  function openTerminalLivePopup(toolCallId: string) {
    terminalLive.open(toolCallId)
  }

  function resetForPlatformLogout() {
    clearStreamDeltaBuffers()
    conversations.value = []
    projectDetails.value = {}
    projectLoads.clear()
    currentId.value = null
    clearLastConversationId()
    nextCursor.value = null
    hydratedIds.value = new Set()
    messagePageByConv.value = {}
    olderLoadPromises.clear()
    newerLoadPromises.clear()
    pageWindowEpoch.clear()
    persistedMessageIdsByConv.clear()
    messagesLoadingIds.value = new Set()
    messageHydrationPromises.clear()
    dirtyMetaIds.value = new Set()
    pendingFocusMessage.value = null
    if (composerDraftTimer != null) {
      window.clearTimeout(composerDraftTimer)
      composerDraftTimer = null
    }
    composerDraftByConvId.value = {}
    clearActiveComposer()
    clearAllRunStates()
    awaitingViewIds.value = new Set()
    outboundQueues.value = {}
    backgroundJobItemsByConv.value = {}
    taskBoards.value = {}
    scopedStore.clearAll()
    clearAllTurnExpandUiState()
    newConversation()
  }

  return {
    conversations, projects, currentId, current, currentOutboundQueue, isCurrentConversationHydrating, generating, activeGeneratingMessageId, contextCompressing, runStatusText, runError, isConversationGenerating, isConversationQueued, isConversationBusy, hasBackgroundJobs, backgroundJobCount, backgroundJobItems, isConversationAwaitingView, outboundQueueItems, outboundQueueCount, removeOutboundQueueItem, forceSendOutbound, uiToast, taskBoards,
    init, refreshProjects, loadMoreProjects, loadingMoreProjects, hasMoreProjects, projectById, ensureProjectLoaded, deleteProject, resetForPlatformLogout, newConversation, switchProject, openConversation, openCronConversation, openWebhookConversation, selectConversation, renameConversation, toggleConversationPin, deleteConversation,
    loadMoreConversations, loadProjectConversations, loadingMoreConversations, hasMoreConversations,
    ensureMessagesLoaded,
    loadOlderMessages,
    loadNewerMessages,
    clearStuckOlderLoading,
    clearStuckNewerLoading,
    trimConversationHistory,
    markUserMessageViewed,
    ensureMessagesAround,
    messagePageState,
    messagePageByConv,
    pendingFocusMessage, clearPendingFocusMessage,
    visibleNavMessageId, setVisibleNavMessageId,
    sendUserMessage, retryFailedTurn, retryUserTurn, stop, endWaitKeepBackground, abortTerminalOnly, cancelBackgroundJob, approve,
    refreshTaskBoard, refreshSubAgentTaskBoards, taskBoardForConversation, activeParentBoardDocument, activeParentBoardBinding, compactTaskBoardDocument, parentBoardsBoundToMessage,
    childBoardBindingForTrace, childBoardsForParent, lookupChildTaskBoard,
    setConversationWorkspace, setConversationProject, setConversationAgent,
    startWorktreeConversation, refreshWorktreeInfo, worktreeInfoForConversation,
    setConversationPerformanceMode,
    effectiveConversationLeadAgentId,
    showUiToast,
    clearPlatformLoginErrorMessages,
    composerPrefill, consumeComposerPrefill,
    composerText, composerAttachments, clearActiveComposer,
    getComposerDraft, setComposerDraft, clearComposerDraft,
    computerMonitorPickRequest, clearComputerMonitorPickRequest,
    terminalInputRequest, dismissTerminalInputModal,
    terminalLivePopup, terminalLiveViewReadyToolCallId, dismissTerminalLivePopup, openTerminalLivePopup,
    scopedMessagesForTraceCached, getSubAgentLiveSignal, subAgentLiveSignals: scopedStore.liveSignals,
    getScopedMembershipSignal: scopedStore.getMembershipSignal,
    getScopedStructureRevision: scopedStore.getStructureRevision,
    getScopedAnchorStructureRevision: scopedStore.getAnchorStructureRevision,
    getScopedAnchorlessStructureEpoch: scopedStore.getAnchorlessStructureEpoch,
    ensureScopedMessagesForTrace, evictScopedInstance: scopedStore.evictInstance,
    ensureToolCallBody, releaseToolCallBody: releasePinnedToolBody,
    ensureMessageAside,
    scopedRowsForAnchors: scopedStore.collectRowsForAnchors,
    scopedSpawnIdsForAnchors: scopedStore.listSpawnIdsForAnchors,
    // Read-only residency reads for the HUD's residency panel
    // (`lib/residencyProbe.ts`): the live scoped rows and the transcripts retained
    // for the open conversation. Neither writes, and neither changes eviction.
    listScopedRows: scopedStore.listRows,
    countScopedSpawns: scopedStore.countSpawns
  }
})
