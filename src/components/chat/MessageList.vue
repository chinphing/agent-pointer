<script setup lang="ts">
import { computed, nextTick, onMounted, onBeforeUnmount, onUpdated, provide, ref, watch } from 'vue'
import type { ComponentPublicInstance } from 'vue'
import { useI18n } from 'vue-i18n'
import { useVirtualizer } from '@tanstack/vue-virtual'
import { ArrowDown, ChevronDown, ChevronRight, Plus, X } from 'lucide-vue-next'
import MessageRow from './message/MessageRow.vue'
import AssistantModelMessage from './message/assistant/AssistantModelMessage.vue'
import ContextCompressingMarker from './message/ContextCompressingMarker.vue'
import TaskBoardPanel from './TaskBoardPanel.vue'
import ChangeSummary from './ChangeSummary.vue'
import RunErrorStrip from './RunErrorStrip.vue'
import { useChatStore } from '../../stores/chat'
import {
  buildCompressionProgressLabel,
  isCompressionSummaryMessage,
  isParentThreadCompressionProgress
} from '../../lib/compressionMessage'
import { useSettingsStore } from '../../stores/settings'
import { uiForMessageAgent, useAgentsCatalog } from '../../composables/useAgentUi'
import { isAskUserToolCall, isCollapsedSurfaceToolCall, visibleToolCalls } from '../../lib/messageTooling'
import {
  buildTurnSpawnPlan,
  scopedRowClosure,
  type TurnSpawnPlan
} from '../../lib/subAgentRenderTree'
import type { ChatMessage, ToolCall } from '../../types/chat'
import {
  isEphemeralDesktopNoticeMessage,
  isToolOnlyAssistantMessage
} from '../../lib/assistantMessageKind'
import { rootTracesOf } from '../../lib/subAgentTraceTree'
import { MESSAGE_VIRTUAL_ROW_CLASS, MESSAGE_VIRTUAL_ROW_ESTIMATE, messageRowSpacingPixels, messageTurnSpacingPixels, messageVirtualizerBaseOptions } from '../../lib/messageVirtualization'
import { messageRowMemoDeps } from '../../lib/messageListRowMemo'
import { createScrollPassScheduler, createViewedStampDedupe } from '../../lib/chatScrollPass'
import { applyMeasuredRowSizes, createVirtualRowMeasureBatch } from '../../lib/virtualRowMeasureBatch'
import { createVirtualOffsetObservation } from '../../lib/virtualOffsetObservation'
import { measureRenderedRowSlack } from '../../lib/virtualRowSlack'
import {
  PERF_ACTIVITY_LAYOUT_REBUILD,
  PERF_ACTIVITY_LOAD_NEWER,
  PERF_ACTIVITY_LOAD_OLDER,
  PERF_ACTIVITY_MEASURE_BATCH,
  PERF_ACTIVITY_STICK_BOTTOM,
  PERF_ACTIVITY_TRIM_HISTORY,
  PERF_GAUGE_FROZEN_TURNS,
  PERF_GAUGE_SCOPED_ROWS,
  PERF_GAUGE_VIRTUAL_ESTIMATE,
  PERF_GAUGE_VISIBLE_ROWS,
  PERF_MS_SCROLL_PASS,
  PERF_MS_SCROLL_PASS_READ,
  PERF_MS_SCROLL_PASS_WRITE,
  PERF_MS_STICK_BOTTOM,
  beginPerfActivity,
  bump,
  endPerfActivity,
  createLayoutSampleGate,
  installRenderPerfGaugeSampler,
  publishVirtualGeometryGauges,
  publishVirtualRowSlackGauges,
  record,
  recordScrollDistance,
  renderPerfEnabled,
  setGauge
} from '../../lib/renderPerf'
import {
  buildMessageListLayout,
  coalesceToolRunItems,
  entryContainsMessageId,
  entryKey,
  groupScopedRowsByAnchor,
  insertContextCompressingMarker,
  toolRunHostMessage,
  turnElapsedHostIndex,
  turnScopedStructureStamp,
  turnSegmentFingerprint,
  turnSpawnGuardMatches,
  turnSpawnPlanCacheKey,
  withTurnElapsedFollowingSpacing,
  type FlatEntry,
  type FlattenDeps,
  type MessageListLayoutCache,
  type ToolRunGroup
} from '../../lib/messageListLayout'
import { shouldAutoExpandTurn, turnContains } from '../../lib/conversationTurns'
import { type TurnExpandUiState } from '../../lib/turnExpandState'
import { createTurnExpandSession } from '../../lib/turnExpandSession'
import {
  activeTurnStartedAt,
  ensureActiveTurnTiming,
  formatTurnElapsed,
  resolveTurnElapsedMs,
  turnMessageCreatedAtSpan
} from '../../lib/turnElapsed'
import { turnStatus } from '../../lib/turnStatus'
import { shouldStickActiveTaskBoard } from '../../lib/taskBoardSticky'
import {
  countLlmInvocationRounds,
  MOBILE_VIEWPORT_MEDIA_QUERY,
  shouldShowMobileNewConversationButton
} from '../../lib/mobileChat'
import {
  PAGE_SEARCH_MARK_CLASS,
  clearSearchTextMarks,
  clearSidebarSearchTextMarks,
  highlightSearchText,
  highlightSidebarSearchText
} from '../../lib/sidebarSearchTextHighlight'
import {
  scrollTopForAnchor,
  turnOffsetInScroller,
  type MessageListScrollAnchor
} from '../../lib/messageListScrollAnchor'
import {
  conversationNeedsTailReload,
  hasDisconnectedLiveTail,
  messagesInCurrentPageWindow
} from '../../stores/chat/helpers'
import {
  isComposerDraftingTarget,
  nextFollowOutputAfterScroll,
  nextProgrammaticScrollUntil,
  isProgrammaticScrollActive,
  scrollerViewportShrinkDelta,
  shouldSkipTotalSizeStick,
  switchConversationScrollPlan,
  toBottomFollowsOutput
} from '../../lib/messageListScrollFollow'
import {
  canShowNoOlderPullHint,
  LOAD_NEWER_BOTTOM_PX,
  LOAD_NEWER_LEAVE_BOTTOM_PX,
  LOAD_OLDER_TOP_PX,
  shouldAutoPrefetchOlderOnScroll,
  shouldRearmOlderPrefetch,
  shouldRequestNewerFromTouchPull,
  shouldRequestNewerFromWheel,
  shouldRequestOlderFromTouchPull,
  shouldRequestOlderFromWheel
} from '../../lib/messageListOlderPrefetch'
import { conversationNavVisibleMessageId } from '../../lib/conversationNav'
import {
  closedLeadTurnsKey,
  collectLeadTurnStarts,
  fileSummariesFromTurnChangeEntries,
  frozenFileChangesFromStarts,
  resolveActiveTurnFileChanges,
  type FrozenFileChangesCache
} from '../../lib/lastTurnFileChanges'
import type { FileChangeSummary } from '../../lib/toolCallDisplay'
import { listTurnFileChanges, saveTurnFileChanges } from '../../lib/api'

const props = withDefaults(defineProps<{
  searchMatchIds?: string[]
  searchMatchToolCallIds?: string[]
  /** Scoped sub-agent row ids whose round content matched the search. */
  searchMatchContentIds?: string[]
  activeSearchMessageId?: string | null
  activeSearchToolCallId?: string | null
  /** Scoped sub-agent row of the active content hit (deep frame locate). */
  activeSearchContentId?: string | null
  searchQuery?: string
}>(), {
  searchMatchIds: () => [],
  searchMatchToolCallIds: () => [],
  searchMatchContentIds: () => [],
  activeSearchMessageId: null,
  activeSearchToolCallId: null,
  activeSearchContentId: null,
  searchQuery: ''
})

const { t } = useI18n()
const chat = useChatStore()
/**
 * `ChatView` renders this component with `:key="chat.currentId"`, so an instance
 * serves exactly one conversation for its whole lifetime. Capture that id now
 * and persist only under it: on unmount the store already points at the next
 * conversation, so reading `chat.currentId` there wrote the outgoing snapshot
 * into the incoming bucket (see `lib/turnExpandSession.ts`).
 */
const turnExpandSession = createTurnExpandSession(chat.currentId)
const settings = useSettingsStore()
const agentsCatalog = useAgentsCatalog()
const scroller = ref<HTMLDivElement | null>(null)
/**
 * The virtualizer's rendered range comes from its own `scrollOffset`, which only
 * a scroll event or its internal correction bookkeeping ever writes. Our
 * programmatic writes (`stickScrollerToBottom`, the viewport-shrink
 * compensation) and the corrections that the DOM clamps away therefore leave it
 * stale, and a stale offset renders a range for a position the user is not at
 * (a blank transcript that a single drag repairs). See
 * `lib/virtualOffsetObservation`.
 */
const offsetObservation = createVirtualOffsetObservation()
const listRoot = ref<HTMLDivElement | null>(null)
const showScrollButton = ref(false)
const newConversationConfirmOpen = ref(false)
const isMobileViewport = ref(false)
const activeBoardInlineScrollTop = ref<number | null>(null)
const activeBoardIsSticky = ref(false)
/** Temporary highlight after sidebar search locate. */
const focusHighlightMessageId = ref<string | null>(null)
let focusHighlightTimer: ReturnType<typeof setTimeout> | null = null
let focusMarkedRoot: HTMLElement | null = null
/** While locating a search hit, do not auto-scroll to bottom. */
const locatingFocus = ref(false)

provide('currentConversationSearchToolCallIds', computed(() => props.searchMatchToolCallIds))
provide('currentConversationActiveToolCallId', computed(() => props.activeSearchToolCallId))
provide('currentConversationSearchContentIds', computed(() => props.searchMatchContentIds))
provide('currentConversationActiveSearchContentId', computed(() => props.activeSearchContentId))

const contextCompressingLabel = computed(() => {
  const state = chat.contextCompressing
  if (!isParentThreadCompressionProgress(state)) return ''
  return buildCompressionProgressLabel(state)
})

// ── Bidirectional virtual rendering ──
// Rows are variable-height and measured after mount. Only visible rows plus overscan
// stay in the DOM, regardless of where the user or search target is in the thread.
//
// Sticky follow: while the user stays at the bottom, streaming appends keep
// scrolling down. Any intentional scroll-up pins them away until they return
// essentially to the bottom (hysteresis) or click the jump button.
let followOutput = true
/** Wall-clock suppress for programmatic sticks (not a depth counter — stream sticks coalesce). */
let programmaticScrollUntilMs = 0
let scrollFrame: number | null = null
/** One coalesced scroll pass per animation frame; cancelled on unmount. */
const scrollPass = createScrollPassScheduler(runScrollPass)
/** Remembers the rows the previous pass already stamped as viewed. */
const viewedStamps = createViewedStampDedupe()
/** Minimum wall-clock gap between two programmatic scroll-to-bottom calls. */
const SCROLL_MIN_INTERVAL_MS = 80
/** How long `onScroll` ignores follow updates after a programmatic stick. */
const PROGRAMMATIC_SCROLL_HOLD_MS = 48
/** Fallback if the grow-latch is not set yet; WebKit remasure is often later. */
const VIEWPORT_SHRINK_SKIP_STICK_MS = 400
/** Must be this close to resume auto-follow after the user scrolled away. */
const ATTACH_BOTTOM_PX = 8
/** Scroll this far from bottom before onScroll alone detaches follow. */
const DETACH_BOTTOM_PX = 48
/** Frames to re-apply scroll restore while the virtualizer catches up. */
const LOAD_OLDER_SETTLE_FRAMES = 4
/** Minimum gap between two history trims (avoid churn while scrolling). */
const TRIM_HISTORY_COOLDOWN_MS = 30_000
/** How often visible user messages are re-stamped and history is scanned. */
const TRIM_HISTORY_TICK_MS = 30_000
let lastScrollTs = 0
let touchStartY: number | null = null
/** Last observed scroller clientHeight; compensate when chrome shrinks the viewport. */
let lastScrollerClientHeight = 0
/** `performance.now()` of the last viewport shrink; 0 if none this session. */
let viewportShrinkAtMs = 0
/** Stay skipped until the composer / chrome shrinks (viewport grows). */
let skipTotalSizeStickUntilViewportGrows = false
let scrollerResizeObserver: ResizeObserver | null = null
let mobileMediaQuery: MediaQueryList | null = null
let lastScrollTop = 0
let olderLoadInFlight = false
let tailJumpInFlight = false
/** Auto-prefetch is one-shot per visit to the top; re-arm after leaving it. */
let olderPrefetchArmed = true
let newerLoadInFlight = false
/** Auto-prefetch is one-shot per visit to the bottom band; re-arm after leaving it. */
let newerPrefetchArmed = true
let lastHistoryTrimAt = 0
let historyTrimTimer: ReturnType<typeof setInterval> | null = null
let focusAroundRequestedId: string | null = null
/** Max blank pull distance when there is no older page. */
const NO_OLDER_PULL_MAX_PX = 52
/** Show the hint copy once the pulled blank area is tall enough. */
const NO_OLDER_HINT_REVEAL_PX = 28
/** Current top pull gap (px); 0 when not pulling. */
const noOlderPullPx = ref(0)
let noOlderPullTouchY: number | null = null
let noOlderPullWheelReleaseTimer: ReturnType<typeof setTimeout> | null = null

const currentMessagePage = computed(() => {
  const id = chat.currentId?.trim()
  if (!id) return null
  return chat.messagePageState(id)
})
const showNoOlderPullHint = computed(() => noOlderPullPx.value >= NO_OLDER_HINT_REVEAL_PX)

function hasMoreOlderFlag(): boolean | null {
  const page = currentMessagePage.value
  if (!page) return null
  return page.hasMoreOlder
}

function hasMoreNewerFlag(): boolean {
  return currentMessagePage.value?.hasMoreNewer === true
}

/** Contiguous page window only — never the disconnected live tail. */
const pageWindowMessages = computed(() =>
  messagesInCurrentPageWindow(chat.current?.messages ?? [], currentMessagePage.value)
)

function disconnectedLiveTailFlag(): boolean {
  return hasDisconnectedLiveTail(
    chat.current?.messages ?? [],
    currentMessagePage.value?.newestPosition
  )
}

/** Around / hole window: loaded bottom is not the transcript tail. */
function holeWindowBlocksFollow(): boolean {
  return hasMoreNewerFlag()
}

function isProgrammaticScroll(): boolean {
  return isProgrammaticScrollActive(performance.now(), programmaticScrollUntilMs)
}

function canPullNoOlderHint(el: HTMLElement): boolean {
  return canShowNoOlderPullHint({
    hasMoreOlder: hasMoreOlderFlag(),
    scrollTop: el.scrollTop,
    programmatic: isProgrammaticScroll()
  })
}

