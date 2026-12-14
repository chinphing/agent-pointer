import type { ChatMessage, TaskBoardDocument, ToolCall } from '../types/chat'
import {
  assistantDisplayKind,
  assistantHasDeliverableContent,
  isEphemeralDesktopNoticeMessage,
  isIdleThoughtOnlyAssistant,
  isProcessThinkingShell,
  isToolOnlyAssistantMessage
} from './assistantMessageKind'
import { isCompressionSummaryMessage, isPrefixCompressionSummaryMessage } from './compressionMessage'
import {
  buildConversationTurns,
  type ConversationTurn
} from './conversationTurns'
import {
  agentTraceNeedsCollapsedSurface,
  isAskUserToolCall,
  isCollapsedSurfaceToolCall,
  isPendingApprovalToolCall
} from './messageTooling'
import { isScopedSubMessage } from './subAgentMessages'
import { scopedRowClosure } from './subAgentRenderTree'
import { isRealUserTaskMessage, isToolRunContinuityGlue } from './threadLayoutGlue'

export type ToolRunGroup = { id: string; toolCalls: ToolCall[]; message: ChatMessage }

export type ToolRunItem =
  | { kind: 'tools'; group: ToolRunGroup }
  | { kind: 'glue'; message: ChatMessage }

/** Adjacent tool-only rounds, split only by visible glue. */
export type CoalescedToolRunBlock =
  | { kind: 'tools'; groups: ToolRunGroup[] }
  | { kind: 'glue'; message: ChatMessage }

/** Concatenate consecutive process-tool rounds so grouping is not per LLM turn. */
export function coalesceToolRunItems(items: readonly ToolRunItem[]): CoalescedToolRunBlock[] {
  const out: CoalescedToolRunBlock[] = []
  for (const item of items) {
    if (item.kind === 'glue') {
      out.push({ kind: 'glue', message: item.message })
      continue
    }
    const last = out[out.length - 1]
    if (last?.kind === 'tools') {
      last.groups.push(item.group)
    } else {
      out.push({ kind: 'tools', groups: [item.group] })
    }
  }
  return out
}

/** Prefer the still-streaming round so the thinking row stays on the live tools. */
export function toolRunHostMessage(groups: readonly ToolRunGroup[]): ChatMessage | undefined {
  if (groups.length === 0) return undefined
  for (let i = groups.length - 1; i >= 0; i -= 1) {
    const message = groups[i]!.message
    if (message.status === 'streaming' || message.status === 'pending') return message
  }
  return groups[groups.length - 1]!.message
}

export type FlatEntry =
  | {
      type: 'message'
      message: ChatMessage
      trailingToolGroups?: ToolRunGroup[]
      compact?: boolean
      /** Collapsed projection: render reply body only (no process tools / thoughts). */
      contentOnly?: boolean
      /** Collapsed projection: this entry is the turn's tail round and its `ask_user` card stays visible. */
      tailAsk?: boolean
    }
  | { type: 'tool_run'; items: ToolRunItem[] }
  | {
      type: 'task_board'
      anchorMessageId: string
      storeKey: string
      document: TaskBoardDocument
      isActive: boolean
    }
  | { type: 'context_compressing'; label: string }

/** Index of the row that hosts the 「工作」elapsed control, or -1. */
export function turnElapsedHostIndex(
  entries: readonly FlatEntry[],
  turnId: string,
  hiddenCount: number,
  hasTaskBoard: boolean
): number {
  if (hiddenCount <= 0) return -1
  return entries.findIndex(entry =>
    (entry.type === 'message' && entry.message.id === turnId && !hasTaskBoard)
    || (entry.type === 'task_board' && entry.anchorMessageId === turnId)
  )
}

/**
 * The elapsed row sits inside its host entry. The next entry used to get the
 * full user→assistant gap (`mt-7` / 28px). Use the tighter tool-after-user
 * gap instead (`mt-1.5` / 6px).
 */
export function withTurnElapsedFollowingSpacing(
  spacingClass: string,
  index: number,
  elapsedHostIndex: number
): string {
  if (elapsedHostIndex < 0 || index !== elapsedHostIndex + 1) return spacingClass
  if (spacingClass === 'mt-7') return 'mt-1.5'
  return spacingClass
}

export type MessageListBoardBinding = {
  storeKey: string
  document: TaskBoardDocument
  isActive: boolean
}

export type FlattenDeps = {
  boardsForMessage: (messageId: string) => MessageListBoardBinding[]
  visibleToolCallsFor: (message: ChatMessage) => ToolCall[]
  shouldShowGlue: (message: ChatMessage) => boolean
}

export type MessageListLayoutCache = {
  conversationId: string
  fingerprints: string[]
  entries: FlatEntry[]
  turns: ConversationTurn<FlatEntry>[]
}

export type MessageListLayoutResult = {
  entries: FlatEntry[]
  turns: ConversationTurn<FlatEntry>[]
  cache: MessageListLayoutCache
  reusablePrefixTurns: number
}

