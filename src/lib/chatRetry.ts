import type { ChatMessage, MediaAttachment } from '../types/chat'
import { splitSkillInjections } from './messageNormalizer'

/** What a failed turn needs to be replayed: the original user text + attachments. */
export interface ChatRetryPayload {
  /** Id of the user row being replayed (for logging / de-dupe, not for reuse). */
  sourceMessageId: string
  content: string
  /**
   * The original attachment references, untouched. They already point at
   * persisted bytes (`storageRelPath` / `remoteUrl`), so replaying them does not
   * re-upload or copy anything.
   */
  attachments: MediaAttachment[]
  /** 用户本轮引用的技能 id（重发时重新注入 `<skill>` 块）。 */
  skillIds: string[]
}

/**
 * The user message a failed assistant row should be retried from: the nearest
 * `role: 'user'` row *before* it in the same conversation.
 *
 * Returns `null` when the failure has no user turn in front of it (e.g. the row
 * belongs to an older, already-trimmed history window) — callers must then hide
 * the retry entry instead of offering a no-op button.
 */
export function retrySourceUserMessage(
  messages: readonly ChatMessage[],
  failedMessageId: string
): ChatMessage | null {
  const index = messages.findIndex(m => m.id === failedMessageId)
  if (index < 0) return null
  for (let i = index - 1; i >= 0; i -= 1) {
    const candidate = messages[i]
    if (candidate?.role === 'user') return candidate
  }
  return null
}

/**
 * Replay payload for a failed row, or `null` when there is nothing to replay.
 * Empty text is allowed only when the original user turn carried attachments.
 */
export function chatRetryPayload(
  messages: readonly ChatMessage[],
  failedMessageId: string
): ChatRetryPayload | null {
  const source = retrySourceUserMessage(messages, failedMessageId)
  if (!source) return null
  const attachments = source.attachments ?? []
  // 重试时重新发送用户原文；旧的 `<skill>` 注入块由后端按 skillIds / `/技能` 重新生成。
  const content = splitSkillInjections(source.content ?? '').userText
  if (!content.trim() && attachments.length === 0) return null
  return {
    sourceMessageId: source.id,
    content,
    attachments: [...attachments],
    skillIds: [...(source.uiBindings?.skillIds ?? [])]
  }
}