function setNoOlderPullPx(px: number) {
  noOlderPullPx.value = Math.max(0, Math.min(NO_OLDER_PULL_MAX_PX, px))
}

function releaseNoOlderPull() {
  noOlderPullPx.value = 0
  noOlderPullTouchY = null
  if (noOlderPullWheelReleaseTimer != null) {
    clearTimeout(noOlderPullWheelReleaseTimer)
    noOlderPullWheelReleaseTimer = null
  }
}

type ScrollMetrics = {
  scrollTop: number
  clientHeight: number
  /** `scrollHeight - scrollTop - clientHeight`, from the same read. */
  distanceFromBottom: number
}

/** Read every scroller metric at once so a pass never re-reads between writes. */
function readScrollMetrics(el: HTMLElement): ScrollMetrics {
  const scrollTop = el.scrollTop
  const clientHeight = el.clientHeight
  return {
    scrollTop,
    clientHeight,
    distanceFromBottom: el.scrollHeight - scrollTop - clientHeight
  }
}

/** Wheel / touch pull hints only need the bottom distance. */
function distanceFromBottom(): number {
  const el = scroller.value
  if (!el) return 0
  return readScrollMetrics(el).distanceFromBottom
}

/** Refresh the suppress window; overlapping stream sticks extend it, they do not stack. */
function markProgrammaticScroll() {
  programmaticScrollUntilMs = nextProgrammaticScrollUntil(
    performance.now(),
    programmaticScrollUntilMs,
    PROGRAMMATIC_SCROLL_HOLD_MS
  )
}

function shouldFollowOutput(): boolean {
  return followOutput && !locatingFocus.value
}

/**
 * Align to the last turn, then force true scroll bottom so virtualizer
 * `paddingEnd` and scroller `pb-*` are actually visible (scrollToIndex align:end
 * only lines up the last item, leaving bottom padding below the fold).
 */
function stickScrollerToBottom() {
  if (conversationTurns.value.length === 0) return
  const perf = renderPerfEnabled()
  const stickStartedAt = perf ? performance.now() : 0
  if (perf) beginPerfActivity(PERF_ACTIVITY_STICK_BOTTOM)
  try {
    rowVirtualizer.value.scrollToIndex(conversationTurns.value.length - 1, {
      align: 'end',
      behavior: 'auto'
    })
    const el = scroller.value
    if (!el) return
    el.scrollTop = Math.max(0, el.scrollHeight - el.clientHeight)
    // Keep lastScrollTop in sync so the next user drag is detected as scrollingUp
    // (otherwise lastScrollTop stays 0 after mount and scrollbar detach fails).
    lastScrollTop = el.scrollTop
    // The write above is a no-op when the scroller is already at the bottom, and a
    // no-op fires no scroll event: state the offset so the rendered range cannot
    // stay computed for the pre-stick position.
    offsetObservation.sync()
    if (perf) {
      // Diagnostic (HUD on): the writes above dirtied layout, and the browser pays for it
      // before paint either way. Reading one metric here moves that cost inside the
      // measurement, so the frame gap that follows is blamed on this activity instead of
      // `idle`. It is the same layout, just forced earlier.
      const layoutStart = performance.now()
      void el.offsetHeight
      record('ms:forcedLayout', performance.now() - layoutStart)
    }
  } finally {
    if (perf) {
      endPerfActivity(PERF_ACTIVITY_STICK_BOTTOM)
      // What this call itself cost, against a gap the HUD blames on `stickBottom`: the
      // frame that follows is where the browser pays for the writes above and for the
      // patch the publish queued, so a sub-millisecond row here with a multi-second gap
      // says the time is that frame, not this function.
      record(PERF_MS_STICK_BOTTOM, performance.now() - stickStartedAt)
    }
  }
}

function scheduleToBottom() {
  if (!shouldFollowOutput()) return
  if (scrollFrame != null) return
  scrollFrame = requestAnimationFrame(() => {
    scrollFrame = null
    if (!shouldFollowOutput()) return
    const now = performance.now()
    if (now - lastScrollTs < SCROLL_MIN_INTERVAL_MS) return
    lastScrollTs = now
    toBottom()
  })
}

function toBottom(options?: { settle?: boolean }) {
  if (locatingFocus.value || conversationTurns.value.length === 0) return
  // Around-window bottom is never the transcript tail.
  const follow = toBottomFollowsOutput(hasMoreNewerFlag())
  followOutput = follow
  showScrollButton.value = !follow || holeWindowBlocksFollow()
  const settle = options?.settle === true
  markProgrammaticScroll()
  void (async () => {
    try {
      await nextTick()
      markProgrammaticScroll()
      stickScrollerToBottom()
      // Switch/mount: row heights start as estimates; measureElement then
      // corrects totalSize and would otherwise leave a visible jump or clip
      // the last bubble against the composer edge.
      if (settle) {
        await nextAnimationFrame()
        markProgrammaticScroll()
        stickScrollerToBottom()
        await nextAnimationFrame()
        markProgrammaticScroll()
        stickScrollerToBottom()
      }
    } finally {
      markProgrammaticScroll()
    }
  })()
}

function unpinFollowOutput() {
  if (!followOutput) return
  followOutput = false
  showScrollButton.value = true
}

function onWheel(event: WheelEvent) {
  // Trackpad / mouse wheel up = read older messages → stop fighting the user.
  if (event.deltaY < 0) unpinFollowOutput()
  const el = scroller.value
  if (!el) return
  // At the real top, scrollTop cannot decrease, so `onScroll` never sees
  // scrollingUp. Treat wheel-up in the top band as explicit older intent.
  if (
    shouldRequestOlderFromWheel({
      deltaY: event.deltaY,
      scrollTop: el.scrollTop,
      hasMoreOlder: hasMoreOlderFlag()
    })
  ) {
    if (noOlderPullPx.value > 0) releaseNoOlderPull()
    void loadOlderWithScrollAnchor()
    return
  }
  if (
    shouldRequestNewerFromWheel({
      deltaY: event.deltaY,
      distanceFromBottom: distanceFromBottom(),
      hasMoreNewer: hasMoreNewerFlag()
    })
  ) {
    if (noOlderPullPx.value > 0) releaseNoOlderPull()
    void loadNewerWithoutFollow()
    return
  }
  if (event.deltaY > 0 || el.scrollTop > 1) {
    if (noOlderPullPx.value > 0) releaseNoOlderPull()
    return
  }
  // Already at top with no older pages: grow a blank gap and show the hint.
  if (!canPullNoOlderHint(el) || event.deltaY >= 0) return
  setNoOlderPullPx(noOlderPullPx.value + Math.min(20, -event.deltaY * 0.4))
  if (noOlderPullWheelReleaseTimer != null) clearTimeout(noOlderPullWheelReleaseTimer)
  noOlderPullWheelReleaseTimer = setTimeout(() => {
    noOlderPullWheelReleaseTimer = null
    releaseNoOlderPull()
  }, 450)
}

function onTouchStart(event: TouchEvent) {
  touchStartY = event.touches[0]?.clientY ?? null
  const el = scroller.value
  noOlderPullTouchY =
    el && canPullNoOlderHint(el) ? touchStartY : null
}

function onTouchMove(event: TouchEvent) {
  if (touchStartY == null) return
  const y = event.touches[0]?.clientY
  if (y == null) return
  // Finger moves down → content scrolls toward older messages.
  if (y - touchStartY > 8) unpinFollowOutput()
  const el = scroller.value
  if (!el) return
  if (
    shouldRequestOlderFromTouchPull({
      pullPx: y - touchStartY,
      scrollTop: el.scrollTop,
      hasMoreOlder: hasMoreOlderFlag()
    })
  ) {
    if (noOlderPullPx.value > 0) releaseNoOlderPull()
    void loadOlderWithScrollAnchor()
    return
  }
  if (
    shouldRequestNewerFromTouchPull({
      pullPx: touchStartY - y,
      distanceFromBottom: distanceFromBottom(),
      hasMoreNewer: hasMoreNewerFlag()
    })
  ) {
    if (noOlderPullPx.value > 0) releaseNoOlderPull()
    void loadNewerWithoutFollow()
    return
  }
  if (noOlderPullTouchY == null) return
  if (!canPullNoOlderHint(el)) {
    releaseNoOlderPull()
    return
  }
  const pull = y - noOlderPullTouchY
  setNoOlderPullPx(pull > 0 ? pull * 0.45 : 0)
}

function onTouchEnd() {
  touchStartY = null
  releaseNoOlderPull()
}

function updateMobileViewport() {
  isMobileViewport.value = window.matchMedia(MOBILE_VIEWPORT_MEDIA_QUERY).matches
}

const showMobileNewConversationButton = computed(() =>
  shouldShowMobileNewConversationButton(
    isMobileViewport.value,
    countLlmInvocationRounds(chat.current?.messages ?? [])
  )
)

function openNewConversationConfirmation() {
  newConversationConfirmOpen.value = true
  document.addEventListener('keydown', onNewConversationConfirmationKeydown)
}

function closeNewConversationConfirmation() {
  newConversationConfirmOpen.value = false
  document.removeEventListener('keydown', onNewConversationConfirmationKeydown)
}

function confirmNewConversation() {
  chat.newConversation()
  closeNewConversationConfirmation()
}

function onNewConversationConfirmationKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') closeNewConversationConfirmation()
}

function applyScrollerViewportResize() {
  const scrollerEl = scroller.value
  if (!scrollerEl) return
  const previousHeight = lastScrollerClientHeight
  const nextHeight = scrollerEl.clientHeight
  if (nextHeight === previousHeight) return
  lastScrollerClientHeight = nextHeight
  if (nextHeight > previousHeight) {
    skipTotalSizeStickUntilViewportGrows = false
    return
  }
  const delta = scrollerViewportShrinkDelta(previousHeight, nextHeight)
  if (delta <= 0) return
  skipTotalSizeStickUntilViewportGrows = true
  viewportShrinkAtMs = performance.now()
  // Search locate owns scroll; still record height so the next draft wrap
  // does not compensate against a stale taller viewport.
  if (locatingFocus.value) return
  // Keep the same visual messages in place while the composer grows, even
  // when follow is off (reading the last lines, or older history). Unlike
  // scrollToIndex(), this only applies the viewport-height delta.
  markProgrammaticScroll()
  scrollerEl.scrollTop += delta
  lastScrollTop = scrollerEl.scrollTop
  // Same reason as `stickScrollerToBottom`: a clamped or no-op write fires no
  // scroll event, so the virtualizer has to be told where the scroller landed.
  offsetObservation.sync()
}

onMounted(() => {
  // Recover a stale older-load flag left after a crashed / remounted request.
  chat.clearStuckOlderLoading()
  mobileMediaQuery = window.matchMedia(MOBILE_VIEWPORT_MEDIA_QUERY)
  updateMobileViewport()
  mobileMediaQuery.addEventListener('change', updateMobileViewport)
  const el = scroller.value
  if (el && typeof ResizeObserver !== 'undefined') {
    lastScrollerClientHeight = el.clientHeight
    scrollerResizeObserver = new ResizeObserver(() => {
      applyScrollerViewportResize()
      requestAnimationFrame(() => applyScrollerViewportResize())
    })
    scrollerResizeObserver.observe(el)
    const root = listRoot.value
    if (root && root !== el) scrollerResizeObserver.observe(root)
  }
  void nextTick(() => {
    const convId = chat.currentId?.trim() ?? ''
    const pending = chat.pendingFocusMessage
    const plan = switchConversationScrollPlan({
      hasPendingFocus: Boolean(convId && pending?.conversationId === convId && pending.messageId),
      hasMoreNewer: Boolean(convId && chat.messagePageState(convId)?.hasMoreNewer),
      hasDisconnectedLiveTail: disconnectedLiveTailFlag()
    })
    if (plan === 'locate') {
      void tryLocatePendingFocus()
      return
    }
    if (plan === 'jumpToLatest') {
      void jumpToLatest()
      return
    }
    toBottom({ settle: true })
  })
  historyTrimTimer = setInterval(() => {
    // Renew the stamps for a parked viewport so the trim below cannot drop the
    // rows the user is looking at.
    viewedStamps.reset()
    stampVisibleUserMessagesViewed()
    maybeTrimConversationHistory()
  }, TRIM_HISTORY_TICK_MS)
  document.addEventListener('visibilitychange', onElapsedVisibilityChange)
})

onBeforeUnmount(() => {
  // The store already points at the conversation being opened, so this must not
  // read `chat.currentId`: persist under the id this instance was mounted for.
  turnExpandSession.save(snapshotTurnExpandUiState())
  stopElapsedTicker()
  releaseNoOlderPull()
  document.removeEventListener('keydown', onNewConversationConfirmationKeydown)
  mobileMediaQuery?.removeEventListener('change', updateMobileViewport)
  mobileMediaQuery = null
  if (historyTrimTimer != null) {
    clearInterval(historyTrimTimer)
    historyTrimTimer = null
  }
  scrollPass.cancel()
  rowMeasureBatch.cancel()
  if (scrollFrame != null) {
    cancelAnimationFrame(scrollFrame)
    scrollFrame = null
  }
  scrollerResizeObserver?.disconnect()
  scrollerResizeObserver = null
  if (focusHighlightTimer != null) {
    clearTimeout(focusHighlightTimer)
    focusHighlightTimer = null
  }
  if (focusMarkedRoot) {
    clearSidebarSearchTextMarks(focusMarkedRoot)
    focusMarkedRoot = null
  }
  if (scroller.value) clearSearchTextMarks(scroller.value, PAGE_SEARCH_MARK_CLASS)
})

watch(() => chat.currentId, async () => {
  viewportShrinkAtMs = 0
  olderPrefetchArmed = true
  newerPrefetchArmed = true
  // Fresh conversation: resume stick-to-bottom unless locate / hole says otherwise.
  followOutput = true
  releaseNoOlderPull()
  await nextTick()
  rowVirtualizer.value.measure()
  const convId = chat.currentId?.trim() ?? ''
  const pending = chat.pendingFocusMessage
  const plan = switchConversationScrollPlan({
    hasPendingFocus: Boolean(convId && pending?.conversationId === convId && pending.messageId),
    hasMoreNewer: Boolean(convId && chat.messagePageState(convId)?.hasMoreNewer),
    hasDisconnectedLiveTail: disconnectedLiveTailFlag()
  })
  if (plan === 'locate') {
    followOutput = false
    showScrollButton.value = true
    stampVisibleUserMessagesViewed()
    return
  }
  if (plan === 'jumpToLatest') {
    await jumpToLatest()
    stampVisibleUserMessagesViewed()
    updateVisibleNavMessage()
    return
  }
  toBottom({ settle: true })
  stampVisibleUserMessagesViewed()
  updateVisibleNavMessage()
})