export type TurnSegment = {
  id: string
  start: number
  end: number
}

type LayoutKind = 'skip' | 'notice' | 'tool_only' | 'glue' | 'message'

function layoutKind(message: ChatMessage): LayoutKind {
  if (isScopedSubMessage(message)) return 'skip'
  if (isIdleThoughtOnlyAssistant(message)) return 'skip'
  if (isEphemeralDesktopNoticeMessage(message)) return 'notice'
  if (isToolOnlyAssistantMessage(message)) return 'tool_only'
  if (isToolRunContinuityGlue(message)) return 'glue'
  return 'message'
}

function canAttachTrailingTools(message: ChatMessage): boolean {
  if (isCompressionSummaryMessage(message)) return false
  return (
    message.role === 'assistant'
    && !isToolOnlyAssistantMessage(message)
    && assistantDisplayKind(message) === 'model'
  )
}

function isTaskBoardTerminal(status: string | undefined): boolean {
  const s = (status ?? '').trim()
  return s === 'completed' || s === 'failed'
}

/** Split the raw message list into user-anchored segments (same boundaries as turns). */
export function splitMessageTurnSegments(messages: readonly ChatMessage[]): TurnSegment[] {
  const segments: TurnSegment[] = []
  let current: TurnSegment | null = null

  for (let i = 0; i < messages.length; i++) {
    const message = messages[i]!
    // Compression chips belong to the next real user turn, not the previous reply.
    if (isCompressionSummaryMessage(message)) continue
    const isUserAnchor = isRealUserTaskMessage(message) && !isScopedSubMessage(message)
    if (isUserAnchor) {
      if (current) segments.push(current)
      let start = i
      while (start > 0 && isCompressionSummaryMessage(messages[start - 1]!)) {
        start -= 1
      }
      current = { id: message.id, start, end: i + 1 }
      continue
    }
    if (!current) {
      current = { id: `prelude-${message.id}`, start: i, end: i + 1 }
    } else {
      current.end = i + 1
    }
  }
  if (current) {
    let end = current.end
    while (end < messages.length && isCompressionSummaryMessage(messages[end]!)) {
      end += 1
    }
    current.end = end
    segments.push(current)
  } else if (messages.some(isCompressionSummaryMessage)) {
    segments.push({
      id: `prelude-${messages[0]!.id}`,
      start: 0,
      end: messages.length
    })
  }
  return segments
}

/**
 * Structure signature for layout rebuild caching.
 * Intentionally omits content / reasoning / tool payloads.
 */
export function messageStructureFingerprint(
  message: ChatMessage,
  deps: FlattenDeps
): string | null {
  const kind = layoutKind(message)
  if (kind === 'skip') return null

  const tools = kind === 'tool_only' || kind === 'message'
    ? deps.visibleToolCallsFor(message).map(tc => `${tc.id}:${tc.status}`).join(',')
    : ''
  const traces = (message.agentTrace ?? [])
    .filter(t => (t.depth ?? 0) > 0)
    .map(t => `${t.id}:${t.status}:${(t.parentToolCallId ?? '').trim()}`)
    .join(',')
  const glue = kind === 'glue' ? (deps.shouldShowGlue(message) ? '1' : '0') : '0'
  const boards = deps
    .boardsForMessage(message.id)
    .map(b => `${b.storeKey}:${b.document.version}:${b.document.meta?.status ?? ''}:${b.isActive ? '1' : '0'}`)
    .join(',')
  const summary = isCompressionSummaryMessage(message) ? '1' : '0'
  const delivery =
    message.role === 'assistant'
    && assistantHasDeliverableContent(message)
    && kind === 'message'
      ? '1'
      : '0'

  return [
    message.id,
    message.role,
    message.status,
    kind,
    `tools:${tools}`,
    `traces:${traces}`,
    `glue:${glue}`,
    `boards:${boards}`,
    `summary:${summary}`,
    `delivery:${delivery}`
  ].join('|')
}

export function turnSegmentFingerprint(
  messages: readonly ChatMessage[],
  start: number,
  end: number,
  deps: FlattenDeps
): string {
  const parts: string[] = []
  for (let i = start; i < end; i++) {
    const fp = messageStructureFingerprint(messages[i]!, deps)
    if (fp) parts.push(fp)
  }
  return parts.join('||')
}

/**
 * Structural stamp for one **scoped** row (a sub-agent transcript row).
 *
 * `messageStructureFingerprint` returns `null` for these (`layoutKind` → `'skip'`), yet
 * `buildTurnSpawnPlan` reads them — so the spawn-plan cache needs its own signature for
 * the rows, covering exactly the fields the plan reads.
 */
export function scopedRowStructureStamp(row: ChatMessage, deps: FlattenDeps): string {
  const tools = deps
    .visibleToolCallsFor(row)
    .map(tc => `${tc.id}:${tc.status}`)
    .join(',')
  const traces = (row.agentTrace ?? [])
    .map(t => `${t.id}:${t.status}:${(t.parentToolCallId ?? '').trim()}`)
    .join(',')
  return [
    row.id,
    row.status,
    row.traceId ?? '',
    row.agentInstanceId ?? '',
    `tools:${tools}`,
    `traces:${traces}`
  ].join(':')
}

