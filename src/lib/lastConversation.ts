import {
  dropLegacyUnscopedKey,
  onUserStorageScopeChange,
  userStorageKey
} from './userStorageScope'

/**
 * 前缀按账号分桶：`pointer.chat.lastConversationId::<uid>`。
 * 同一浏览器换账号后不能恢复上一个账号的会话，所以作用域必须跟平台会话走。
 */
const STORAGE_KEY_PREFIX = 'pointer.chat.lastConversationId'

/** 改造前的全局 key（不带账号）：旧值无法判断归属，一次性删除、不迁移。 */
export const LAST_CONVERSATION_LEGACY_STORAGE_KEY = 'pointer.chat.lastConversationId'

function storageKey(): string {
  return userStorageKey(STORAGE_KEY_PREFIX)
}

function dropLegacyKeyIfNeeded(): void {
  dropLegacyUnscopedKey(LAST_CONVERSATION_LEGACY_STORAGE_KEY, 'lastConversation')
}

// 启动即清一次：登录态 watcher 可能因为「本来就是 anon」而不触发作用域切换。
dropLegacyKeyIfNeeded()
onUserStorageScopeChange(dropLegacyKeyIfNeeded)

/** Read the last selected conversation id for the current account (app + web localStorage). */
export function readLastConversationId(): string | null {
  try {
    const id = localStorage.getItem(storageKey())?.trim()
    return id || null
  } catch {
    return null
  }
}

/** Persist the active conversation id for the current account (next app open). */
export function writeLastConversationId(conversationId: string): void {
  const id = conversationId.trim()
  if (!id) return
  try {
    localStorage.setItem(storageKey(), id)
  } catch {
    /* ignore quota / private mode */
  }
}

/** Clear when the stored conversation is deleted or no longer restorable. */
export function clearLastConversationId(conversationId?: string): void {
  try {
    const key = storageKey()
    if (conversationId) {
      const cur = localStorage.getItem(key)?.trim()
      if (cur && cur !== conversationId.trim()) return
    }
    localStorage.removeItem(key)
  } catch {
    /* ignore */
  }
}
