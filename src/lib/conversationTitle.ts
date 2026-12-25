import { t } from '../i18n'
import { imConversationTitle, isImConversation } from './channel-labels'
import { splitSkillInjections } from './messageNormalizer'
import { isRealUserTaskMessage } from './threadLayoutGlue'
import type { ChatMessage, Conversation } from '../types/chat'

/** Legacy / locale variants of the empty-conversation sidebar title. */
const DEFAULT_TITLE_ALIASES = new Set(['新会话', 'New chat'])

/** Locale-aware default title for new conversations. */
export function defaultConversationTitle(): string {
  return t('chat.newConversation')
}

/**
 * @deprecated Prefer `defaultConversationTitle()` / `isDefaultConversationTitle()`.
 * Kept as a zh-CN sentinel so older comparisons and tests keep working.
 */
export const DEFAULT_CONVERSATION_TITLE = '新会话'

export function isDefaultConversationTitle(title: string | null | undefined): boolean {
  const v = (title ?? '').trim()
  if (!v) return true
  if (DEFAULT_TITLE_ALIASES.has(v)) return true
  return v === t('chat.newConversation')
}

/** 用户消息的标题文本：优先气泡展示原文，否则剥掉末尾 `<skill>` 注入块。 */
function userTitleText(message: ChatMessage): string {
  const bubble = message.uiBindings?.bubbleText
  if (bubble !== undefined) return bubble.trim()
  return splitSkillInjections(message.content).userText.trim()
}

/** Sidebar title from first user message when still on the default placeholder. */
export function deriveConversationTitle(conv: Conversation): string | null {
  if (!isDefaultConversationTitle(conv.title)) return null
  const firstUser = conv.messages.find(
    m => isRealUserTaskMessage(m) && (userTitleText(m) || m.content.trim())
  )
  if (isImConversation(conv.id)) {
    return imConversationTitle(conv.id, {
      firstUserText: firstUser ? userTitleText(firstUser) || firstUser.content : undefined
    })
  }
  if (firstUser) {
    const trimmed = userTitleText(firstUser)
    return trimmed.slice(0, 24) || defaultConversationTitle()
  }
  return null
}

export function maybeUpdateConversationTitle(conv: Conversation): boolean {
  const next = deriveConversationTitle(conv)
  if (!next || next === conv.title) return false
  conv.title = next
  return true
}

export function normalizeDefaultConversationTitles(list: Conversation[]): boolean {
  let changed = false
  for (const conv of list) {
    if (maybeUpdateConversationTitle(conv)) changed = true
  }
  return changed
}