/** Scoped rows grouped by the anchor row that owns them. */
export function groupScopedRowsByAnchor(
  rows: readonly ChatMessage[]
): Map<string, ChatMessage[]> {
  const out = new Map<string, ChatMessage[]>()
  for (const row of rows) {
    const anchor = (row.anchorMessageId ?? '').trim()
    if (!anchor) continue
    const list = out.get(anchor)
    if (list) list.push(row)
    else out.set(anchor, [row])
  }
  return out
}

/**
 * Scoped-structure stamp for **one turn**: the rows reachable from this turn's own
 * message ids (the same closure `buildTurnSpawnPlan` walks).
 *
 * This is what replaces the conversation-wide `structureRevision` in the plan cache key.
 * That counter moves on *any* sub-agent step anywhere in the conversation, so keying on
 * it rebuilt every turn's plan — and a fresh plan object re-renders the whole visible
 * window — on every spawn step, even for turns that had not changed.
 */
export function turnScopedStructureStamp(
  messageIds: readonly string[],
  rowsByAnchor: ReadonlyMap<string, readonly ChatMessage[]>,
  deps: FlattenDeps
): string {
  const reachable = scopedRowClosure(messageIds, ids =>
    ids.flatMap(id => rowsByAnchor.get(id) ?? [])
  )
  return reachable.map(row => scopedRowStructureStamp(row, deps)).join('~')
}

/**
 * Cache key for one turn's spawn plan. Deliberately **not** keyed on the global scoped
 * structure revision: the two inputs below are the only things a plan reads, so a turn
 * whose own messages and rows did not change keeps its previous plan object (and with it
 * its `v-memo` deps, i.e. no re-render).
 */
export function turnSpawnPlanCacheKey(turnFingerprint: string, scopedStamp: string): string {
  return `${turnFingerprint}\u0001${scopedStamp}`
}

/**
 * Cheap per-turn invalidation guard for the spawn-plan pass — the reason the pass stops
 * costing O(every turn) on every scoped shape event.
 *
 * A plan for one turn reads exactly two things: that turn's messages (as laid out) and the
 * scoped rows reachable from its message ids. So the pass can skip a turn outright when
 * both are provably untouched:
 *
 * - `turnRef` — the turn object from `conversationTurns`. A layout rebuild hands out new
 *   turn objects, so an identity match means the entries (and therefore the message set,
 *   the tool-row set, the collapse projection and the board bindings) are the same ones.
 * - `expanded` — the collapsed/expanded projection the drawn-row set is built from.
 * - `anchorRevs` — one structure revision per message id of the turn, read from the
 *   scoped store. The store bumps only the changed anchor's chain, so this is the exact
 *   answer to "did anything under this turn move?", at O(messages) integer reads instead
 *   of a re-fingerprint over every message and every scoped row.
 *
 * The guard is deliberately *conservative*: any mismatch re-runs the full fingerprint,
 * which then decides (via {@link turnSpawnPlanCacheKey}) whether the plan object itself
 * can still be reused. A false negative costs work; a false positive would freeze a frame.
 */
export function turnSpawnGuardMatches(
  prev: { turnRef: unknown; expanded: boolean; anchorRevs: readonly number[] },
  next: { turnRef: unknown; expanded: boolean; anchorRevs: readonly number[] }
): boolean {
  if (prev.turnRef !== next.turnRef) return false
  if (prev.expanded !== next.expanded) return false
  const a = prev.anchorRevs
  const b = next.anchorRevs
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false
  }
  return true
}

export function matchingCompletedPrefixCount(
  conversationId: string,
  fingerprints: readonly string[],
  cache: MessageListLayoutCache | null
): number {
  if (!cache || cache.conversationId !== conversationId) return 0
  // Always recompute the tail turn — that is where streaming lands.
  const maxReusable = Math.max(0, fingerprints.length - 1)
  let n = 0
  while (
    n < maxReusable
    && n < cache.fingerprints.length
    && n < cache.turns.length
    && fingerprints[n] === cache.fingerprints[n]
    && cache.turns[n]!.state !== 'active'
  ) {
    n += 1
  }
  return n
}

function toolRunHasTools(items: ToolRunItem[]): boolean {
  return items.some(i => i.kind === 'tools')
}