watch(
  () => {
    const msgs = pageWindowMessages.value
    if (!msgs.length) return ''
    return `${chat.currentId}:${msgs.length}:${msgs[msgs.length - 1]?.id}`
  },
  () => {
    if (!shouldFollowOutput()) return

    // Keep prior row measurements when appending. Clearing the whole cache makes
    // older variable-height turns briefly fall back to estimates and shifts the viewport.
    void nextTick(() => scheduleToBottom())
  }
)

watch(
  () =>
    Boolean(chat.currentId && chat.messagePageState(chat.currentId)?.hasMoreNewer),
  (hasMoreNewer, wasMoreNewer) => {
    if (chat.pendingFocusMessage?.conversationId === chat.currentId) return
    // Same-conversation tail replace (last nav tick) does not change currentId.
    if (wasMoreNewer === true && hasMoreNewer === false) {
      toBottom({ settle: true })
    }
  }
)
const activeRenderSignal = computed(() => {
  const messages = chat.current?.messages ?? []
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const message = messages[index]!
    if (message.status !== 'streaming' && message.status !== 'pending') continue
    const toolSignal = message.toolCalls
      ?.map(tool => `${tool.id}:${tool.status}:${tool.result?.length ?? 0}`)
      .join(',') ?? ''
    return `${message.id}:${message.content.length}:${message.reasoning?.length ?? 0}:${toolSignal}`
  }
  return ''
})

watch(activeRenderSignal, () => {
  // Streaming grows the last turn faster than estimate→RO sometimes applies.
  // Remeasure so scrollHeight can reach the live bottom even when follow is off.
  void nextTick(() => {
    const last = conversationTurns.value[conversationTurns.value.length - 1]
    if (last) resizeTurnRow(last.id)
    if (shouldFollowOutput()) scheduleToBottom()
  })
})

function entryPrimaryMessageId(entry: FlatEntry): string | undefined {
  if (entry.type === 'message') return entry.message.id
  if (entry.type === 'tool_run') {
    for (const item of entry.items) {
      if (item.kind === 'tools') return item.group.message.id
    }
    for (const item of entry.items) {
      if (item.kind === 'glue') return item.message.id
    }
    return undefined
  }
  if (entry.type === 'task_board') return entry.anchorMessageId
  return undefined
}

function entryIsFocusHighlight(entry: FlatEntry): boolean {
  const focus = focusHighlightMessageId.value
  if (!focus) return false
  return entryContainsMessageId(entry, focus)
}

function messageIdIsSearchMatch(messageId: string): boolean {
  return props.searchMatchIds.includes(messageId)
}

function messageIdIsActiveSearchMatch(messageId: string): boolean {
  return !props.activeSearchToolCallId && props.activeSearchMessageId?.trim() === messageId
}

function messageIdIsFocusHighlight(messageId: string): boolean {
  return focusHighlightMessageId.value === messageId
}

function entryIsSearchMatch(entry: FlatEntry): boolean {
  return props.searchMatchIds.some(id => entryContainsMessageId(entry, id))
}

function entryIsActiveSearchMatch(entry: FlatEntry): boolean {
  if (props.activeSearchToolCallId) return false
  const id = props.activeSearchMessageId?.trim()
  return !!id && entryContainsMessageId(entry, id)
}

function nextAnimationFrame(): Promise<void> {
  return new Promise(resolve => requestAnimationFrame(() => resolve()))
}

async function waitForMessageElement(
  messageId: string,
  attempts = 5
): Promise<HTMLElement | null> {
  const root = scroller.value
  if (!root) return null
  const selector = `[data-message-id="${CSS.escape(messageId)}"]`
  for (let attempt = 0; attempt < attempts; attempt += 1) {
    const element = root.querySelector(selector) as HTMLElement | null
    if (element) return element
    await nextTick()
    await nextAnimationFrame()
  }
  return root.querySelector(selector) as HTMLElement | null
}

async function mountEntryForMessage(messageId: string): Promise<number | null> {
  const idx = expandTurnContainingMessage(messageId)
  if (idx < 0) return null

  // Expanding a collapsed Turn changes its height. Let Vue render the full entries,
  // then measure that row before scrolling so TanStack Virtual uses the new geometry.
  await nextTick()
  await nextAnimationFrame()
  const turn = conversationTurns.value[idx]
  const row = turn
    ? scroller.value?.querySelector(`[data-turn-id="${CSS.escape(turn.id)}"]`) as HTMLElement | null
    : null
  if (row) rowVirtualizer.value.resizeItem(idx, row.offsetHeight)
  rowVirtualizer.value.scrollToIndex(idx, { align: 'center', behavior: 'auto' })
  await nextTick()
  await nextAnimationFrame()
  return idx
}

function clearFocusTextMarks() {
  if (!focusMarkedRoot) return
  clearSidebarSearchTextMarks(focusMarkedRoot)
  focusMarkedRoot = null
}

function clearFocusHighlightSoon(messageId: string) {
  if (focusHighlightTimer != null) clearTimeout(focusHighlightTimer)
  focusHighlightTimer = setTimeout(() => {
    if (focusHighlightMessageId.value === messageId) {
      focusHighlightMessageId.value = null
    }
    clearFocusTextMarks()
    focusHighlightTimer = null
  }, 2400)
}

async function tryLocatePendingFocus() {
  const pending = chat.pendingFocusMessage
  if (!pending) return
  if (chat.currentId !== pending.conversationId) return

  const msgs = chat.current?.messages ?? []
  if (msgs.length === 0) return

  const targetId = pending.messageId.trim()
  if (!targetId) {
    chat.clearPendingFocusMessage()
    return
  }

  const inMessages = msgs.some(m => m.id === targetId)
  if (!inMessages) {
    if (chat.isCurrentConversationHydrating) return
    if (focusAroundRequestedId !== targetId) {
      focusAroundRequestedId = targetId
      console.info('[MessageList] focus target missing; loading around message', targetId)
      void chat.ensureMessagesAround(pending.conversationId, targetId).then(ok => {
        if (!ok) {
          console.warn('[MessageList] focus message not found after around hydrate', targetId)
          chat.clearPendingFocusMessage()
          focusAroundRequestedId = null
        }
      })
      return
    }
    console.warn('[MessageList] focus message not found after around hydrate', targetId)
    chat.clearPendingFocusMessage()
    focusAroundRequestedId = null
    return
  }
  focusAroundRequestedId = null

  locatingFocus.value = true
  try {
    if (await mountEntryForMessage(targetId) === null) {
      console.warn('[MessageList] focus entry missing', targetId)
      chat.clearPendingFocusMessage()
      return
    }
    const root = scroller.value
    if (!root) return
    const el = root.querySelector(
      `[data-message-id="${CSS.escape(targetId)}"]`
    ) as HTMLElement | null
    if (!el) {
      console.warn('[MessageList] focus message DOM node missing', targetId)
      chat.clearPendingFocusMessage()
      return
    }
    clearFocusTextMarks()
    // Apply the reactive message outline first. Its Vue patch may rewrite v-html content,
    // so precise text marks must be inserted only after that patch has settled.
    focusHighlightMessageId.value = targetId
    await nextTick()
    const settledEl = root.querySelector(
      `[data-message-id="${CSS.escape(targetId)}"]`
    ) as HTMLElement | null
    if (!settledEl) {
      console.warn('[MessageList] focus message DOM node missing after highlight patch', targetId)
      chat.clearPendingFocusMessage()
      return
    }
    const precise = pending.queryTerm
      ? highlightSidebarSearchText(settledEl, pending.queryTerm)
      : { count: 0, scrollTarget: null }
    if (precise.count > 0) focusMarkedRoot = settledEl
    const scrollTarget = precise.scrollTarget ?? settledEl
    scrollTarget.scrollIntoView({ block: 'center', behavior: 'smooth' })
    // Stay on the hit. Around windows are not the real tail — do not follow
    // the loaded bottom or hide the jump-to-latest control.
    followOutput = false
    showScrollButton.value = true
    clearFocusHighlightSoon(targetId)
    chat.clearPendingFocusMessage()
    console.info('[MessageList] focused search hit message', targetId)
  } finally {
    // Keep suppressing bottom-scroll briefly so smooth scroll is not fought.
    window.setTimeout(() => {
      locatingFocus.value = false
    }, 600)
  }
}

watch(
  () =>
    [
      chat.pendingFocusMessage?.conversationId,
      chat.pendingFocusMessage?.messageId,
      chat.pendingFocusMessage?.queryTerm,
      chat.currentId,
      chat.current?.messages.length,
      chat.isCurrentConversationHydrating
    ] as const,
  () => {
    void tryLocatePendingFocus()
  }
)

watch(
  () => [
    props.activeSearchMessageId,
    props.activeSearchToolCallId,
    props.activeSearchContentId,
    props.searchQuery
  ] as const,
  async ([messageId, toolCallId, contentId, searchQuery]) => {
    const root = scroller.value
    if (root) clearSearchTextMarks(root, PAGE_SEARCH_MARK_CLASS)

    const targetMessageId = messageId?.trim()
    const query = searchQuery.trim()
    if (!targetMessageId || !query) return
    locatingFocus.value = true
    try {
      if (await mountEntryForMessage(targetMessageId) === null) return
      const settledRoot = scroller.value
      if (!settledRoot) return
      const targetToolCallId = toolCallId?.trim()
      const targetContentId = contentId?.trim()
      const selector = targetToolCallId
        ? `[data-tool-call-id="${CSS.escape(targetToolCallId)}"]`
        : targetContentId
          ? `[data-sub-agent-content-id="${CSS.escape(targetContentId)}"]`
          : `[data-message-id="${CSS.escape(targetMessageId)}"]`
      const matches = settledRoot.querySelectorAll(selector)
      let el: HTMLElement | null = null
      for (const node of matches) {
        const candidate = node as HTMLElement
        if (candidate.getClientRects().length > 0) {
          el = candidate
          break
        }
      }
      if (!el) el = (matches[0] as HTMLElement | undefined) ?? null
      if (!el) return
      const precise = highlightSearchText(el, query, {
        markClass: PAGE_SEARCH_MARK_CLASS,
        excludeSelector: targetToolCallId || targetContentId ? undefined : '[data-tool-call-id]'
      })
      ;(precise.scrollTarget ?? el).scrollIntoView({ block: 'center', behavior: 'smooth' })
    } finally {
      window.setTimeout(() => {
        locatingFocus.value = false
      }, 600)
    }
  },
  { immediate: true }
)

type ActiveBoardStickySnapshot = {
  inlineScrollTop: number | null
  isSticky: boolean
}

/**
 * DOM reads for the sticky board pill. Kept apart from the ref writes so a
 * scroll pass can finish every layout read before it writes anything.
 */
function readActiveBoardStickySnapshot(): ActiveBoardStickySnapshot {
  const el = scroller.value
  const board = activeBoard.value
  if (!el || !board) return { inlineScrollTop: null, isSticky: false }

  const inline = el.querySelector(
    `[data-active-parent-board-inline="${CSS.escape(board.storeKey)}"]`
  ) as HTMLElement | null
  // No inline board in the DOM keeps the previous offset, as before.
  const inlineScrollTop = inline
    ? inline.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop
    : activeBoardInlineScrollTop.value
  return {
    inlineScrollTop,
    isSticky: shouldStickActiveTaskBoard(el.scrollTop, inlineScrollTop, true)
  }
}

function applyActiveBoardStickySnapshot(snapshot: ActiveBoardStickySnapshot) {
  activeBoardInlineScrollTop.value = snapshot.inlineScrollTop
  activeBoardIsSticky.value = snapshot.isSticky
}

function updateActiveBoardStickyState() {
  applyActiveBoardStickySnapshot(readActiveBoardStickySnapshot())
}

async function loadOlderWithScrollAnchor() {
  const el = scroller.value
  if (!el || locatingFocus.value) return
  // Heal a stale store flag (no in-flight request) so the button is not stuck.
  chat.clearStuckOlderLoading()
  const page = currentMessagePage.value
  // Strict serial: local lock OR store lock — previous page must fully finish
  // (IPC + prepend + scroll settle) before another load can start.
  if (page?.loadingOlder || page?.loadingNewer || olderLoadInFlight || newerLoadInFlight) {
    return
  }
  // Missing page: still call loadOlderMessages so it can rebuild the baseline.
  // hasMoreOlder === false is the only hard stop (then the pull hint can show).
  if (page && page.hasMoreOlder === false) return

  olderLoadInFlight = true
  // Disarm auto-prefetch until the user leaves the top band.
  olderPrefetchArmed = false
  followOutput = false
  const anchor = captureVisibleTurnAnchor()
  markProgrammaticScroll()
  try {
    // The store load (IPC + prepend) is the heavy part; the multi-frame scroll
    // settle below is left unmarked so it cannot mask other operations.
    const perf = renderPerfEnabled()
    if (perf) beginPerfActivity(PERF_ACTIVITY_LOAD_OLDER)
    const added = await chat.loadOlderMessages()
    if (perf) endPerfActivity(PERF_ACTIVITY_LOAD_OLDER)
    if (!added) return
    // Remeasured prepended rows change totalSize over several frames; re-pin
    // the same turn id + viewport offset each frame (not scrollHeight delta).
    for (let i = 0; i < LOAD_OLDER_SETTLE_FRAMES; i += 1) {
      await nextTick()
      await nextAnimationFrame()
      markProgrammaticScroll()
      if (!restoreVisibleTurnAnchor(anchor)) break
    }
    console.info('[MessageList] restored scroll after older page', {
      turnId: anchor?.turnId,
      offsetPx: anchor?.offsetPx,
      scrollTop: scroller.value?.scrollTop
    })
  } finally {
    // Only release the lock after settle — prevents cascading loads while
    // height/scroll are still catching up.
    olderLoadInFlight = false
    markProgrammaticScroll()
  }
}

/** Snapshot the topmost visible turn so prepend/trim can re-pin the viewport. */
function captureVisibleTurnAnchor(): MessageListScrollAnchor | null {
  const el = scroller.value
  const firstRow = virtualRows.value[0]
  if (!el || !firstRow) return null
  const turn = conversationTurns.value[firstRow.index]
  if (!turn) return null
  const turnEl = el.querySelector(
    `[data-turn-id="${CSS.escape(turn.id)}"]`
  ) as HTMLElement | null
  if (turnEl) {
    return {
      turnId: turn.id,
      offsetPx: turnOffsetInScroller(el, turnEl)
    }
  }
  // Fallback when the row exists in the virtual window but DOM is not ready.
  return {
    turnId: turn.id,
    offsetPx: firstRow.start - el.scrollTop
  }
}

