import { shallowReactive } from 'vue'

/**
 * Turn-level outcome of a cancelled run.
 *
 * Deliberately **not** a `ChatMessage.status`. A cancelled assistant row is a
 * message, and message rows are replayed to the model as history — a run that
 * stopped before emitting anything used to leave a `status: 'cancelled'` shell
 * behind, which the provider then read as an empty assistant turn. Cancellation
 * belongs to the turn, not to a message, so it lives here keyed by
 * `conversationId` + the turn's anchor user message id.
 *
 * Memory-only by design: after a reload the turn shows no stop caption, which is
 * the pre-existing behaviour and strictly less noise than a caption parked on
 * whatever row happened to be last.
 *
 * Reactive: the row-level `v-memo` in `MessageList` only repaints when its
 * dependency vector moves, and the caption is part of that vector — a plain
 * object here would record the status and then never repaint the row.
 */
export type TurnStatus = 'cancelled'

const state = shallowReactive<Record<string, TurnStatus>>({})

function turnStatusKey(conversationId: string, turnId: string): string {
  return `${conversationId}\u0000${turnId}`
}

export function recordTurnStatus(
  conversationId: string,
  turnId: string,
  status: TurnStatus
): void {
  const conv = conversationId.trim()
  const turn = turnId.trim()
  if (!conv || !turn) return
  state[turnStatusKey(conv, turn)] = status
}

export function turnStatus(
  conversationId: string | null | undefined,
  turnId: string
): TurnStatus | null {
  const conv = conversationId?.trim()
  const turn = turnId.trim()
  if (!conv || !turn) return null
  return state[turnStatusKey(conv, turn)] ?? null
}

export function clearTurnStatus(conversationId: string, turnId: string): void {
  const conv = conversationId.trim()
  const turn = turnId.trim()
  if (!conv || !turn) return
  delete state[turnStatusKey(conv, turn)]
}

/** Test hook: drop every recorded turn status (no production caller). */
export function resetTurnStatusStateForTests(): void {
  for (const key of Object.keys(state)) delete state[key]
}