/** Flatten messages into thread display entries (message / tool_run / task_board). */
export function flattenConversationMessages(
  messages: readonly ChatMessage[],
  deps: FlattenDeps
): FlatEntry[] {
  const entries: FlatEntry[] = []
  let toolRunItems: ToolRunItem[] = []

  function flushToolRun() {
    if (toolRunItems.length === 0) return
    if (!toolRunHasTools(toolRunItems)) {
      for (const item of toolRunItems) {
        if (item.kind === 'glue' && deps.shouldShowGlue(item.message)) {
          entries.push({ type: 'message', message: item.message, compact: true })
        }
      }
      toolRunItems = []
      return
    }
    const last = entries[entries.length - 1]
    const groups = toolRunItems
      .filter((i): i is { kind: 'tools'; group: ToolRunGroup } => i.kind === 'tools')
      .map(i => i.group)
    const hasGlue = toolRunItems.some(
      i => i.kind === 'glue' && deps.shouldShowGlue(i.message)
    )
    if (last?.type === 'message' && canAttachTrailingTools(last.message) && !hasGlue) {
      last.trailingToolGroups = [...(last.trailingToolGroups ?? []), ...groups]
    } else {
      entries.push({ type: 'tool_run', items: [...toolRunItems] })
    }
    toolRunItems = []
  }

  function isEmptyThinkingGroup(group: ToolRunGroup): boolean {
    return isProcessThinkingShell(group.message) && (group.toolCalls?.length ?? 0) === 0
  }

  function dropThinkingShells(items: ToolRunItem[]): ToolRunItem[] {
    return items.filter(item => item.kind !== 'tools' || !isEmptyThinkingGroup(item.group))
  }

  function dropAttachedThinkingShells() {
    toolRunItems = dropThinkingShells(toolRunItems)
    const last = entries[entries.length - 1]
    if (last?.type === 'tool_run') {
      last.items = dropThinkingShells(last.items)
    }
    if (last?.type === 'message' && last.trailingToolGroups?.length) {
      const next = last.trailingToolGroups.filter(group => !isEmptyThinkingGroup(group))
      last.trailingToolGroups = next.length > 0 ? next : undefined
    }
  }

  function attachThinkingShell(message: ChatMessage): boolean {
    const group: ToolRunGroup = {
      id: message.id,
      toolCalls: message.toolCalls ?? [],
      message
    }
    if (toolRunHasTools(toolRunItems)) {
      toolRunItems.push({ kind: 'tools', group })
      return true
    }
    const last = entries[entries.length - 1]
    if (last?.type === 'tool_run') {
      last.items.push({ kind: 'tools', group })
      return true
    }
    if (last?.type === 'message' && last.message.role === 'assistant') {
      const hasOwnTools = (last.message.toolCalls?.length ?? 0) > 0
      const hasTrailing = (last.trailingToolGroups?.length ?? 0) > 0
      if (hasOwnTools || hasTrailing) {
        last.trailingToolGroups = [...(last.trailingToolGroups ?? []), group]
        return true
      }
    }
    return false
  }

  for (const message of messages) {
    const kind = layoutKind(message)
    if (kind === 'skip') continue
    if (kind === 'notice') {
      dropAttachedThinkingShells()
      flushToolRun()
      entries.push({ type: 'message', message })
    } else if (kind === 'tool_only') {
      const visible = deps.visibleToolCallsFor(message)
      if (visible.length > 0) {
        toolRunItems.push({
          kind: 'tools',
          group: {
            id: message.id,
            toolCalls: message.toolCalls ?? [],
            message
          }
        })
      }
    } else if (kind === 'glue') {
      if (toolRunHasTools(toolRunItems)) {
        if (deps.shouldShowGlue(message)) {
          toolRunItems.push({ kind: 'glue', message })
        }
      } else if (deps.shouldShowGlue(message)) {
        flushToolRun()
        entries.push({ type: 'message', message, compact: true })
      }
    } else if (isProcessThinkingShell(message)) {
      if (!attachThinkingShell(message)) {
        flushToolRun()
        entries.push({ type: 'message', message })
      }
    } else {
      dropAttachedThinkingShells()
      flushToolRun()
      entries.push({ type: 'message', message })
    }

    const boards = deps.boardsForMessage(message.id)
    for (const board of boards) {
      flushToolRun()
      entries.push({
        type: 'task_board',
        anchorMessageId: message.id,
        storeKey: board.storeKey,
        document: board.document,
        isActive: board.isActive
      })
    }
  }
  flushToolRun()
  return entries
}

function messageByIdMap(messages: readonly ChatMessage[]): Map<string, ChatMessage> {
  const map = new Map<string, ChatMessage>()
  for (const message of messages) map.set(message.id, message)
  return map
}

function rebindMessage(message: ChatMessage, byId: Map<string, ChatMessage>): ChatMessage {
  return byId.get(message.id) ?? message
}