/** Re-apply a captured turn anchor after the virtualizer layout changes. */
function restoreVisibleTurnAnchor(anchor: MessageListScrollAnchor | null): boolean {
  const el = scroller.value
  if (!el || !anchor) return false
  const idx = conversationTurns.value.findIndex(turn => turn.id === anchor.turnId)
  if (idx < 0) {
    console.warn('[MessageList] scroll anchor turn missing after layout change', anchor.turnId)
    return false
  }
  const offsetPair = rowVirtualizer.value.getOffsetForIndex(idx, 'start')
  if (!offsetPair) {
    rowVirtualizer.value.scrollToIndex(idx, { align: 'start', behavior: 'auto' })
    lastScrollTop = el.scrollTop
    return true
  }
  const [turnStartPx] = offsetPair
  el.scrollTop = scrollTopForAnchor(turnStartPx, anchor.offsetPx)
  lastScrollTop = el.scrollTop
  return true
}

function maybePrefetchOlder(scrollingUp: boolean, scrollTop: number) {
  const el = scroller.value
  if (!el || isProgrammaticScroll() || locatingFocus.value) return
  if (olderLoadInFlight || newerLoadInFlight || currentMessagePage.value?.loadingOlder) return
  const atTop = scrollTop <= LOAD_OLDER_TOP_PX
  if (shouldRearmOlderPrefetch(scrollTop)) {
    olderPrefetchArmed = true
  }
  if (!shouldAutoPrefetchOlderOnScroll({ atTop, scrollingUp, armed: olderPrefetchArmed })) return
  void loadOlderWithScrollAnchor()
}

/** Append newer turns below the around window without jumping the viewport. */
async function loadNewerWithoutFollow() {
  const page = currentMessagePage.value
  if (!page?.hasMoreNewer || page.loadingNewer || page.loadingOlder || newerLoadInFlight || olderLoadInFlight) {
    return
  }
  if (locatingFocus.value) return
  chat.clearStuckNewerLoading()
  newerLoadInFlight = true
  newerPrefetchArmed = false
  followOutput = false
  try {
    const perf = renderPerfEnabled()
    if (perf) beginPerfActivity(PERF_ACTIVITY_LOAD_NEWER)
    const added = await chat.loadNewerMessages()
    if (perf) endPerfActivity(PERF_ACTIVITY_LOAD_NEWER)
    if (added) {
      console.info('[MessageList] appended newer page without follow')
    }
  } finally {
    newerLoadInFlight = false
  }
}

function maybePrefetchNewer(scrollingDown: boolean, distance: number) {
  const el = scroller.value
  if (!el || isProgrammaticScroll() || locatingFocus.value) return
  if (newerLoadInFlight || olderLoadInFlight || currentMessagePage.value?.loadingNewer) return
  if (chat.isCurrentConversationHydrating) return
  const atBottomBand = distance <= LOAD_NEWER_BOTTOM_PX
  if (!atBottomBand && distance > LOAD_NEWER_LEAVE_BOTTOM_PX) {
    newerPrefetchArmed = true
  }
  if (!atBottomBand || !scrollingDown || !newerPrefetchArmed) return
  void loadNewerWithoutFollow()
}

/**
 * Jump button / re-open without focus: if the loaded window is not the real
 * tail, replace it with the latest turns, then stick to bottom.
 * Search locate owns scroll on the same frame — skip this when pending focus.
 */
async function jumpToLatest() {
  const convId = chat.currentId?.trim()
  const page = currentMessagePage.value
  const needsTail =
    Boolean(convId)
    && conversationNeedsTailReload(
      Boolean(page?.hasMoreNewer),
      chat.current?.messages ?? [],
      page?.newestPosition
    )
  if (needsTail && convId) {
    if (tailJumpInFlight) {
      toBottom({ settle: true })
      return
    }
    tailJumpInFlight = true
    markProgrammaticScroll()
    try {
      await chat.ensureMessagesLoaded(convId, { force: true })
      await nextTick()
    } finally {
      tailJumpInFlight = false
      markProgrammaticScroll()
    }
  }
  toBottom({ settle: true })
}

/** Ids of the user messages inside the virtual viewport, in row order. */
function visibleUserMessageIds(): string[] {
  const ids: string[] = []
  const turns = conversationTurns.value
  for (const row of virtualRows.value) {
    const turn = turns[row.index]
    if (!turn) continue
    for (const entry of turn.entries) {
      if (entry.type !== 'message' || entry.message.role !== 'user') continue
      ids.push(entry.message.id)
    }
  }
  return ids
}

/** Stamp every user message currently inside the virtual viewport as "viewed". */
function stampVisibleUserMessagesViewed() {
  const convId = chat.currentId?.trim()
  if (!convId) return
  viewedStamps.apply(convId, visibleUserMessageIds(), id => {
    chat.markUserMessageViewed(convId, id)
  })
}

function updateVisibleNavMessage() {
  const el = scroller.value
  if (!el) return
  const nav = readVisibleNavMessageId(readScrollMetrics(el))
  if (nav) chat.setVisibleNavMessageId(nav.id)
}

/**
 * Nav marker for an already-read scroller snapshot, or null when the update
 * does not apply (locating a search hit, empty transcript). Performs no writes.
 */
function readVisibleNavMessageId(metrics: ScrollMetrics): { id: string | null } | null {
  if (locatingFocus.value) return null
  const turns = conversationTurns.value
  const rows = virtualRows.value
  if (rows.length === 0 || turns.length === 0) return null
  const marker = metrics.scrollTop + Math.min(72, Math.max(24, metrics.clientHeight * 0.18))
  let markerTurnId: string | null = null
  for (const row of rows) {
    if (row.start > marker) break
    const turn = turns[row.index]
    if (turn && !turn.id.startsWith('prelude-')) markerTurnId = turn.id
  }
  if (!markerTurnId) {
    const first = turns[rows[0]!.index]
    if (first && !first.id.startsWith('prelude-')) markerTurnId = first.id
  }
  let lastLoadedTurnId: string | null = null
  for (let i = turns.length - 1; i >= 0; i--) {
    const id = turns[i]!.id
    if (!id.startsWith('prelude-')) {
      lastLoadedTurnId = id
      break
    }
  }
  return {
    id: conversationNavVisibleMessageId({
      atBottom: metrics.distanceFromBottom <= ATTACH_BOTTOM_PX,
      lastLoadedTurnId,
      markerTurnId
    })
  }
}

/** Cheap guards for a scroll-driven history trim — no DOM reads. */
function canTrimConversationHistory(): boolean {
  const convId = chat.currentId?.trim()
  if (!convId || locatingFocus.value || isProgrammaticScroll()) return false
  if (olderLoadInFlight || newerLoadInFlight) return false
  return Date.now() - lastHistoryTrimAt >= TRIM_HISTORY_COOLDOWN_MS
}

/**
 * Release old in-memory history of the *current* conversation when user
 * messages above the viewport have not been viewed within the stale window.
 * SQLite keeps the rows; scrolling back up near the top reloads them through
 * `loadOlderMessages` because `oldestPosition` was advanced.
 *
 * @param anchor — viewport anchor the caller already read; `undefined`
 *   captures it here (interval timer path).
 */
function maybeTrimConversationHistory(anchor?: MessageListScrollAnchor | null) {
  const convId = chat.currentId?.trim()
  if (!convId || !canTrimConversationHistory()) return
  const resolvedAnchor = anchor === undefined ? captureVisibleTurnAnchor() : anchor
  // The store call is the heavy part: dropping rows and moving the paging
  // cursor. The async anchor restore below spans frames and is left unmarked.
  const perf = renderPerfEnabled()
  if (perf) beginPerfActivity(PERF_ACTIVITY_TRIM_HISTORY)
  const removed = chat.trimConversationHistory(convId)
  if (perf) endPerfActivity(PERF_ACTIVITY_TRIM_HISTORY)
  lastHistoryTrimAt = Date.now()
  if (removed > 0 && resolvedAnchor) {
    // Rows above the viewport were dropped; re-pin the same turn + offset.
    void (async () => {
      await nextTick()
      await nextAnimationFrame()
      restoreVisibleTurnAnchor(resolvedAnchor)
    })()
  }
}

function onScroll(_event: Event) {
  scrollPass.schedule()
}

/**
 * Perf-instrumented entry point for the scroll-pass scheduler. Reads the enabled
 * flag once — like every other instrumented call site — so the pass body itself
 * stays branch-free, and times the pass as `ms:scrollPass`, the denominator that
 * makes the other costs comparable per 1000 px scrolled.
 */
function runScrollPass() {
  if (!renderPerfEnabled()) {
    runScrollPassBody(false, 0)
    return
  }
  const startedAt = performance.now()
  runScrollPassBody(true, startedAt)
  record(PERF_MS_SCROLL_PASS, performance.now() - startedAt)
}

/**
 * One scroll pass per animation frame. Every scroller read happens up front so
 * the reactive / store writes below never interleave with a layout read.
 *
 * `perf` is the caller's single boolean check, passed down instead of read again:
 * with the HUD on, the pass is split at that read/write boundary into
 * `ms:scrollPass:read` and `ms:scrollPass:write`, because the read half is the one
 * that forces layout. The split costs two `performance.now()` calls and nothing
 * else — `passStartedAt` is the whole-pass timestamp the caller already took, so
 * the read phase needs no timestamp of its own, and nothing is timed while off.
 */
function runScrollPassBody(perf: boolean, passStartedAt: number) {
  const el = scroller.value
  const metrics = el ? readScrollMetrics(el) : null
  const scrollTop = metrics?.scrollTop ?? 0
  const distance = metrics?.distanceFromBottom ?? 0
  const scrollingUp = el != null && scrollTop < lastScrollTop - 1
  const scrollingDown = el != null && scrollTop > lastScrollTop + 1
  const board = readActiveBoardStickySnapshot()
  const holeBlocksFollow = holeWindowBlocksFollow()
  const nav = metrics ? readVisibleNavMessageId(metrics) : null
  const trimEligible = canTrimConversationHistory()
  const trimAnchor = trimEligible ? captureVisibleTurnAnchor() : null

  // End of the read phase — everything above may force layout, nothing below
  // reads the DOM.
  const readEndedAt = perf ? performance.now() : 0
  if (perf) record(PERF_MS_SCROLL_PASS_READ, readEndedAt - passStartedAt)

  if (el && scrollTop > 2 && noOlderPullPx.value > 0) {
    releaseNoOlderPull()
  }
  if (!isProgrammaticScroll()) {
    followOutput = nextFollowOutputAfterScroll({
      followOutput,
      distanceFromBottom: distance,
      scrollingUp,
      attachPx: ATTACH_BOTTOM_PX,
      detachPx: DETACH_BOTTOM_PX
    })
    // Loaded bottom of an around window is not the transcript tail.
    if (holeBlocksFollow) followOutput = false
  }
  showScrollButton.value = !followOutput || holeBlocksFollow
  applyActiveBoardStickySnapshot(board)
  maybePrefetchOlder(scrollingUp, scrollTop)
  maybePrefetchNewer(scrollingDown, distance)
  if (el) {
    // |ΔscrollTop| of this pass: the HUD's denominator for its per-1000-px
    // costs. One boolean read while the HUD is off (see recordScrollDistance).
    recordScrollDistance(scrollTop - lastScrollTop)
    lastScrollTop = scrollTop
  }
  stampVisibleUserMessagesViewed()
  if (nav) chat.setVisibleNavMessageId(nav.id)
  if (trimEligible) maybeTrimConversationHistory(trimAnchor)
  if (perf) record(PERF_MS_SCROLL_PASS_WRITE, performance.now() - readEndedAt)
}

function isTaskBoardTerminal(status: string | undefined): boolean {
  const s = (status ?? '').trim()
  return s === 'completed' || s === 'failed'
}

function visibleToolsForMessage(message: ChatMessage, toolCalls: ToolCall[]): ToolCall[] {
  const ui = uiForMessageAgent(message.agentId, message.agentName, settings.settings, agentsCatalog.value)
  if (!ui.showToolCalls) return []
  return visibleToolCalls(
    toolCalls,
    ui.hideToolNames,
    ui.showSidecarToolCalls === true,
    ui.showNonSidecarToolCalls !== false
  )
}

function visibleToolsForGroups(groups: ToolRunGroup[]): ToolCall[] {
  return groups.flatMap(group => visibleToolsForMessage(group.message, group.toolCalls))
}

type ToolRunAssistantProps = {
  /** Live host message from the store — keeps thoughts/content/status reactive. */
  message: ChatMessage
  /** Tools merged across the coalesced rounds. */
  toolCalls: ToolCall[]
  /** Sub-agent traces merged across the coalesced rounds. */
  agentTrace?: ChatMessage['agentTrace']
}

/** Merge tools + agentTrace for the tool-run host without copying the host message. */
function buildToolRunAssistantProps(groups: ToolRunGroup[]): ToolRunAssistantProps | null {
  const message = toolRunHostMessage(groups)
  if (!message) return null
  const toolCalls = visibleToolsForGroups(groups)
  const tracesById = new Map<string, NonNullable<ChatMessage['agentTrace']>[number]>()
  for (const group of groups) {
    for (const trace of group.message.agentTrace ?? []) {
      if ((trace.depth ?? 0) <= 0) continue
      tracesById.set(trace.id, trace)
    }
  }
  const agentTrace = tracesById.size > 0 ? rootTracesOf([...tracesById.values()]) : message.agentTrace
  return { message, toolCalls, agentTrace }
}

/**
 * Template-facing wrapper around {@link buildToolRunAssistantProps}.
 *
 * The template calls this once per tool-run block per render, so the perf HUD
 * counts the calls and their cost (fresh object per render is a jank suspect).
 * While the HUD is off this is one boolean check plus a direct call — no closure.
 */
function toolRunAssistantMessage(groups: ToolRunGroup[]): ToolRunAssistantProps | null {
  if (!renderPerfEnabled()) return buildToolRunAssistantProps(groups)
  const startedAt = performance.now()
  const view = buildToolRunAssistantProps(groups)
  record('ms:toolRunAssistantMessage', performance.now() - startedAt)
  bump('call:toolRunAssistantMessage')
  return view
}

function toolRunBlockKey(block: ReturnType<typeof coalesceToolRunItems>[number]): string {
  if (block.kind === 'glue') return `glue-${block.message.id}`
  return `tools-${block.groups.map(group => group.id).join('|')}`
}

function groupsHighlightClass(groups: ToolRunGroup[]): string {
  if (groups.some(group => messageIdIsActiveSearchMatch(group.message.id))) {
    return 'rounded-xl ring-2 ring-accent/60 bg-accent/10 transition-colors'
  }
  if (groups.some(group => messageIdIsFocusHighlight(group.message.id))) {
    return 'rounded-xl ring-2 ring-accent/60 bg-accent/10 transition-colors'
  }
  if (groups.some(group => messageIdIsSearchMatch(group.message.id))) {
    return 'rounded-xl bg-accent/5 transition-colors'
  }
  return ''
}

