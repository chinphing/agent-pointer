import type { StreamEvent } from '../../../types/chat'
import type { StreamHandlerContext } from './types'

type RunStatus = Extract<StreamEvent, { kind: 'run_status' }>

/**
 * Ephemeral per-conversation status line for the live turn (e.g. the host
 * retrying a failed environment binding).
 *
 * The event arrives before `message_start`, so `messageId` is empty: the line is
 * owned by the conversation run state only. It never touches message rows, so it
 * cannot leak into history or persistence, and an empty `text` clears it.
 */
export function handleRunStatus(ctx: StreamHandlerContext, e: RunStatus) {
  const conversationId = (e.conversationId ?? '').trim()
  if (!conversationId) return
  const text = (e.text ?? '').trim()
  ctx.patchRunState(conversationId, { runStatusText: text || null })
}