function rebindFlatEntry(
  entry: FlatEntry,
  byId: Map<string, ChatMessage>,
  deps: FlattenDeps
): FlatEntry {
  if (entry.type === 'context_compressing') return entry
  if (entry.type === 'message') {
    const message = rebindMessage(entry.message, byId)
    const trailingToolGroups = entry.trailingToolGroups?.map(group => {
      const groupMessage = rebindMessage(group.message, byId)
      return {
        id: group.id,
        message: groupMessage,
        toolCalls: groupMessage.toolCalls ?? group.toolCalls
      }
    })
    return {
      type: 'message',
      message,
      ...(trailingToolGroups ? { trailingToolGroups } : {}),
      ...(entry.compact ? { compact: true } : {}),
      ...(entry.contentOnly ? { contentOnly: true } : {}),
      ...(entry.tailAsk ? { tailAsk: true } : {})
    }
  }
  if (entry.type === 'tool_run') {
    return {
      type: 'tool_run',
      items: entry.items.map(item => {
        if (item.kind === 'glue') {
          return { kind: 'glue' as const, message: rebindMessage(item.message, byId) }
        }
        const message = rebindMessage(item.group.message, byId)
        return {
          kind: 'tools' as const,
          group: {
            id: item.group.id,
            message,
            toolCalls: message.toolCalls ?? item.group.toolCalls
          }
        }
      })
    }
  }
  const boards = deps.boardsForMessage(entry.anchorMessageId)
  const board = boards.find(b => b.storeKey === entry.storeKey)
  if (!board) return entry
  return {
    type: 'task_board',
    anchorMessageId: entry.anchorMessageId,
    storeKey: board.storeKey,
    document: board.document,
    isActive: board.isActive
  }
}

function rebindTurn(
  turn: ConversationTurn<FlatEntry>,
  byId: Map<string, ChatMessage>,
  deps: FlattenDeps
): ConversationTurn<FlatEntry> {
  const entries = turn.entries.map(entry => rebindFlatEntry(entry, byId, deps))
  const rebound = new Map(turn.entries.map((entry, index) => [entry, entries[index]!]))
  return {
    ...turn,
    entries,
    collapsedEntries: turn.collapsedEntries.map(entry => rebound.get(entry) ?? rebindFlatEntry(entry, byId, deps))
  }
}

export function entryContainsMessageId(entry: FlatEntry, messageId: string): boolean {
  const id = messageId.trim()
  if (!id) return false
  if (entry.type === 'context_compressing') return false
  if (entry.type === 'message') {
    if (entry.message.id === id) return true
    return (entry.trailingToolGroups ?? []).some(
      group => group.message.id === id || group.id === id
    )
  }
  if (entry.type === 'tool_run') {
    return entry.items.some(item =>
      item.kind === 'tools'
        ? item.group.message.id === id || item.group.id === id
        : item.message.id === id
    )
  }
  return entry.anchorMessageId === id
}

export function entryKey(entry: FlatEntry): string {
  if (entry.type === 'context_compressing') return 'context-compressing'
  if (entry.type === 'message') return `message-${entry.message.id}`
  if (entry.type === 'tool_run') {
    return `tool-run-${entry.items
      .map(item => item.kind === 'tools' ? item.group.id : item.message.id)
      .join('-')}`
  }
  return `task-board-${entry.storeKey}-${entry.anchorMessageId}`
}

function entryMessageStatuses(entry: FlatEntry): ChatMessage[] {
  if (entry.type === 'message') return [entry.message]
  if (entry.type === 'tool_run') {
    return entry.items.map(item => item.kind === 'tools' ? item.group.message : item.message)
  }
  return []
}

function entryHasStatus(entry: FlatEntry, statuses: ChatMessage['status'][]): boolean {
  return entryMessageStatuses(entry).some(message => statuses.includes(message.status))
}

function entryHasRunningTool(entry: FlatEntry): boolean {
  return entryMessageStatuses(entry).some(message =>
    message.toolCalls?.some(tool => tool.status === 'running' || tool.status === 'pending')
  )
}

/** Prefix chip on the next real user question. Mid-turn prefix (cut on tool/assistant) matches in-run. */
function prefixChipIsTurnHeader(entry: FlatEntry, all: readonly FlatEntry[]): boolean {
  if (entry.type !== 'message' || !isPrefixCompressionSummaryMessage(entry.message)) {
    return false
  }
  const start = all.indexOf(entry)
  if (start < 0) return false
  for (let i = start + 1; i < all.length; i++) {
    const next = all[i]!
    if (next.type === 'message' && isPrefixCompressionSummaryMessage(next.message)) continue
    return next.type === 'message' && isRealUserTaskMessage(next.message)
  }
  return false
}

function entryIsStickyChrome(entry: FlatEntry): boolean {
  // Task boards are progress chrome, not process to hide — keep running and
  // terminal boards in the collapsed projection (sticky also needs the inline
  // mount). In-progress compression markers are spliced separately.
  return entry.type === 'task_board' || entry.type === 'context_compressing'
}

function entryIsDelivery(entry: FlatEntry): boolean {
  return entry.type === 'message'
    && entry.message.role === 'assistant'
    && assistantHasDeliverableContent(entry.message)
    && !isCompressionSummaryMessage(entry.message)
    && !isEphemeralDesktopNoticeMessage(entry.message)
    && !isToolRunContinuityGlue(entry.message)
}

