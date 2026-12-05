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
    waitForChatStreamReady
  }
})

import { useChatStore } from '../chat'

let feedStream: (e: StreamEvent) => void = () => {}

async function flushAsync() {
  for (let i = 0; i < 5; i++) {
    await new Promise(resolve => setTimeout(resolve, 0))
  }
}

describe('chat run_status', () => {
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
  })

  it('显示重试进度，收到空文本与回合结束时清除，且不落历史', async () => {
    const store = useChatStore()
    await store.init()
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})

    await store.sendUserMessage('hi', [])
    const conv = store.current!
    expect(store.isConversationGenerating(conv.id)).toBe(true)
    const messagesBefore = conv.messages.length

    // ① 收到 run_status 后 store 有值
    feedStream({
      kind: 'run_status',
      conversationId: conv.id,
      messageId: '',
      text: '正在重试连接（2/3）…'
    })
    expect(store.runStatusText).toBe('正在重试连接（2/3）…')

    // ② 空 text 清除
    feedStream({ kind: 'run_status', conversationId: conv.id, messageId: '', text: '' })
    expect(store.runStatusText).toBeNull()

    // ③ 回合结束（Done）清除
    feedStream({
      kind: 'run_status',
      conversationId: conv.id,
      messageId: '',
      text: '正在重试连接（3/3）…'
    })
    expect(store.runStatusText).toBe('正在重试连接（3/3）…')
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    expect(store.isConversationGenerating(conv.id)).toBe(false)
    expect(store.runStatusText).toBeNull()

    // 状态行不进消息历史
    expect(conv.messages.length).toBe(messagesBefore)
    expect(conv.messages.some(m => m.content.includes('正在重试连接'))).toBe(false)

    // ④ dispatch 不再走 default 告警
    const unhandled = warn.mock.calls.filter(call =>
      String(call[0]).includes('unhandled event kind')
    )
    expect(unhandled).toHaveLength(0)
    warn.mockRestore()
  })

  it('其它会话的状态行不影响当前会话', async () => {
    const store = useChatStore()
    await store.init()

    await store.sendUserMessage('hi', [])
    const conv = store.current!

    feedStream({
      kind: 'run_status',
      conversationId: 'other-conv',
      messageId: '',
      text: '正在重试连接（1/3）…'
    })
    expect(store.runStatusText).toBeNull()
    expect(store.isConversationGenerating(conv.id)).toBe(true)
  })
})