/**
 * Completed-turn structure cache (non-reactive on purpose).
 * Updating a ref inside this computed would retrigger itself.
 */
let layoutCacheHold: MessageListLayoutCache | null = null

/**
 * Shared structure deps for the layout builder and the per-turn spawn plan cache.
 * Same fingerprint source on purpose: a turn the layout reuses must key its cached
 * spawn plan off exactly the fields the layout treated as unchanged.
 */
const layoutDeps: FlattenDeps = {
  boardsForMessage: messageId => chat.parentBoardsBoundToMessage(chat.currentId, messageId),
  visibleToolCallsFor: message => visibleToolsForMessage(message, message.toolCalls ?? []),
  // Glue rows used to render a text preview gated on a removed debug setting.
  // They now only keep consecutive tool cards in one block, so nothing to show.
  shouldShowGlue: () => false
}

/**
 * Per-turn spawn plan pass state (non-reactive on purpose — a ref write inside the
 * computed would retrigger itself).
 *
 * `spawnPlanPass` holds one entry per turn: the guard inputs it was computed from
 * (turn object identity, expansion, per-anchor scoped structure revisions), the cache
 * key and the plan object itself. A turn whose guard still matches is skipped
 * **entirely** — no pending rebuild, no fingerprint, no plan build — so one spawn's
 * shape event costs O(turns) integer reads instead of a fingerprint over every lead
 * message and every scoped row.
 *
 * `spawnPlanPassOut` is the Map handed out last time. When no turn's plan moved the
 * pass returns that *same* Map, so nothing reading `turnSpawnPlans.value` (the list
 * render, every row's memo vector) is invalidated.
 */
type SpawnPlanPassEntry = {
  turnRef: unknown
  expanded: boolean
  anchorIds: string[]
  anchorRevs: number[]
  anchorlessEpoch: number
  key: string
  plan: TurnSpawnPlan
  messages: ChatMessage[]
}
let spawnPlanPass = new Map<string, SpawnPlanPassEntry>()
let spawnPlanPassOut: Map<string, TurnSpawnPlan> | null = null
let spawnPlanPassConv = ''
/**
 * Scoped-structure signals the last pass observed. `bumpStructureRevision` moves the
 * conversation counter **and** the anchor axis together (and the anchor-less events move
 * the epoch), so an unchanged triple proves no anchor revision can have moved: the pass
 * may then skip every per-anchor revision read and judge a turn by object identity plus
 * its collapse projection alone.
 */
let spawnPlanPassScopedRevision = -1
let spawnPlanPassScopedMembership = -1
let spawnPlanPassAnchorlessEpoch = -1

const messageListLayout = computed(() => {
  void chat.taskBoards
  void settings.settings
  void agentsCatalog.value
  // The marker sits on the computed body itself, not on a caller that merely
  // precedes it: rebuilding the whole page window is the operation.
  const perf = renderPerfEnabled()
  if (perf) beginPerfActivity(PERF_ACTIVITY_LAYOUT_REBUILD)
  const result = buildMessageListLayout({
    conversationId: chat.currentId,
    messages: pageWindowMessages.value,
    deps: layoutDeps,
    cache: layoutCacheHold,
    collapseActiveTurns: settings.userSettings.collapseProcessByDefault === true
  })
  if (perf) endPerfActivity(PERF_ACTIVITY_LAYOUT_REBUILD)
  layoutCacheHold = result.cache
  return result
})

const flatMessages = computed(() => messageListLayout.value.entries)
const conversationTurns = computed(() => {
  const state = chat.contextCompressing
  const label = contextCompressingLabel.value
  if (!state || !label) return messageListLayout.value.turns
  return insertContextCompressingMarker(
    messageListLayout.value.turns,
    state.insertBeforeMessageId,
    state.messageId,
    label
  )
})

const activeBoard = computed(() => flatMessages.value.find(
  (entry): entry is Extract<FlatEntry, { type: 'task_board' }> =>
    entry.type === 'task_board' && entry.isActive && !isTaskBoardTerminal(entry.document.meta?.status)
) ?? null)

const expandedTurnIds = ref<Set<string>>(new Set())
const manuallyCollapsedTurnIds = ref<Set<string>>(new Set())
const expandedChangeTurnIds = ref<Set<string>>(new Set())
const collapsedChangeTurnIds = ref<Set<string>>(new Set())

function snapshotTurnExpandUiState(): TurnExpandUiState {
  return {
    expandedTurnIds: expandedTurnIds.value,
    manuallyCollapsedTurnIds: manuallyCollapsedTurnIds.value,
    expandedChangeTurnIds: expandedChangeTurnIds.value,
    collapsedChangeTurnIds: collapsedChangeTurnIds.value
  }
}

function applyTurnExpandUiState(state: TurnExpandUiState): void {
  expandedTurnIds.value = new Set(state.expandedTurnIds)
  manuallyCollapsedTurnIds.value = new Set(state.manuallyCollapsedTurnIds)
  expandedChangeTurnIds.value = new Set(state.expandedChangeTurnIds)
  collapsedChangeTurnIds.value = new Set(state.collapsedChangeTurnIds)
}

/** Write-through so refresh keeps overrides without needing a conversation switch. */
function persistTurnExpandUiState(): void {
  turnExpandSession.save(snapshotTurnExpandUiState())
}
const leadTurnStarts = computed(() => {
  const list = pageWindowMessages.value
  if (!list.length) return []
  return collectLeadTurnStarts(list)
})

// Must be initialized before `frozenTurnFileChanges`: that computed (and its
// persist watch) reads this cache on first evaluation. Declaring it later
// throws TDZ on MessageList mount/remount and leaves an empty comment vnode
// (blank main pane while store messages are fine).
let activeFileChangesCache: {
  turnId: string
  settleKey: string
  files: FileChangeSummary[]
  mergedToolIds: Set<string>
} = { turnId: '', settleKey: '', files: [], mergedToolIds: new Set() }

let frozenFileChangesCache: FrozenFileChangesCache | null = null

const extraScopedForWindow = computed(() => {
  const convId = chat.currentId
  if (!convId) return [] as ChatMessage[]
  // Perf HUD: single boolean read when off, no closure allocated either way.
  const perf = renderPerfEnabled()
  const startedAt = perf ? performance.now() : 0
  const anchorIds = pageWindowMessages.value.map(m => m.id)
  void chat.getScopedMembershipSignal(convId)
  for (const spawnId of chat.scopedSpawnIdsForAnchors(convId, anchorIds)) {
    void chat.getSubAgentLiveSignal(spawnId)
  }
  const rows = chat.scopedRowsForAnchors(convId, anchorIds)
  if (perf) record('ms:extraScopedForWindow', performance.now() - startedAt)
  return rows
})

/** Latest lead turn still running → do not freeze it yet. */
const freezeThroughLastLeadTurn = computed(() => {
  const starts = leadTurnStarts.value
  if (!starts.length) return false
  const lastId = starts[starts.length - 1]!.turnId
  const turn = messageListLayout.value.turns.find(t => t.id === lastId)
  return !turn || turn.state !== 'active'
})

const frozenTurnFileChanges = computed(() => {
  const starts = leadTurnStarts.value
  const freezeThroughLast = freezeThroughLastLeadTurn.value
  const prev = frozenFileChangesCache
  if (prev && prev.key === closedLeadTurnsKey(starts, freezeThroughLast)) return prev.map
  const list = pageWindowMessages.value
  // Freeze before active cache switches away from a turn that just closed.
  frozenFileChangesCache = frozenFileChangesFromStarts(
    list,
    starts,
    prev,
    extraScopedForWindow.value,
    activeFileChangesCache.turnId ? activeFileChangesCache : null,
    freezeThroughLast
  )
  return frozenFileChangesCache.map
})

/** Persist UI-frozen footer rows once per turn (same list the user sees). */
const persistedFrozenSummaryKeys = new Set<string>()

watch(
  () => {
    const convId = chat.currentId?.trim() ?? ''
    const frozen = frozenTurnFileChanges.value
    const parts: string[] = []
    for (const [turnId, files] of frozen) {
      if (files.length) parts.push(`${turnId}:${files.length}`)
    }
    return `${convId}\0${parts.join('\0')}`
  },
  () => {
    const convId = chat.currentId?.trim()
    if (!convId) return
    const frozen = frozenTurnFileChanges.value
    for (const [turnId, files] of frozen) {
      if (!files.length) continue
      const key = `${convId}:${turnId}`
      if (persistedFrozenSummaryKeys.has(key)) continue
      persistedFrozenSummaryKeys.add(key)
      const payload = files.map(file => ({
        path: file.path,
        relPath: file.relPath,
        kind: file.kind,
        adds: file.adds,
        dels: file.dels
      }))
      void saveTurnFileChanges(convId, turnId, payload).then(
        () => {
          console.info('[turnFileChanges] saved frozen summary', convId, turnId, payload.length)
        },
        error => {
          persistedFrozenSummaryKeys.delete(key)
          console.warn('[turnFileChanges] save_turn_file_changes failed', convId, turnId, error)
        }
      )
    }
  }
)

/** Disk summary hydrate for closed turns whose message/scoped scan is empty (reload). */
const hydratedTurnFileChanges = ref(new Map<string, FileChangeSummary[]>())
const hydrateAttemptedTurnKeys = new Set<string>()
let hydrateRequestSeq = 0

function clearTurnFileHydrateState() {
  hydratedTurnFileChanges.value = new Map()
  hydrateAttemptedTurnKeys.clear()
  hydrateRequestSeq += 1
  persistedFrozenSummaryKeys.clear()
}

function closedTurnIdsNeedingHydrate(): string[] {
  const starts = leadTurnStarts.value
  if (!starts.length) return []
  const freezeThroughLast = freezeThroughLastLeadTurn.value
  const closedCount = freezeThroughLast ? starts.length : Math.max(0, starts.length - 1)
  const frozen = frozenTurnFileChanges.value
  const hydrated = hydratedTurnFileChanges.value
  const out: string[] = []
  for (let i = 0; i < closedCount; i++) {
    const turnId = starts[i]!.turnId
    if (frozen.get(turnId)?.length) continue
    if (hydrated.get(turnId)?.length) continue
    out.push(turnId)
  }
  return out
}

watch(
  () => {
    const convId = chat.currentId?.trim() ?? ''
    const missing = closedTurnIdsNeedingHydrate()
    return `${convId}\0${missing.join('\0')}`
  },
  async () => {
    const convId = chat.currentId?.trim()
    if (!convId) return
    const missing = closedTurnIdsNeedingHydrate().filter(turnId => {
      const key = `${convId}:${turnId}`
      if (hydrateAttemptedTurnKeys.has(key)) return false
      hydrateAttemptedTurnKeys.add(key)
      return true
    })
    if (!missing.length) return
    const seq = ++hydrateRequestSeq
    try {
      const rows = await listTurnFileChanges(convId, missing)
      if (seq !== hydrateRequestSeq || chat.currentId?.trim() !== convId) return
      if (!rows.length) return
      const next = new Map(hydratedTurnFileChanges.value)
      let changed = false
      for (const row of rows) {
        const turnId = row.turnId?.trim()
        if (!turnId) continue
        if (frozenTurnFileChanges.value.get(turnId)?.length) continue
        const files = fileSummariesFromTurnChangeEntries(row.files ?? [])
        if (!files.length) continue
        next.set(turnId, files)
        changed = true
      }
      if (changed) {
        console.info(
          '[turnFileChanges] hydrated from baseline index',
          convId,
          [...next.keys()].filter(id => missing.includes(id))
        )
        hydratedTurnFileChanges.value = next
      }
    } catch (error) {
      console.warn('[turnFileChanges] list_turn_file_changes failed', convId, missing, error)
    }
  }
)

/** Latest turn: add a file as soon as its edit/write succeeds. */
const activeTurnFileChanges = computed(() => {
  void messageListLayout.value
  // Ensure closed turns freeze against the previous active cache first.
  void frozenTurnFileChanges.value
  const list = pageWindowMessages.value
  const last = leadTurnStarts.value[leadTurnStarts.value.length - 1]
  if (!last) {
    return {
      turnId: '',
      settleKey: '',
      files: [] as FileChangeSummary[],
      mergedToolIds: new Set<string>()
    }
  }
  // Finished last turn is already in frozen (freezeThroughLast); do not keep a
  // parallel active cache that would fight hydrate / eviction emptiness.
  if (freezeThroughLastLeadTurn.value) {
    activeFileChangesCache = {
      turnId: '',
      settleKey: '',
      files: [],
      mergedToolIds: new Set()
    }
    return activeFileChangesCache
  }
  activeFileChangesCache = resolveActiveTurnFileChanges(
    list,
    last.turnId,
    last.start,
    activeFileChangesCache.turnId ? activeFileChangesCache : null,
    extraScopedForWindow.value
  )
  return activeFileChangesCache
})

let mergedTurnFileChangesCache: {
  frozen: Map<string, FileChangeSummary[]>
  active: {
    turnId: string
    settleKey: string
    files: FileChangeSummary[]
    mergedToolIds: Set<string>
  }
  hydrated: Map<string, FileChangeSummary[]>
  map: Map<string, FileChangeSummary[]>
} | null = null

const turnFileChanges = computed(() => {
  const frozen = frozenTurnFileChanges.value
  const active = activeTurnFileChanges.value
  const hydrated = hydratedTurnFileChanges.value
  if (
    mergedTurnFileChangesCache
    && mergedTurnFileChangesCache.frozen === frozen
    && mergedTurnFileChangesCache.active === active
    && mergedTurnFileChangesCache.hydrated === hydrated
  ) {
    return mergedTurnFileChangesCache.map
  }
  const out = new Map(hydrated)
  for (const [turnId, files] of frozen) {
    if (files.length) out.set(turnId, files)
  }
  if (active.files.length) out.set(active.turnId, active.files)
  mergedTurnFileChangesCache = { frozen, active, hydrated, map: out }
  return out
})