function toolCallsNeedCollapsedSurface(
  toolCalls: readonly ToolCall[] | undefined,
  host?: ChatMessage
): boolean {
  return (toolCalls ?? []).some(tc => isCollapsedSurfaceToolCall(tc, host))
}

function entryIsInteractive(entry: FlatEntry): boolean {
  if (entry.type === 'tool_run') {
    return entry.items.some(
      item => item.kind === 'tools' && (
        toolCallsNeedCollapsedSurface(item.group.toolCalls, item.group.message)
        || agentTraceNeedsCollapsedSurface(item.group.message.agentTrace)
      )
    )
  }
  if (entry.type === 'message') {
    if (toolCallsNeedCollapsedSurface(entry.message.toolCalls, entry.message)) return true
    if ((entry.trailingToolGroups ?? []).some(group =>
      toolCallsNeedCollapsedSurface(group.toolCalls, group.message)
    )) {
      return true
    }
    // Host tools may already be success while the child frame is still running
    // (or only has ask_user on session / scoped rows).
    return agentTraceNeedsCollapsedSurface(entry.message.agentTrace)
  }
  return false
}

function toolCallVisibleInCollapsed(
  tc: ToolCall,
  host: ChatMessage | undefined,
  keepAsk: boolean
): boolean {
  return isCollapsedSurfaceToolCall(tc, host) || (keepAsk && isAskUserToolCall(tc))
}

function entryTailRoundHasAskUser(entry: FlatEntry): boolean {
  if (entry.type === 'tool_run') {
    for (let i = entry.items.length - 1; i >= 0; i -= 1) {
      const item = entry.items[i]!
      if (item.kind === 'tools') return item.group.toolCalls.some(isAskUserToolCall)
    }
    return false
  }
  if (entry.type !== 'message' || entry.message.role !== 'assistant') return false
  const trailing = entry.trailingToolGroups ?? []
  if (trailing.length > 0) {
    return trailing[trailing.length - 1]!.toolCalls.some(isAskUserToolCall)
  }
  return (entry.message.toolCalls ?? []).some(isAskUserToolCall)
}

/** Turn's last assistant round, or null unless that round carries an `ask_user` call. */
function turnTailAskEntry(entries: readonly FlatEntry[]): FlatEntry | null {
  for (let i = entries.length - 1; i >= 0; i -= 1) {
    const entry = entries[i]!
    if (entry.type === 'task_board' || entry.type === 'context_compressing') continue
    if (entry.type === 'message') {
      const message = entry.message
      if (entry.compact || message.role !== 'assistant') continue
      if (isCompressionSummaryMessage(message)) continue
      if (isEphemeralDesktopNoticeMessage(message)) continue
      if (isToolRunContinuityGlue(message)) continue
    }
    return entryTailRoundHasAskUser(entry) ? entry : null
  }
  return null
}

function filterCollapsedSurfaceToolGroups(
  groups: ToolRunGroup[] | undefined,
  keepAsk = false
): ToolRunGroup[] | undefined {
  if (!groups?.length) return undefined
  const next = groups
    .map(group => ({
      ...group,
      toolCalls: group.toolCalls.filter(tc => toolCallVisibleInCollapsed(tc, group.message, keepAsk))
    }))
    .filter(group => group.toolCalls.length > 0)
  return next.length > 0 ? next : undefined
}

/** True when projecting this kept entry will hide process UI (not just interactive tools). */
function entryContributesHiddenProcess(entry: FlatEntry, keepAsk = false): boolean {
  if (entry.type === 'tool_run') {
    return entry.items.some(
      item => item.kind === 'tools'
        && item.group.toolCalls.some(tc => !toolCallVisibleInCollapsed(tc, item.group.message, keepAsk))
    )
  }
  if (entry.type !== 'message') return false
  if ((entry.trailingToolGroups ?? []).some(group =>
    group.toolCalls.some(tc => !toolCallVisibleInCollapsed(tc, group.message, keepAsk))
  )) {
    return true
  }
  if ((entry.message.toolCalls ?? []).some(tc =>
    !toolCallVisibleInCollapsed(tc, entry.message, keepAsk)
  )) {
    return true
  }
  if ((entry.message.agentTrace?.length ?? 0) > 0) return true
  if (entry.message.thoughts?.trim() || entry.message.reasoning?.trim()) return true
  return false
}

/**
 * Collapsed projection: keep reply body only. Strip process tools attached to
 * the delivery entry (trailingToolGroups / non-interactive toolCalls) so they
 * do not leak under the final content. Interactive tools stay, and so do
 * `run_subagent` hosts whose child still needs a surface (in-flight, or the
 * host already finished while the child is running / still asking).
 */
