// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from 'vitest'
import {
  LAST_CONVERSATION_LEGACY_STORAGE_KEY,
  clearLastConversationId,
  readLastConversationId,
  writeLastConversationId
} from './lastConversation'
import { resetUserStorageScopeForTests, setUserStorageScope } from './userStorageScope'

const STORAGE_KEY_PREFIX = 'pointer.chat.lastConversationId'
const scopedKey = (scope: string) => `${STORAGE_KEY_PREFIX}::${scope}`

describe('lastConversation', () => {
  beforeEach(() => {
    localStorage.clear()
    setUserStorageScope(null)
    resetUserStorageScopeForTests()
  })

  it('reads and writes the active conversation id', () => {
    expect(readLastConversationId()).toBeNull()
    writeLastConversationId('conv-a')
    expect(localStorage.getItem(scopedKey('anon'))).toBe('conv-a')
    expect(readLastConversationId()).toBe('conv-a')
  })

  it('ignores blank ids on write', () => {
    writeLastConversationId('   ')
    expect(readLastConversationId()).toBeNull()
  })

  it('clears only when the stored id matches', () => {
    writeLastConversationId('conv-a')
    clearLastConversationId('conv-b')
    expect(readLastConversationId()).toBe('conv-a')
    clearLastConversationId('conv-a')
    expect(readLastConversationId()).toBeNull()
  })

  it('clears unconditionally when no id is passed', () => {
    writeLastConversationId('conv-a')
    clearLastConversationId()
    expect(readLastConversationId()).toBeNull()
  })

  it('keeps one pointer per platform account', () => {
    setUserStorageScope('alice')
    writeLastConversationId('conv-alice')

    setUserStorageScope('bob')
    // 换账号后不能恢复上一个账号的会话。
    expect(readLastConversationId()).toBeNull()
    writeLastConversationId('conv-bob')

    setUserStorageScope('alice')
    expect(readLastConversationId()).toBe('conv-alice')
    setUserStorageScope('bob')
    expect(readLastConversationId()).toBe('conv-bob')
  })

  it('drops the pre-isolation unscoped key instead of migrating it', () => {
    localStorage.setItem(LAST_CONVERSATION_LEGACY_STORAGE_KEY, 'conv-legacy')
    setUserStorageScope('carol')
    expect(localStorage.getItem(LAST_CONVERSATION_LEGACY_STORAGE_KEY)).toBeNull()
    // 旧值无法判断归属，迁给谁都可能打开别人的会话。
    expect(readLastConversationId()).toBeNull()
  })
})
