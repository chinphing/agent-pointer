import type { ChatMessage } from '../types/chat'

export interface ConversationHydrationState {
  messageCount: number
  messagesLength: number
  hydrated: boolean
  loading: boolean
}

export interface MessagesForChatDispatchOptions {
  /**
   * Message ids already known to exist in the SQLite transcript.
   * When set, only non-persisted rows are cloned into the `sendChat` payload
   * (backend `append_missing` + DB reload remains the source of truth).
   */
  persistedIds?: ReadonlySet<string>
}

/** Whether sending must wait for the canonical persisted transcript. */
export function conversationNeedsHydration(state: ConversationHydrationState): boolean {
  if (state.loading) return true
  // Evicted / failed hydrate can leave hydrated=true with an empty list while
  // meta still says there are rows — treat as not ready (skeleton + reload).
  if (state.messageCount > 0 && state.messagesLength === 0) return true
  if (state.messageCount > 0 && !state.hydrated) return true
  return !state.hydrated && state.messagesLength === 0
}

function isDispatchableMessage(m: ChatMessage): boolean {
  if (m.status === 'pending') return false
  if (m.role === 'assistant' && m.status === 'streaming') return false
  return true
}

/** rawContent is UI-only debug data — never ship it to the backend (wire / DB). */
function cloneWithoutRawContent(m: ChatMessage): ChatMessage {
  // The replacer omits rawContent at every nesting level (top-level,
  // agentTrace[].session, scoped rows) and never serializes the debug payload.
  const clone = JSON.parse(
    JSON.stringify(m, (key, value) => (
      key === 'rawContent' || key === 'bodyEvicted' || key === 'fileChange' || key === 'asideEvicted'
        ? undefined
        : value
    ))
  ) as ChatMessage
  return clone
}

/** Messages included in the next `sendChat` / dispatcher history snapshot. */
export function messagesForChatDispatch(
  messages: ChatMessage[],
  options?: MessagesForChatDispatchOptions
): ChatMessage[] {
  const persisted = options?.persistedIds
  return messages
    .filter(m => {
      if (!isDispatchableMessage(m)) return false
      if (persisted?.has(m.id)) return false
      return true
    })
    .map(cloneWithoutRawContent)
}

/**
 * Messages to ship on `persistAppend` (Done / trim / send failure).
 * Callers should strip ephemeral desktop notices and wire-only attachment fields first.
 *
 * `position` is the only proof a row is on disk. Anything else — a dispatch
 * watermark, a status — can be true while the row still has no place in the
 * transcript, so rows without a position are always sent. The backend skips
 * ids it already has and reports their position back.
 *
 * Scoped sub-agent rows are filtered by the watermark before they get here
 * (`scopedStore.listUnpersistedRows`): their read API does not carry positions,
 * so they never gain one and would otherwise be re-sent forever.
 */
export function messagesForPersistAppend(messages: ChatMessage[]): ChatMessage[] {
  return messages
    .filter(m => {
      if (m.status === 'pending') return false
      if (m.position != null) return false
      return true
    })
    .map(cloneWithoutRawContent)
}

/** Ids safe to treat as on-disk after hydration / append (excludes outbound queue rows). */
export function persistedCandidateMessageIds(messages: ChatMessage[]): string[] {
  return messages.filter(m => m.status !== 'pending').map(m => m.id)
}