function projectCollapsedEntry(entry: FlatEntry, keepAsk = false): FlatEntry {
  if (entry.type === 'tool_run') {
    return {
      type: 'tool_run',
      items: entry.items
        .map(item => {
          if (item.kind !== 'tools') return item
          const toolCalls = item.group.toolCalls.filter(tc =>
            toolCallVisibleInCollapsed(tc, item.group.message, keepAsk)
          )
          if (toolCalls.length === 0) return null
          return {
            kind: 'tools' as const,
            group: { ...item.group, toolCalls }
          }
        })
        .filter((item): item is ToolRunItem => item != null)
    }
  }
  if (entry.type !== 'message') return entry
  if (entry.message.role !== 'assistant') return entry
  if (entry.compact || isPrefixCompressionSummaryMessage(entry.message)) return entry
  if (isEphemeralDesktopNoticeMessage(entry.message)) return entry

  const trailingToolGroups = filterCollapsedSurfaceToolGroups(entry.trailingToolGroups, keepAsk)
  return {
    type: 'message',
    message: entry.message,
    contentOnly: true,
    ...(trailingToolGroups ? { trailingToolGroups } : {}),
    ...(entry.compact ? { compact: true } : {}),
    ...(keepAsk ? { tailAsk: true } : {})
  }
}

function projectCollapsedTurn(
  turn: ConversationTurn<FlatEntry>,
  tailAsk: FlatEntry | null = null
): ConversationTurn<FlatEntry> {
  let extraHidden = 0
  const collapsedEntries = turn.collapsedEntries.map(entry => {
    const keepAsk = entry === tailAsk
    if (entryContributesHiddenProcess(entry, keepAsk)) extraHidden += 1
    return projectCollapsedEntry(entry, keepAsk)
  })
  // Drop tool_run shells that lost every tool after interactive filtering.
  const filtered = collapsedEntries.filter(entry =>
    entry.type !== 'tool_run' || entry.items.some(item => item.kind === 'tools')
  )
  return {
    ...turn,
    collapsedEntries: filtered,
    hiddenCount: turn.hiddenCount + extraHidden + (turn.collapsedEntries.length - filtered.length)
  }
}

function findActiveBoard(entries: readonly FlatEntry[]): Extract<FlatEntry, { type: 'task_board' }> | null {
  return entries.find(
    (entry): entry is Extract<FlatEntry, { type: 'task_board' }> =>
      entry.type === 'task_board' && entry.isActive && !isTaskBoardTerminal(entry.document.meta?.status)
  ) ?? null
}

function buildTurnsForEntries(
  entries: readonly FlatEntry[],
  activeBoard: Extract<FlatEntry, { type: 'task_board' }> | null,
  collapseActiveTurns: boolean
): ConversationTurn<FlatEntry>[] {
  return buildConversationTurns(entries, {
    key: entryKey,
    userMessageId: entry =>
      entry.type === 'message'
      && entry.message.role === 'user'
      && !isCompressionSummaryMessage(entry.message)
        ? entry.message.id
        : null,
    isTurnHeader: entry => prefixChipIsTurnHeader(entry, entries),
    isActive: entry => entryHasStatus(entry, ['pending', 'streaming'])
      || entryHasRunningTool(entry)
      || (!!activeBoard && entryContainsMessageId(entry, activeBoard.anchorMessageId)),
    isFailed: entry => entryHasStatus(entry, ['error'])
      || (entry.type === 'task_board' && entry.document.meta?.status === 'failed'),
    isCancelled: entry => entryHasStatus(entry, ['cancelled'])
      || (entry.type === 'task_board' && entry.document.meta?.status === 'cancelled'),
    isSummary: entry =>
      // 下一回合的横幅（压缩摘要后面紧跟真实用户任务）保留：它属于下一回合的标题行，
      // 收起上一回合不该把它带走。
      // 回合中途的压缩摘要（后面没有真实用户任务）属于本回合的执行过程，收起时一并隐藏——
      // 否则工具全收起了，只剩它漂在「工作 xm ys」外面。
      entryIsStickyChrome(entry) || prefixChipIsTurnHeader(entry, entries),
    isDelivery: entryIsDelivery,
    isInteractive: entryIsInteractive
  }, {
    collapseActiveTurns,
    omitDeliveryWhileActive: true
  }).map(turn => {
    // Early-return full turns share the same array ref — leave them untouched.
    if (turn.collapsedEntries === turn.entries) return turn
    const tailAsk = turnTailAskEntry(turn.entries)
    if (!tailAsk) return projectCollapsedTurn(turn)
    const collapsedEntries = turn.collapsedEntries.includes(tailAsk)
      ? turn.collapsedEntries
      : turn.entries.filter(entry => turn.collapsedEntries.includes(entry) || entry === tailAsk)
    return projectCollapsedTurn({
      ...turn,
      collapsedEntries,
      hiddenCount: turn.entries.length - collapsedEntries.length
    }, tailAsk)
  })
}

/**
 * Build flat entries + conversation turns, reusing completed prefix turns when
 * their structure fingerprints still match the previous layout.
 */
