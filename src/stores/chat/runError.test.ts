// @vitest-environment happy-dom

import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { StreamEvent } from '../../types/chat'

const sendChat = vi.hoisted(() => vi.fn())
const cancelChat = vi.hoisted(() => vi.fn())
const onStream = vi.hoisted(() => vi.fn())
const getPlatformSession = vi.hoisted(() => vi.fn())
const loadProjects = vi.hoisted(() => vi.fn())
const loadConversationMetas = vi.hoisted(() => vi.fn())
const loadConversationMessagesPage = vi.hoisted(() => vi.fn())
const saveConversationMeta = vi.hoisted(() => vi.fn())
const getDispatcherQueueSnapshot = vi.hoisted(() => vi.fn())
const getTaskBoardSnapshot = vi.hoisted(() => vi.fn())
const waitForChatStreamReady = vi.hoisted(() => vi.fn())
const deleteConversationMessages = vi.hoisted(() => vi.fn())

vi.mock('../../lib/api', async importOriginal => {
  const actual = await importOriginal<typeof import('../../lib/api')>()
  return {
    ...actual,
    sendChat,
    cancelChat,
    onStream,
    getPlatformSession,
    loadProjects,
    loadConversationMetas,
    loadConversationMessagesPage,
    saveConversationMeta,
    getDispatcherQueueSnapshot,
    getTaskBoardSnapshot,
    waitForChatStreamReady,
    deleteConversationMessages
  }
})

import { useChatStore } from '../chat'

let feedStream: (e: StreamEvent) => void = () => {}

async function flushAsync() {
  for (let i = 0; i < 5; i++) {
    await new Promise(resolve => setTimeout(resolve, 0))
  }
}

describe('chat runError', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    feedStream = () => {}
    sendChat.mockResolvedValue('run-1')
    cancelChat.mockResolvedValue(undefined)
    onStream.mockImplementation((handler: (e: StreamEvent) => void) => {
      feedStream = handler
      return Promise.resolve(() => {})
    })
    getPlatformSession.mockResolvedValue({ logged_in: true })
    loadProjects.mockResolvedValue({ items: [], nextCursor: null })
    loadConversationMetas.mockResolvedValue({ items: [], nextCursor: null })
    loadConversationMessagesPage.mockResolvedValue({
      messages: [],
      hasMoreOlder: false,
      hasMoreNewer: false,
      oldestPosition: null,
      newestPosition: null,
      messageCount: 0
    })
    saveConversationMeta.mockResolvedValue(undefined)
    getDispatcherQueueSnapshot.mockResolvedValue({
      maxConcurrentMain: 4,
      maxConcurrentCron: 4,
      lanes: [],
      pendingRuns: []
    })
    getTaskBoardSnapshot.mockResolvedValue({})
    waitForChatStreamReady.mockResolvedValue(undefined)
    deleteConversationMessages.mockResolvedValue(0)
  })

  it('失败只写运行态，不往正文里加报错卡', async () => {
    const store = useChatStore()
    await store.init()

    await store.sendUserMessage('继续', [])
    const conv = store.current!
    const userMessages = conv.messages.filter(m => m.role === 'user')
    const userMessageId = userMessages[userMessages.length - 1]!.id
    const before = conv.messages.length

    feedStream({
      kind: 'error',
      conversationId: conv.id,
      message: 'error sending request for url (https://api.deepseek.com/v1/chat/completions)'
    })
    await flushAsync()

    // No assistant row of any kind: this is what stacked three identical
    // 「助手消息异常」cards above the next turn.
    expect(conv.messages.length).toBe(before)
    expect(conv.messages.some(m => m.status === 'error')).toBe(false)
    expect(store.runError).toEqual({
      text: 'error sending request for url (https://api.deepseek.com/v1/chat/completions)',
      userMessageId
    })
  })

  it('后端失败后仍会发 Done，状态行不能被它清掉', async () => {
    const store = useChatStore()
    await store.init()

    await store.sendUserMessage('继续', [])
    const conv = store.current!

    feedStream({ kind: 'error', conversationId: conv.id, message: 'boom' })
    await flushAsync()
    expect(store.runError?.text).toBe('boom')

    // `run_chat` emits Done unconditionally, even with `run_outcome=Err`.
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()

    expect(store.isConversationGenerating(conv.id)).toBe(false)
    expect(store.runError?.text).toBe('boom')
  })

  it('下一轮开始时清掉上一轮的状态行', async () => {
    const store = useChatStore()
    await store.init()

    await store.sendUserMessage('继续', [])
    const conv = store.current!
    feedStream({ kind: 'error', conversationId: conv.id, message: 'boom' })
    await flushAsync()
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    expect(store.runError?.text).toBe('boom')

    await store.sendUserMessage('再试一次', [])
    await flushAsync()

    expect(store.runError).toBeNull()
  })

  it('结构化取消事件不产生状态行', async () => {
    const store = useChatStore()
    await store.init()

    await store.sendUserMessage('继续', [])
    const conv = store.current!

    feedStream({ kind: 'cancelled', conversationId: conv.id })
    await flushAsync()

    expect(store.runError).toBeNull()
    expect(store.isConversationGenerating(conv.id)).toBe(false)
  })

  it('成功的一轮不产生状态行', async () => {
    const store = useChatStore()
    await store.init()

    await store.sendUserMessage('你好', [])
    const conv = store.current!

    feedStream({
      kind: 'message_start',
      conversationId: conv.id,
      messageId: 'a1'
    })
    feedStream({ kind: 'delta', messageId: 'a1', text: '在的' })
    feedStream({ kind: 'message_end', messageId: 'a1', content: '在的' })
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()

    expect(store.runError).toBeNull()
  })
})