// Live ticking clock for the running turn's elapsed label. The interval runs
// only while at least one turn is still active; otherwise nothing re-renders.
// (With collapseProcessByDefault off, active turns have hiddenCount 0 so the
// chip is absent mid-run — same as before that setting existed.)
const nowTick = ref(Date.now())
let elapsedTicker: ReturnType<typeof setInterval> | null = null
const hasActiveConversationTurn = computed(() =>
  conversationTurns.value.some(turn => turn.state === 'active')
)
watch(hasActiveConversationTurn, active => {
  if (active && elapsedTicker == null) {
    nowTick.value = Date.now()
    elapsedTicker = setInterval(() => {
      nowTick.value = Date.now()
    }, 1000)
  } else if (!active && elapsedTicker != null) {
    clearInterval(elapsedTicker)
    elapsedTicker = null
  }
  // Collapse chip may render before store reconcile re-arms memory timing
  // (refresh / SSE). Seed from the active turn's user createdAt so the 1s
  // ticker has a real startedAt instead of a static createdAt span.
  if (active) {
    const conversationId = chat.currentId?.trim()
    if (conversationId) {
      const turn = conversationTurns.value.find(item => item.state === 'active')
      if (turn) {
        const { userCreatedAt } = turnMessageCreatedAtSpan(pageWindowMessages.value, turn.id)
        if (userCreatedAt != null) {
          ensureActiveTurnTiming(conversationId, turn.id, userCreatedAt)
        }
      }
    }
  }
}, { immediate: true })

function onElapsedVisibilityChange() {
  if (document.visibilityState !== 'visible') return
  // Browsers throttle background timers; catch up the chip when the tab returns.
  if (hasActiveConversationTurn.value) {
    nowTick.value = Date.now()
  }
}

function stopElapsedTicker() {
  if (elapsedTicker != null) {
    clearInterval(elapsedTicker)
    elapsedTicker = null
  }
  document.removeEventListener('visibilitychange', onElapsedVisibilityChange)
}

/**
 * The failure strip belongs to the turn that failed. It renders only while that
 * turn is still the last one, so a late `Error` for an older run cannot surface
 * under a newer turn.
 */
const runErrorForLastTurn = computed(() => {
  const err = chat.runError
  if (!err) return null
  const anchor = err.userMessageId.trim()
  // No user anchor (cron / webhook run): there is no later turn to confuse it with.
  if (!anchor) return err
  const turns = conversationTurns.value
  const last = turns[turns.length - 1]
  return last?.id === anchor ? err : null
})

/**
 * The strip is appended after the virtual rows, so it lands below the fold.
 * Reveal it when the reader is following output — but never yank the viewport
 * away from someone who scrolled up to read history.
 */
watch(
  () => runErrorForLastTurn.value?.text ?? null,
  text => {
    if (!text) return
    if (!shouldFollowOutput()) return
    void nextTick(() => {
      stickScrollerToBottom()
    })
  }
)

function turnIsExpanded(turnId: string): boolean {
  if (manuallyCollapsedTurnIds.value.has(turnId)) return false
  return expandedTurnIds.value.has(turnId)
    || (!settings.userSettings.collapseProcessByDefault && shouldAutoExpandTurn(conversationTurns.value, turnId))
}

function turnHasTaskBoard(turn: (typeof conversationTurns.value)[number]): boolean {
  return turn.entries.some(entry => entry.type === 'task_board')
}

const parentTaskBoardShellClass = 'task-board-sticky chat-column flex w-full justify-end py-1'

function resizeTurnRow(turnId: string) {
  const turnIndex = conversationTurns.value.findIndex(turn => turn.id === turnId)
  if (turnIndex < 0 || !scroller.value) return
  const row = scroller.value.querySelector(
    `[data-turn-id="${CSS.escape(turnId)}"]`
  ) as HTMLElement | null
  if (!row) return
  // Preserve every neighboring measurement; resetting the cache shifts the viewport.
  rowVirtualizer.value.resizeItem(turnIndex, row.offsetHeight)
}

function changeSummaryExpanded(turnId: string): boolean {
  if (collapsedChangeTurnIds.value.has(turnId)) return false
  if (expandedChangeTurnIds.value.has(turnId)) return true
  const count = turnFileChanges.value.get(turnId)?.length ?? 0
  return count > 1 && count < 3
}

function toggleChangeSummary(turnId: string) {
  const expanded = new Set(expandedChangeTurnIds.value)
  const collapsed = new Set(collapsedChangeTurnIds.value)
  if (changeSummaryExpanded(turnId)) {
    expanded.delete(turnId)
    collapsed.add(turnId)
  } else {
    collapsed.delete(turnId)
    expanded.add(turnId)
  }
  expandedChangeTurnIds.value = expanded
  collapsedChangeTurnIds.value = collapsed
  persistTurnExpandUiState()
  void nextTick(() => resizeTurnRow(turnId))
}

function toggleTurn(turnId: string) {
  const expanded = new Set(expandedTurnIds.value)
  const collapsed = new Set(manuallyCollapsedTurnIds.value)
  if (turnIsExpanded(turnId)) {
    expanded.delete(turnId)
    collapsed.add(turnId)
  } else {
    collapsed.delete(turnId)
    expanded.add(turnId)
  }
  expandedTurnIds.value = expanded
  manuallyCollapsedTurnIds.value = collapsed
  persistTurnExpandUiState()
  void nextTick(() => resizeTurnRow(turnId))
}

function displayedTurnEntries(turn: (typeof conversationTurns.value)[number]): FlatEntry[] {
  return turnIsExpanded(turn.id) ? turn.entries : turn.collapsedEntries
}

/**
 * P1：每个回合一份「归属渲染计划」（子 agent 帧挂在哪张工单行下）。
 * - 树用**未投影**的 `turn.entries`：折叠不该改变归属；
 * - drawn 集用**投影后**的 `displayedTurnEntries(turn)`：被折叠藏起来的行不算「画出来了」。
 */
const turnSpawnPlans = computed(() => {
  // 失效依赖：scoped 存储的**结构**变化（行增删 / 工具状态 / 档案链接）+ spawn 成员增删。
  // 这里**不再**订阅 liveSignals：那是每个流式 chunk 都会动的高频信号，旧代码用
  // `getSubAgentLiveSignal('')`（空 key 永远不会被写入）订阅，靠的是 publishLive 整体替换
  // 外层槽位 —— 结果任何 spawn 的任何一个 token 都会重建全部回合的 plan。
  const convId = chat.currentId ?? ''
  // 触发器 + 快路径判据：这三个信号共同描述「scoped 结构有没有动」。store 的
  // `bumpStructureRevision` 同时抬会话计数器与锚点轴（无锚点事件抬 epoch），所以三者都没变
  // ⇒ 没有任何锚点版本号变过 ⇒ 这一趟不必逐回合去读 anchorRevs，只用回合对象身份 + 展开态
  // 判断复用即可（见下面 guard 里的 `scopedUntouched`）。
  const scopedRevision = chat.getScopedStructureRevision(convId)
  const scopedMembership = chat.getScopedMembershipSignal(convId)
  const turns = conversationTurns.value
  const anchorlessEpoch = chat.getScopedAnchorlessStructureEpoch()

  if (convId !== spawnPlanPassConv) {
    spawnPlanPass = new Map()
    spawnPlanPassOut = null
    spawnPlanPassConv = convId
    spawnPlanPassScopedRevision = -1
    spawnPlanPassScopedMembership = -1
    spawnPlanPassAnchorlessEpoch = -1
  }
  const scopedUntouched =
    scopedRevision === spawnPlanPassScopedRevision
    && scopedMembership === spawnPlanPassScopedMembership
    && anchorlessEpoch === spawnPlanPassAnchorlessEpoch

  const perf = renderPerfEnabled()
  const plansStartedAt = perf ? performance.now() : 0
  let fingerprintMs = 0
  let buildMs = 0

  const fresh: {
    id: string
    turn: (typeof turns)[number]
    expanded: boolean
    messages: ChatMessage[]
    extra: Map<string, ToolCall[]>
    drawn: Map<string, string[]>
  }[] = []
  const seedIds: string[] = []
  const nextPass = new Map<string, SpawnPlanPassEntry>()
  let reusedTurns = 0

  for (const turn of turns) {
    const expanded = turnIsExpanded(turn.id)
    const cached = spawnPlanPass.get(turn.id)
    // 便宜检查在前：回合对象身份与展开态只是两次比较，而 `anchorRevs` 要按该回合的消息数
    // 逐个读 store。scoped 三信号没动时后者整段跳过（见上面的 `scopedUntouched`）。
    const guardHit = cached
      && cached.anchorlessEpoch === anchorlessEpoch
      && (scopedUntouched
        ? cached.turnRef === turn && cached.expanded === expanded
        : turnSpawnGuardMatches(cached, {
            turnRef: turn,
            expanded,
            anchorRevs: cached.anchorIds.map(id =>
              chat.getScopedAnchorStructureRevision(convId, id)
            )
          }))
    if (guardHit) {
      // 这个回合的消息与它下面的 scoped 结构都没动：连指纹都不算，直接复用 plan 对象。
      nextPass.set(turn.id, cached)
      reusedTurns += 1
      bump('call:turnFingerprintSkipped')
      continue
    }

    const messages: ChatMessage[] = []
    const seen = new Set<string>()
    const extra = new Map<string, ToolCall[]>()
    const pushMessage = (msg: ChatMessage | null | undefined) => {
      if (!msg || seen.has(msg.id)) return
      seen.add(msg.id)
      messages.push(msg)
    }
    const pushExtra = (msg: ChatMessage, toolCalls: readonly ToolCall[]) => {
      const list = extra.get(msg.id)
      if (list) list.push(...toolCalls)
      else extra.set(msg.id, [...toolCalls])
    }
    for (const entry of turn.entries) {
      if (entry.type === 'message') {
        pushMessage(entry.message)
        for (const group of entry.trailingToolGroups ?? []) {
          pushMessage(group.message)
          pushExtra(group.message, group.toolCalls)
        }
        continue
      }
      if (entry.type === 'tool_run') {
        for (const block of coalesceToolRunItems(entry.items)) {
          if (block.kind === 'glue') continue
          for (const group of block.groups) pushMessage(group.message)
        }
      }
    }

    const drawnRowIdsByMessage = new Map<string, string[]>()
    const addDrawn = (messageId: string, rows: readonly ToolCall[]) => {
      const list = drawnRowIdsByMessage.get(messageId) ?? []
      for (const tc of rows) {
        const id = (tc.id ?? '').trim()
        if (id) list.push(id)
      }
      drawnRowIdsByMessage.set(messageId, list)
    }
    for (const entry of displayedTurnEntries(turn)) {
      if (entry.type === 'message') {
        const rows = visibleToolsForMessage(entry.message, entry.message.toolCalls ?? [])
        addDrawn(
          entry.message.id,
          entry.contentOnly
            ? rows.filter(tc =>
                isCollapsedSurfaceToolCall(tc)
                || (entry.tailAsk === true && isAskUserToolCall(tc))
              )
            : rows
        )
        for (const group of entry.trailingToolGroups ?? []) {
          addDrawn(group.message.id, visibleToolsForMessage(group.message, group.toolCalls))
        }
        continue
      }
      if (entry.type === 'tool_run') {
        for (const block of coalesceToolRunItems(entry.items)) {
          if (block.kind === 'glue') continue
          const host = toolRunHostMessage(block.groups)
          if (!host) continue
          addDrawn(host.id, visibleToolsForGroups(block.groups))
        }
      }
    }

    fresh.push({ id: turn.id, turn, expanded, messages, extra, drawn: drawnRowIdsByMessage })
  }

  // 只有真的需要重算某个回合时，才去铺闭包 / 分组：整趟纯 guard 命中时这两步也省掉。
  // seedIds 一并延后 —— 复用回合的消息 id 只在「确实有回合要重算」时才有用。
  if (fresh.length > 0) {
    for (const entry of nextPass.values()) {
      for (const message of entry.messages) seedIds.push(message.id)
    }
  }
  // 嵌套层的行锚在**父级行 id** 上（父 worker 的 scoped 行），只取一层会漏掉第 2 层及更深。
  const scopedRows = fresh.length > 0
    ? scopedRowClosure(seedIds, ids => chat.scopedRowsForAnchors(convId, ids))
    : []
  const rowsByAnchor = fresh.length > 0 ? groupScopedRowsByAnchor(scopedRows) : new Map<string, ChatMessage[]>()

  for (const entry of fresh) {
    // 回合结构指纹（消息 / 工具行状态 / 档案 / 任务板）+ **本回合自己**的 scoped 结构戳：
    // 二者都没动 → 复用同一个 plan 对象，子组件 prop 身份不变，不触发重渲染。
    // 旧实现把会话级 `structureRevision` 放进 key，于是任何一处子 agent 结构变化都会让
    // **每个**回合的 key 变化 → 每个回合重建 plan（新对象）→ 整个可见窗口重渲染，正好是
    // 「子 agent 启动那一刻卡死」。key 现在只含该回合真正读到的两样东西。
    if (perf) bump('call:turnFingerprinted')
    const fingerprintStart = perf ? performance.now() : 0
    const anchorIds = entry.messages.map(message => message.id)
    const fingerprint = turnSegmentFingerprint(
      entry.messages,
      0,
      entry.messages.length,
      layoutDeps
    )
    const scopedStamp = turnScopedStructureStamp(anchorIds, rowsByAnchor, layoutDeps)
    if (perf) fingerprintMs += performance.now() - fingerprintStart
    const key = turnSpawnPlanCacheKey(fingerprint, scopedStamp)
    const cached = spawnPlanPass.get(entry.id)
    let plan: TurnSpawnPlan
    if (cached && cached.key === key) {
      plan = cached.plan
    } else {
      const buildStart = perf ? performance.now() : 0
      plan = buildTurnSpawnPlan({
        messages: entry.messages,
        scopedRows,
        extraToolCallsByMessageId: entry.extra,
        drawnRowIdsByMessage: entry.drawn
      })
      if (perf) buildMs += performance.now() - buildStart
    }
    nextPass.set(entry.id, {
      turnRef: entry.turn,
      expanded: entry.expanded,
      anchorIds,
      anchorRevs: anchorIds.map(id => chat.getScopedAnchorStructureRevision(convId, id)),
      anchorlessEpoch,
      key,
      plan,
      messages: entry.messages
    })
  }

  if (perf) {
    record('ms:turnFingerprint', fingerprintMs)
    record('ms:buildTurnSpawnPlan', buildMs)
    record('ms:turnSpawnPlans', performance.now() - plansStartedAt)
  }
  // 记录本趟看到的 scoped 三信号：下一趟据此判断能不能走 O(1) 快路径。
  spawnPlanPassScopedRevision = scopedRevision
  spawnPlanPassScopedMembership = scopedMembership
  spawnPlanPassAnchorlessEpoch = anchorlessEpoch
  // Drop turns that left the window (conversation switch / compression trim).
  spawnPlanPass = nextPass

  const out = new Map<string, TurnSpawnPlan>()
  for (const turn of turns) {
    const entry = nextPass.get(turn.id)
    if (entry) out.set(turn.id, entry.plan)
  }
  if (out.size !== turns.length) {
    console.warn('[messageList] spawn plan pass missed turns', convId, out.size, turns.length)
  }
  if (reusedTurns === 0) {
    spawnPlanPassOut = out
    return out
  }
  // 至少有一个回合被复用：若整张表逐项与上次**同一个 plan 对象**，就把**同一个 Map** 交回去，
  // 这样 `turnSpawnPlans.value` 身份不变，列表渲染与每行的 memo 向量都不会被无谓失效。
  const prev = spawnPlanPassOut
  let unchanged = !!prev && prev.size === out.size
  if (unchanged) {
    for (const [id, plan] of out) {
      if (prev!.get(id) !== plan) {
        unchanged = false
        break
      }
    }
  }
  const result = unchanged ? prev! : out
  spawnPlanPassOut = result
  return result
})