export function buildMessageListLayout(options: {
  conversationId: string | null
  messages: readonly ChatMessage[]
  deps: FlattenDeps
  cache: MessageListLayoutCache | null
  /** 「默认收缩执行过程」：进行中回合也可折叠并显示耗时条。 */
  collapseActiveTurns?: boolean
}): MessageListLayoutResult {
  const conversationId = options.conversationId?.trim() || ''
  const messages = options.messages
  const deps = options.deps
  const collapseActiveTurns = options.collapseActiveTurns === true

  if (!conversationId || messages.length === 0) {
    const emptyCache: MessageListLayoutCache = {
      conversationId,
      fingerprints: [],
      entries: [],
      turns: []
    }
    return { entries: [], turns: [], cache: emptyCache, reusablePrefixTurns: 0 }
  }

  const segments = splitMessageTurnSegments(messages)
  const fingerprints = segments.map(segment =>
    turnSegmentFingerprint(messages, segment.start, segment.end, deps)
  )
  const reusablePrefixTurns = matchingCompletedPrefixCount(
    conversationId,
    fingerprints,
    options.cache
  )

  const byId = messageByIdMap(messages)
  let entries: FlatEntry[]
  let turns: ConversationTurn<FlatEntry>[]

  if (reusablePrefixTurns <= 0 || !options.cache) {
    if (options.cache && segments.length > 1) {
      console.info(
        '[messageListLayout] full rebuild (prefix cache miss)',
        conversationId,
        'segments',
        segments.length
      )
    }
    entries = flattenConversationMessages(messages, deps)
    const activeBoard = findActiveBoard(entries)
    turns = buildTurnsForEntries(entries, activeBoard, collapseActiveTurns)
  } else {
    const prefixEntryCount = options.cache.turns
      .slice(0, reusablePrefixTurns)
      .reduce((sum, turn) => sum + turn.entries.length, 0)
    const prefixEntries = options.cache.entries
      .slice(0, prefixEntryCount)
      .map(entry => rebindFlatEntry(entry, byId, deps))
    const suffixStart = segments[reusablePrefixTurns]!.start
    const suffixEntries = flattenConversationMessages(messages.slice(suffixStart), deps)
    entries = [...prefixEntries, ...suffixEntries]

    const activeBoard = findActiveBoard(entries)
    const prefixTurns = options.cache.turns
      .slice(0, reusablePrefixTurns)
      .map(turn => rebindTurn(turn, byId, deps))
    const suffixTurns = buildTurnsForEntries(suffixEntries, activeBoard, collapseActiveTurns)
    turns = [...prefixTurns, ...suffixTurns]
  }

  const cache: MessageListLayoutCache = {
    conversationId,
    fingerprints,
    entries,
    turns
  }
  return { entries, turns, cache, reusablePrefixTurns }
}

function spliceMarkerBefore(
  list: FlatEntry[],
  messageId: string,
  marker: FlatEntry
): boolean {
  const index = list.findIndex(entry => entryContainsMessageId(entry, messageId))
  if (index < 0) return false
  list.splice(index, 0, marker)
  return true
}

/** Before the last delivery bubble, not after it (avoids “chip under the reply”). */
function spliceMarkerBeforeDeliveryOrStart(list: FlatEntry[], marker: FlatEntry) {
  const deliveryIdx = list.findIndex(entryIsDelivery)
  const at = deliveryIdx >= 0 ? deliveryIdx : Math.min(1, list.length)
  list.splice(at, 0, marker)
}

/**
 * Place the in-progress compression marker immediately before the keep-window
 * message (the same insert-before id used when the summary lands). Does not
 * mutate the layout cache.
 *
 * A process-row cut is missing from the collapsed projection: still pin the
 * marker before that turn's delivery (question + chip + reply), not omit and
 * not move to the live last turn. If the keep id is not in this page, use the
 * first visible turn the same way.
 */
export function insertContextCompressingMarker(
  turns: readonly ConversationTurn<FlatEntry>[],
  insertBeforeMessageId: string | undefined,
  fallbackMessageId: string | undefined,
  label: string
): ConversationTurn<FlatEntry>[] {
  const text = label.trim()
  if (!text || turns.length === 0) return [...turns]
  const marker: FlatEntry = { type: 'context_compressing', label: text }
  const targets = [insertBeforeMessageId, fallbackMessageId]
    .map(id => id?.trim() ?? '')
    .filter(id => id.length > 0)

  const next = turns.map(turn => ({
    ...turn,
    entries: [...turn.entries],
    collapsedEntries: [...turn.collapsedEntries]
  }))

  const placeInTurn = (turn: ConversationTurn<FlatEntry>, id: string): boolean => {
    if (!spliceMarkerBefore(turn.entries, id, marker)) return false
    if (!spliceMarkerBefore(turn.collapsedEntries, id, marker)) {
      spliceMarkerBeforeDeliveryOrStart(turn.collapsedEntries, marker)
    }
    return true
  }

  for (const id of targets) {
    for (const turn of next) {
      if (placeInTurn(turn, id)) return next
    }
  }

  const first = next[0]!
  spliceMarkerBeforeDeliveryOrStart(first.entries, marker)
  spliceMarkerBeforeDeliveryOrStart(first.collapsedEntries, marker)
  return next
}
