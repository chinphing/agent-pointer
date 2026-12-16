import type { AgentTrace, ToolCall } from '../types/chat'
import { askUserQuestionIsDrawable } from './askUser'
import { isPendingAskUserToolCall } from './messageTooling'
import { findSubTrace, isSubAgentTraceTerminal } from './subAgentSession'

/**
 * Top-of-composer ask_user banner state (design doc §4).
 *
 * The banner owns the **sub-agent** pending-`ask_user` surface: frames / collapsed
 * turns no longer retain anything for ask_user, so the queue is derived from the
 * conversation's scoped rows (deep sub-agents included). The lead agent's own
 * question stays inline in the transcript and is not queued here.
 */

/** How long「已选择 X」stays after submit before the banner moves on (D-C3). */
export const ASK_USER_BANNER_LINGER_MS = 2000

export type AskUserBannerLinger = {
  /** The answered tool call (used to keep the confirmation tied to one answer). */
  toolCallId: string
  selected: string[]
  /** Wall clock (ms) when the confirmation stops being shown. */
  expiresAt: number
  /** Pending ids seen at submit time — a brand-new one replaces the linger. */
  knownPendingIds: string[]
}

export type AskUserBannerView =
  | { kind: 'linger'; selected: string[]; remaining: number }
  | { kind: 'ask'; toolCall: ToolCall; remaining: number }

/** Rows that may carry ask_user tool calls (lead messages or scoped rows). */
export type AskUserBannerRow = {
  toolCalls?: readonly ToolCall[] | undefined
  /** Scoped-row linkage: the spawn that issued the ask_user (= `AgentTrace.id`). */
  agentInstanceId?: string
  traceId?: string
  taskId?: string
}

/**
 * Trace of the sub-agent spawn that owns `row`, or undefined when it cannot be tied
 * to one.
 *
 * A resumed sub-agent shares `trace.id` across execution segments, so a multi-match
 * only resolves through the row's host `run_subagent` call (`parentToolCallId`);
 * ambiguous rows stay undefined and the caller must fail open (keep showing).
 */
function owningTrace(
  row: AskUserBannerRow,
  traces: readonly AgentTrace[]
): AgentTrace | undefined {
  const spawn = (row.agentInstanceId ?? '').trim()
  const hint = (row.traceId ?? '').trim()
  const pool = spawn
    ? traces.filter(t => (t.agentInstanceId ?? '').trim() === spawn || (t.id ?? '').trim() === spawn)
    : hint
      ? traces.filter(t => (t.id ?? '').trim() === hint || (t.agentInstanceId ?? '').trim() === hint)
      : []
  if (pool.length === 1) return pool[0]
  if (pool.length > 1) {
    const hostId = (row.taskId ?? '').trim()
      || (hint.includes(':') ? hint.slice(0, hint.indexOf(':')).trim() : hint)
    if (!hostId) return undefined
    return pool.find(t => (t.parentToolCallId ?? '').trim() === hostId)
  }
  if (!hint) return undefined
  return findSubTrace([...traces], hint, spawn || undefined)
}

/**
 * Pending / running `ask_user` tool calls in display order, de-duplicated by id.
 * Works for lead messages and scoped (deep sub-agent) rows alike.
 *
 * Only calls the option card can draw are queued: while `ask_user` streams its
 * arguments there is no question to render, and showing the shell anyway would put an
 * empty bar above the composer. The question appears as soon as it is parseable.
 *
 * When `traces` (the merged sub-agent trace tree) is given, a row whose owning
 * sub-agent already ended is skipped: its waiter died with it (restart / hard
 * cancel) and the row itself was never closed. Unknown owner → keep showing.
 */
export function pendingAskUserToolCalls(
  rows: readonly AskUserBannerRow[] | undefined,
  traces?: readonly AgentTrace[]
): ToolCall[] {
  const out: ToolCall[] = []
  const seen = new Set<string>()
  for (const row of rows ?? []) {
    if (traces?.length) {
      const trace = owningTrace(row, traces)
      if (trace && isSubAgentTraceTerminal(trace.status)) continue
    }
    for (const tc of row.toolCalls ?? []) {
      if (!isPendingAskUserToolCall(tc)) continue
      if (!askUserQuestionIsDrawable(tc)) continue
      const id = tc.id?.trim()
      if (!id || seen.has(id)) continue
      seen.add(id)
      out.push(tc)
    }
  }
  return out
}

/**
 * What the banner should show right now (D-C2 queue + D-C3 linger).
 *
 * - A live linger wins, unless a pending question the user has not seen yet
 *   appeared after the submit — then that one replaces the confirmation.
 * - Otherwise the earliest pending question is shown, with the remaining count.
 */
export function resolveAskUserBannerView(
  pending: readonly ToolCall[],
  linger: AskUserBannerLinger | null,
  now: number
): AskUserBannerView | null {
  if (linger && linger.expiresAt > now) {
    const known = new Set(linger.knownPendingIds)
    const fresh = pending.find(tc => !known.has(tc.id?.trim() ?? ''))
    if (!fresh) {
      return { kind: 'linger', selected: linger.selected, remaining: pending.length }
    }
  }
  const first = pending[0]
  if (!first) return null
  return { kind: 'ask', toolCall: first, remaining: pending.length - 1 }
}

/** Linger record for a just-submitted answer. */
export function createAskUserLinger(options: {
  toolCallId: string
  selected: readonly string[]
  knownPendingIds: readonly string[]
  now: number
  lingerMs?: number
}): AskUserBannerLinger {
  const lingerMs = options.lingerMs ?? ASK_USER_BANNER_LINGER_MS
  return {
    toolCallId: options.toolCallId,
    selected: [...options.selected],
    expiresAt: options.now + lingerMs,
    knownPendingIds: options.knownPendingIds.map(id => id.trim()).filter(Boolean)
  }
}