/**
 * Stop caption for a turn the user cancelled. It lives on the turn, not on a
 * row: a row-anchored caption drifted to whichever assistant message happened
 * to be last, and keeping an empty shell around just to carry it replayed an
 * empty assistant turn to the model.
 */
function turnCancelledLabel(turnId: string): string {
  return turnStatus(chat.currentId, turnId) === 'cancelled' ? t('chat.stopped') : ''
}

function turnElapsedLabel(turnId: string): string {
  const conversationId = chat.currentId?.trim()
  // Running turn: render a live duration driven by the 1s ticker (reading
  // nowTick keeps the label reactive even when nothing else changes).
  const startedAt = conversationId ? activeTurnStartedAt(conversationId, turnId) : null
  if (startedAt != null) {
    return formatTurnElapsed(Math.max(0, nowTick.value - startedAt), 'active')
  }
  const turn = conversationTurns.value.find(item => item.id === turnId)
  const { userCreatedAt, lastMessageCreatedAt, recordedTurnElapsedMs } =
    turnMessageCreatedAtSpan(pageWindowMessages.value, turnId)
  // Web refresh / SSE restore often leaves the turn `active` with a collapse
  // chip but no in-memory start (recordTurnStart only runs on dispatch). Fall
  // back to ticking from the user message createdAt so the label still moves.
  if (turn?.state === 'active' && userCreatedAt != null) {
    return formatTurnElapsed(Math.max(0, nowTick.value - userCreatedAt), 'active')
  }
  const phase = turn?.state === 'active' ? 'active' : 'done'
  return formatTurnElapsed(
    resolveTurnElapsedMs({
      conversationId,
      turnId,
      messageTurnElapsedMs: recordedTurnElapsedMs,
      userCreatedAt,
      lastMessageCreatedAt
    }),
    phase
  )
}

/**
 * 「工作」chip: finished turns only, unless「默认收缩执行过程」shows live elapsed
 * on an *active* turn. Hide the finished-style chip when hydrate briefly mis-labels
 * a still-running turn as completed (sidebar switch).
 */
function shouldShowTurnElapsedChip(turn: (typeof conversationTurns.value)[number]): boolean {
  if (turn.hiddenCount <= 0) return false
  const collapseActive = settings.userSettings.collapseProcessByDefault === true
  if (turn.state === 'active') return collapseActive
  const conversationId = chat.currentId?.trim()
  if (conversationId && activeTurnStartedAt(conversationId, turn.id) != null) {
    return false
  }
  if (
    chat.generating
    && chat.activeGeneratingMessageId
    && turnContains(turn, entry => entryContainsMessageId(entry, chat.activeGeneratingMessageId!))
  ) {
    return false
  }
  return true
}

function expandTurnContainingMessage(messageId: string): number {
  const idx = conversationTurns.value.findIndex(turn =>
    turnContains(turn, entry => entryContainsMessageId(entry, messageId))
  )
  if (idx < 0) return -1
  const turn = conversationTurns.value[idx]!
  if (turn.hiddenCount > 0 && !turnIsExpanded(turn.id)) {
    manuallyCollapsedTurnIds.value = new Set(
      [...manuallyCollapsedTurnIds.value].filter(id => id !== turn.id)
    )
    expandedTurnIds.value = new Set(expandedTurnIds.value).add(turn.id)
    persistTurnExpandUiState()
  }
  return idx
}

/**
 * Load once, at mount. There is deliberately no `chat.currentId` watcher here:
 * `ChatView`'s `:key` remounts this component on every conversation switch, so a
 * switch never reaches an existing instance. The old watcher's `prev` branch was
 * dead code — and its write of the live id was what leaked one conversation's
 * snapshot into the next (see `lib/turnExpandSession.ts`).
 */
applyTurnExpandUiState(turnExpandSession.load())

watch(
  () => activeBoard.value?.storeKey ?? null,
  () => {
    activeBoardInlineScrollTop.value = null
    activeBoardIsSticky.value = false
    void nextTick(updateActiveBoardStickyState)
  }
)

/**
 * Row heights are read in one batch per patch instead of one read per row while
 * the patch is still writing DOM (see `virtualRowMeasureBatch`): the ref
 * callback only queues the element, and the flush — a microtask, so it still
 * lands before the browser paints — reads every queued height before the
 * virtualizer is updated at all.
 */
const rowMeasureBatch = createVirtualRowMeasureBatch<HTMLDivElement>({
  applySizes(measurements) {
    const perf = renderPerfEnabled()
    // Registration plus the height the flush already read — applied inside this flush:
    // mid-scroll the core's own `measureElement` skips the resize behind it, which left a
    // freshly mounted row at its estimate until the ResizeObserver reported back a frame
    // later (see `applyMeasuredRowSizes`).
    applyMeasuredRowSizes(rowVirtualizer.value, measurements)
    if (perf) {
      for (let i = 0; i < measurements.length; i += 1) bump('call:measureElement')
    }
    // Measured heights move every row below them, and the scroll corrections
    // they trigger are clamped while the container still has its previous
    // height — a clamped write fires no scroll event, so the virtualizer's
    // offset would keep the pre-correction value and compute a range for a
    // position the scroller is not at. Re-state the element's real offset.
    offsetObservation.sync()
    if (perf) {
      // Diagnostic (HUD on): the read pass above forced one layout, and the writes after it
      // (row offsets, scroll corrections) may have dirtied it again — the browser would pay
      // for that before paint anyway. Reading one metric here moves the cost inside the
      // measurement, so a frame gap blamed on this batch can be split into "the layout it
      // still owed" and "everything else" (paint / composite).
      const layoutStart = performance.now()
      const scrollerEl = scroller.value
      if (scrollerEl) void scrollerEl.offsetHeight
      record('ms:forcedLayout', performance.now() - layoutStart)
    }
  },
  wrapFlush(flush) {
    if (!renderPerfEnabled()) {
      flush()
      return
    }
    const startedAt = performance.now()
    // The whole batch is one activity: every read and every write of the flush.
    beginPerfActivity(PERF_ACTIVITY_MEASURE_BATCH)
    try {
      flush()
    } finally {
      endPerfActivity(PERF_ACTIVITY_MEASURE_BATCH)
      record('ms:measureElement', performance.now() - startedAt)
    }
  }
})

const rowVirtualizer = useVirtualizer<HTMLDivElement, HTMLDivElement>(computed(() => ({
  ...messageVirtualizerBaseOptions(
    conversationTurns.value.length,
    index => `turn-${conversationTurns.value[index]!.id}`
  ),
  getScrollElement: () => scroller.value,
  // Adopts the element's current offset when the observers attach (the core
  // pushes its own `initialOffset` into the element instead) and lets the app
  // re-state it after programmatic writes.
  observeElementOffset: offsetObservation.observeElementOffset,
  // Row heights come from the batch's read pass; reuse them here instead of
  // forcing a second layout inside the virtualizer.
  measureElement: rowMeasureBatch.measureElementOption
})))

// Estimate → measure (and late-expanding last turns) change totalSize after the
// first stick on conversation switch. Re-pin while the user is still following.
watch(
  () => rowVirtualizer.value.getTotalSize(),
  () => {
    if (!shouldFollowOutput()) return
    markProgrammaticScroll()
    void nextTick(() => {
      if (
        !shouldFollowOutput() ||
        shouldSkipTotalSizeStick({
          nowMs: performance.now(),
          viewportShrinkAtMs,
          windowMs: VIEWPORT_SHRINK_SKIP_STICK_MS,
          skipUntilViewportGrows: skipTotalSizeStickUntilViewportGrows,
          composerDrafting: isComposerDraftingTarget(document.activeElement)
        })
      ) {
        return
      }
      markProgrammaticScroll()
      stickScrollerToBottom()
    })
  }
)

watch(
  () => {
    const last = conversationTurns.value[conversationTurns.value.length - 1]
    if (!last) return ''
    return `${last.id}:${turnFileChanges.value.get(last.id)?.length ?? 0}`
  },
  (current, previous) => {
    if (!current || current === previous) return
    const sep = current.lastIndexOf(':')
    if (sep < 0) return
    void nextTick(() => resizeTurnRow(current.slice(0, sep)))
  }
)

watch(
  () => conversationTurns.value.map(turn => turn.id),
  (turnIds, previousTurnIds) => {
    const previousLastId = previousTurnIds[previousTurnIds.length - 1]
    if (!previousLastId || turnIds[turnIds.length - 1] === previousLastId) return
    if (!turnIds.includes(previousLastId) || expandedTurnIds.value.has(previousLastId)) return

    // The appended user turn removes the previous terminal turn's implicit expansion.
    // Patch that row's real compact height before the existing bottom-follow RAF runs.
    void nextTick(() => resizeTurnRow(previousLastId))
  }
)

const virtualRows = computed(() => rowVirtualizer.value.getVirtualItems())
const renderedRows = computed(() => virtualRows.value.flatMap(virtualRow => {
  const turn = conversationTurns.value[virtualRow.index]
  return turn ? [{ virtualRow, turn }] : []
}))

watch(virtualRows, () => {
  updateVisibleNavMessage()
})

function setVirtualRowElement(node: Element | ComponentPublicInstance | null) {
  const el = node instanceof HTMLDivElement ? node : null
  if (!el) {
    // The row unmounted: let the virtualizer drop it from its element cache.
    rowVirtualizer.value.measureElement(null)
    return
  }
  // Queue only; the batch reads every queued height in one pass before the frame paints.
  rowMeasureBatch.register(el)
}

/**
 * Row-level `v-memo` vector — see `lib/messageListRowMemo.ts` for why it must sit on
 * the geometry wrapper (and why the geometry inputs are part of it). This function is
 * the bridge: it reads the reactive sources once per render and hands the values over.
 */
function rowMemoDeps(row: {
  virtualRow: { start: number; index: number }
  turn: (typeof conversationTurns.value)[number]
}): unknown[] {
  const turn = row.turn
  const showElapsed = shouldShowTurnElapsedChip(turn)
  return messageRowMemoDeps({
    start: row.virtualRow.start,
    index: row.virtualRow.index,
    turn,
    expanded: turnIsExpanded(turn.id),
    showElapsed,
    // Only read the 1 Hz clock when the chip is actually on screen.
    elapsedLabel: showElapsed ? turnElapsedLabel(turn.id) : '',
    cancelLabel: turnCancelledLabel(turn.id),
    files: settings.userSettings.showTurnFileChanges !== false
      ? (turnFileChanges.value.get(turn.id) ?? null)
      : null,
    changeSummaryExpanded: changeSummaryExpanded(turn.id),
    spawnPlan: turnSpawnPlans.value.get(turn.id) ?? null,
    searchMatchIds: props.searchMatchIds,
    activeSearchMessageId: props.activeSearchMessageId ?? null,
    activeSearchToolCallId: props.activeSearchToolCallId ?? null,
    focusHighlightMessageId: focusHighlightMessageId.value,
    activeBoard: activeBoard.value,
    activeBoardSticky: activeBoardIsSticky.value,
    conversationId: chat.currentId,
    taskBoards: chat.taskBoards,
  })
}

// --- dev-only render perf instrumentation (no-op unless the HUD is enabled) ---
onMounted(() => {
  if (!renderPerfEnabled()) return
  bump('mount:MessageList')
})

onUpdated(() => {
  if (!renderPerfEnabled()) return
  bump('render:MessageList')
  setGauge(PERF_GAUGE_VISIBLE_ROWS, virtualRows.value.length)
  setGauge(PERF_GAUGE_SCOPED_ROWS, extraScopedForWindow.value.length)
  // Map size, not a scan: the frozen per-turn file-changes cache is the largest
  // app-side cache this component owns.
  setGauge(PERF_GAUGE_FROZEN_TURNS, frozenFileChangesCache?.map.size ?? 0)
})

/**
 * Virtualizer geometry is published on the HUD's snapshot tick, not from
 * `onUpdated`: this component updates once per scroll frame, and reading there
 * would cost more than the HUD can show.
 *
 * `scrollHeight` and per-row `offsetHeight` force layout of the transcript.
 * On a long conversation that is ~1s, and the 4 Hz snapshot would repeat it
 * forever — idle frame gaps of that size, with a keystroke blamed only because
 * its marker closed inside the window. `layoutSampleGate` allows one slow read,
 * then stops. Virtualizer totals stay on every tick; they do not touch the DOM.
 * The sampler is only invoked while the HUD is enabled.
 */
const layoutSampleGate = createLayoutSampleGate()
let lastLayoutScrollHeight = 0
const disposePerfGaugeSampler = installRenderPerfGaugeSampler(() => {
  const now = performance.now()
  const readLayout = layoutSampleGate.allow(now)
  const scrollerEl = readLayout ? scroller.value : null
  const started = performance.now()
  if (readLayout && scrollerEl) lastLayoutScrollHeight = scrollerEl.scrollHeight
  publishVirtualGeometryGauges(
    rowVirtualizer.value,
    { scrollHeight: lastLayoutScrollHeight },
    virtualRows.value,
    noOlderPullPx.value
  )
  if (readLayout) {
    // `measureRenderedRowSlack` queries the rendered rows by their `data-index`,
    // the same attribute the measure batch reads.
    const rowSlack = measureRenderedRowSlack(
      scrollerEl,
      virtualRows.value,
      // Same tick as the geometry above, so the in-viewport split describes the same
      // instant as `v.range` / `v.total`.
      scrollerEl
        ? { scrollTop: scrollerEl.scrollTop, height: scrollerEl.clientHeight }
        : undefined
    )
    publishVirtualRowSlackGauges(
      rowSlack.slack,
      rowSlack.overlap,
      rowSlack.slackVisible,
      rowSlack.overlapVisible
    )
    layoutSampleGate.finish(now, performance.now() - started)
  }
  // The height assumed for rows without a measured size — the fixed constant the
  // virtualizer is configured with (`messageVirtualizerBaseOptions`), published
  // next to `v.measured` so the HUD shows what places every unmeasured row.
  setGauge(PERF_GAUGE_VIRTUAL_ESTIMATE, MESSAGE_VIRTUAL_ROW_ESTIMATE)
})
onBeforeUnmount(disposePerfGaugeSampler)

function spacingPixels(
  entry: FlatEntry,
  index: number,
  entries: FlatEntry[],
  elapsedHostIndex = -1
): number {
  return messageRowSpacingPixels(entrySpacing(entry, index, entries, elapsedHostIndex))
}

function entrySpacing(
  entry: FlatEntry,
  index: number,
  entries: FlatEntry[],
  elapsedHostIndex = -1
): string {
  if (index === 0) return ''

  const prev = entries[index - 1]
  const prevIsUser = prev.type === 'message' && prev.message.role === 'user'
  const prevIsAssistantText =
    prev.type === 'message'
    && prev.message.role === 'assistant'
    && !isToolOnlyAssistantMessage(prev.message)
    && !isEphemeralDesktopNoticeMessage(prev.message)
  const prevIsToolRun = prev.type === 'tool_run'
  const prevEndsWithProcessTools =
    prevIsToolRun
    || (
      prev.type === 'message'
      && prev.message.role === 'assistant'
      && !prev.contentOnly
      && (
        (prev.trailingToolGroups?.length ?? 0) > 0
        || (prev.message.toolCalls?.length ?? 0) > 0
      )
    )
  const prevIsDesktopNotice =
    prev.type === 'message'
    && prev.message.role === 'assistant'
    && isEphemeralDesktopNoticeMessage(prev.message)
  const prevIsTaskBoard = prev.type === 'task_board'

  if (entry.type === 'tool_run') {
    if (prevIsTaskBoard || prevIsToolRun) return 'mt-0'
    if (prevIsDesktopNotice) return 'mt-0.5'
    if (prevIsAssistantText || prevIsUser) return 'mt-1.5'
    return 'mt-1.5'
  }

  if (entry.type === 'task_board') {
    if (prevIsToolRun || prevIsTaskBoard) return 'mt-0.5'
    if (prevIsDesktopNotice) return 'mt-0.5'
    return 'mt-1.5'
  }

  if (entry.type === 'context_compressing') {
    return prevIsToolRun || prevIsTaskBoard ? 'mt-0.5' : 'mt-1.5'
  }

  if (entry.type === 'message') {
    const isCompact = entry.compact === true
    const isDesktopNotice =
      entry.message.role === 'assistant' && isEphemeralDesktopNoticeMessage(entry.message)
    if (isDesktopNotice) {
      if (prevIsToolRun || prevIsDesktopNotice) return 'mt-0.5'
      return 'mt-1.5'
    }
    if (isCompact) {
      if (prevIsToolRun) return 'mt-0'
      return 'mt-1'
    }
    if (entry.message.role === 'user') return 'mt-7'
    // Stamp-host top pad already matches the text-to-tool gap; extra mt-3.5
    // stacked under the previous bottom pad and made the block look bottom-heavy.
    if (prevEndsWithProcessTools) return 'mt-0'
    if (prevIsDesktopNotice) return 'mt-1.5'
    if (prev.type === 'message' && isCompressionSummaryMessage(prev.message)) return 'mt-1.5'
    if (prevIsUser) {
      return withTurnElapsedFollowingSpacing('mt-7', index, elapsedHostIndex)
    }
    if (prev.type === 'message' && prev.message.role === 'assistant') {
      return 'mt-7'
    }
    return withTurnElapsedFollowingSpacing('mt-7', index, elapsedHostIndex)
  }

  return 'mt-4'
}
</script>

<template>
  <div
    ref="listRoot"
    class="relative h-full min-h-0"
  >
    <div
      ref="scroller"
      class="chat-scroll-area scrollbar-hide h-full overflow-y-auto chat-shell pb-6"
      style="overflow-anchor: none; display: flex; flex-direction: column"
      @scroll="onScroll"
      @wheel="onWheel"
      @touchstart.passive="onTouchStart"
      @touchmove.passive="onTouchMove"
      @touchend="onTouchEnd"
      @touchcancel="onTouchEnd"
    >
    <!--
      Transcript wrapper. Sized by its own content (`flex: 0 0 auto`), never by a
      percentage of the scroller height: `min-h-full` made every scroller resize
      (composer growth, window resize) invalidate this whole subtree, because a
      percentage min-height depends on the containing block's height. As a
      non-shrinking flex item of the flex-column scroller its size is independent
      of the scroller, so a resize only moves the box.
      Top-aligned on purpose: short conversations start at the top and leave the
      blank between the last turn and the composer (see
      docs/zh-CN/ui/message-list-scroll-follow.md §5) — do not add `margin-top:
      auto` or a flexible spacer back here.
    -->
    <div class="flex w-full flex-none flex-col">
    <div
      class="flex shrink-0 items-center justify-center overflow-hidden"
      :style="{ height: `${noOlderPullPx}px` }"
      aria-hidden="true"
    >
      <p
        v-if="showNoOlderPullHint"
        class="text-xs text-muted"
        role="status"
      >
        {{ t('chat.noOlderMessages') }}
      </p>
    </div>

    <div
      v-if="activeBoard && activeBoardIsSticky"
      class="sticky top-0 z-30 h-0 overflow-visible"
    >
      <div :class="[parentTaskBoardShellClass, 'shell-chat']">
        <TaskBoardPanel
          :document="activeBoard.document"
          :is-active="activeBoard.isActive"
          :child-boards="chat.childBoardsForParent(chat.currentId, activeBoard.storeKey)"
          :conversation-id="chat.currentId"
        />
      </div>
    </div>

    <div
      class="chat-column relative w-full shrink-0"
      :style="{ height: `${rowVirtualizer.getTotalSize()}px` }"
    >
      <!--
        Row-level memo. It has to sit on the `v-for` element itself (a nested
        `v-memo` compiles to a shared cache slot — no-op or vnode aliasing; see
        `lib/messageListRowMemo.ts`). `rowMemoDeps` carries `start` / `index`, so a
        memo hit means the wrapper geometry is unchanged; any move repaints it.
      -->
      <div
        v-for="row in renderedRows"
        v-memo="rowMemoDeps(row)"
        :key="String(row.virtualRow.key)"
        :ref="setVirtualRowElement"
        :data-index="row.virtualRow.index"
        :data-turn-id="row.turn.id"
        :class="['absolute left-0 top-0 w-full', MESSAGE_VIRTUAL_ROW_CLASS]"
        :style="{
          transform: `translateY(${row.virtualRow.start}px)`,
          paddingTop: `${messageTurnSpacingPixels(row.virtualRow.index)}px`
        }"
      >
        <template
          v-for="(entry, entryIndex) in displayedTurnEntries(row.turn)"
          :key="entryKey(entry)"
        >
          <div
            :style="{
              paddingTop: `${spacingPixels(
                entry,
                entryIndex,
                displayedTurnEntries(row.turn),
                turnElapsedHostIndex(
                  displayedTurnEntries(row.turn),
                  row.turn.id,
                  shouldShowTurnElapsedChip(row.turn) ? row.turn.hiddenCount : 0,
                  turnHasTaskBoard(row.turn)
                )
              )}px`
            }"
          >
            <div
              v-if="entry.type === 'message'"
              :data-message-id="entryPrimaryMessageId(entry)"
              :class="[
                entryIsActiveSearchMatch(entry)
                  ? 'rounded-xl ring-2 ring-accent/60 bg-accent/10 transition-colors'
                  : entryIsFocusHighlight(entry)
                    ? 'rounded-xl ring-2 ring-accent/60 bg-accent/10 transition-colors'
                    : entryIsSearchMatch(entry)
                      ? 'rounded-xl bg-accent/5 transition-colors'
                      : ''
              ]"
            >
              <MessageRow
                :message="entry.message"
                :trailing-tool-groups="entry.trailingToolGroups"
                :content-only="entry.contentOnly"
                :tail-ask="entry.tailAsk"
                :spawn-plan="turnSpawnPlans.get(row.turn.id) ?? null"
              />
            </div>
            <div
              v-else-if="entry.type === 'tool_run'"
              class="tool-segments chat-column tool-only-message"
            >
              <template v-for="block in coalesceToolRunItems(entry.items)" :key="toolRunBlockKey(block)">
                <div
                  v-if="block.kind === 'glue'"
                  :data-message-id="block.message.id"
                  :class="[
                    messageIdIsActiveSearchMatch(block.message.id)
                      ? 'rounded-xl ring-2 ring-accent/60 bg-accent/10 transition-colors'
                      : messageIdIsFocusHighlight(block.message.id)
                        ? 'rounded-xl ring-2 ring-accent/60 bg-accent/10 transition-colors'
                        : messageIdIsSearchMatch(block.message.id)
                          ? 'rounded-xl bg-accent/5 transition-colors'
                          : ''
                  ]"
                >
                  <!-- Glue block: keeps consecutive tool cards in one block and
                       carries the anchor for search highlighting. Renders no
                       text of its own. -->
                </div>
                <div
                  v-else
                  :data-message-id="block.groups[0]?.message.id"
                  :class="groupsHighlightClass(block.groups)"
                >
                  <span
                    v-for="group in block.groups.slice(1)"
                    :key="`mid-${group.id}`"
                    class="sr-only"
                    :data-message-id="group.message.id"
                  />
                  <template
                    v-for="view in [toolRunAssistantMessage(block.groups)]"
                    :key="view?.message.id ?? 'tools'"
                  >
                    <AssistantModelMessage
                      v-if="view"
                      :message="view.message"
                      :tool-run-tool-calls="view.toolCalls"
                      :tool-run-agent-trace="view.agentTrace"
                      tool-only
                      :spawn-plan="turnSpawnPlans.get(row.turn.id) ?? null"
                    />
                  </template>
                </div>
              </template>
            </div>
            <div
              v-else-if="entry.type === 'context_compressing'"
              class="tool-segments chat-column"
            >
              <ContextCompressingMarker :label="entry.label" />
            </div>
            <div
              v-else
              :data-active-parent-board-inline="entry === activeBoard ? entry.storeKey : undefined"
              :class="[
                parentTaskBoardShellClass,
                'mb-1',
                entry === activeBoard && activeBoardIsSticky ? 'invisible' : ''
              ]"
            >
              <TaskBoardPanel
                :document="entry.document"
                :is-active="entry.isActive"
                :child-boards="chat.childBoardsForParent(chat.currentId, entry.storeKey)"
                :conversation-id="chat.currentId"
              />
            </div>

            <div
              v-if="shouldShowTurnElapsedChip(row.turn) && (
                (entry.type === 'message' && entry.message.id === row.turn.id && !turnHasTaskBoard(row.turn))
                || (entry.type === 'task_board' && entry.anchorMessageId === row.turn.id)
              )"
              class="mt-1.5 px-3"
            >
              <button
                type="button"
                class="tool-call-trigger inline-flex items-center gap-1 py-1 text-xs font-medium text-muted/70 transition-colors hover:text-foreground cursor-pointer"
                :aria-expanded="turnIsExpanded(row.turn.id)"
                @click="toggleTurn(row.turn.id)"
              >
                <span class="tabular-nums">{{ turnElapsedLabel(row.turn.id) }}</span>
                <component
                  :is="turnIsExpanded(row.turn.id) ? ChevronDown : ChevronRight"
                  class="tool-call-chevron h-3 w-3 shrink-0 text-muted hidden"
                  aria-hidden="true"
                />
              </button>
            </div>
          </div>
        </template>
        <div
          v-if="settings.userSettings.showTurnFileChanges !== false && turnFileChanges?.get(row.turn.id)?.length"
          class="mt-1.5 min-w-0 max-w-full px-3"
        >
          <ChangeSummary
            :turn-id="row.turn.id"
            :files="turnFileChanges?.get(row.turn.id) ?? []"
            :expanded="changeSummaryExpanded(row.turn.id)"
            @toggle="toggleChangeSummary(row.turn.id)"
          />
        </div>
        <!-- Turn-level stop caption: sits at the end of the turn it belongs to,
             so it cannot drift onto a later turn the way a row-anchored one did. -->
        <div
          v-if="turnCancelledLabel(row.turn.id)"
          class="mt-1.5 px-3"
        >
          <div class="inline-flex items-center py-0.5 text-[11px] text-muted" role="status">
            {{ turnCancelledLabel(row.turn.id) }}
          </div>
        </div>
      </div>
    </div>

    <RunErrorStrip
      v-if="runErrorForLastTurn"
      :text="runErrorForLastTurn.text"
      :user-message-id="runErrorForLastTurn.userMessageId"
    />
    </div>
  </div>

    <button
      v-if="showMobileNewConversationButton"
      type="button"
      class="absolute bottom-4 left-4 z-40 h-10 w-10 rounded-full panel shadow-lg flex items-center justify-center cursor-pointer hover:bg-hover transition md:hidden"
      :title="t('chat.newConversation')"
      :aria-label="t('chat.newConversation')"
      @click="openNewConversationConfirmation"
    >
      <Plus class="w-5 h-5 text-foreground" />
    </button>

    <Teleport to="body">
      <div
        v-if="newConversationConfirmOpen"
        class="fixed inset-0 z-[220] flex items-center justify-center bg-foreground/32 p-4 backdrop-blur-sm"
        role="dialog"
        aria-modal="true"
        aria-labelledby="new-conversation-confirm-title"
        @click.self="closeNewConversationConfirmation"
      >
        <div class="w-full max-w-md rounded-2xl border border-border bg-[hsl(var(--card-elevated))] p-5 shadow-2xl">
          <h2 id="new-conversation-confirm-title" class="text-base font-semibold text-foreground">{{ t('chat.newConversationConfirmTitle') }}</h2>
          <p class="mt-2 text-[13px] leading-relaxed text-muted">
            {{ t('chat.newConversationConfirmBody') }}
          </p>
          <div class="mt-5 flex justify-end gap-2">
            <button
              type="button"
              class="h-9 rounded-lg bg-hover px-4 text-sm text-foreground transition-opacity hover:opacity-90"
              @click="closeNewConversationConfirmation"
            >
              {{ t('common.cancel') }}
            </button>
            <button
              type="button"
              class="h-9 rounded-lg bg-accent px-4 text-sm font-medium text-accent-foreground transition-opacity hover:opacity-95"
              @click="confirmNewConversation"
            >
              {{ t('chat.confirmNewConversation') }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <button
      v-if="showScrollButton"
      type="button"
      class="absolute bottom-4 right-4 z-40 h-10 w-10 rounded-full panel shadow-lg flex items-center justify-center cursor-pointer hover:bg-hover transition"
      @click="jumpToLatest"
      :title="t('chat.scrollToBottom')"
    >
      <ArrowDown class="w-5 h-5 text-foreground" />
    </button>
  </div>
</template>

