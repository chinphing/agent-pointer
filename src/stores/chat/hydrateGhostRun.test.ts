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

async function flushAsync() {
  for (let i = 0; i < 5; i++) {
    await new Promise(resolve => setTimeout(resolve, 0))
  }
}

function idleSnapshot() {
  return { maxConcurrentMain: 4, maxConcurrentCron: 4, lanes: [], pendingRuns: [] }
}

function ghostPage() {
  return {
    messages: [
      { id: 'u1', role: 'user', content: '报销', status: 'done', createdAt: 1000 },
      {
        id: 'a1',
        role: 'assistant',
        content: '预览已组装完成，有 3 项待确认。',
        status: 'streaming',
        createdAt: 2000,
        toolCalls: [{ id: 'tc1', name: 'ask_user', arguments: '{}', status: 'pending' }]
      }
    ],
    positions: [1, 2],
    hasMoreOlder: false,
    hasMoreNewer: false,
    oldestPosition: 1,
    newestPosition: 2,
    messageCount: 2
  }
}

function ghostMeta(id: string) {
  return {
    id,
    title: '报销',
    createdAt: 1000,
    updatedAt: 2000,
    toolRoundsUsed: 0,
    messageCount: 2
  }
}

describe('chat hydrate ghost run', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    localStorage.clear()
    sendChat.mockResolvedValue('run-1')
    cancelChat.mockResolvedValue(undefined)
    onStream.mockImplementation((_handler: (e: StreamEvent) => void) => Promise.resolve(() => {}))
    getPlatformSession.mockResolvedValue({ logged_in: true })
    loadProjects.mockResolvedValue({ items: [], nextCursor: null })
    loadConversationMetas.mockResolvedValue({ items: [ghostMeta('conv-ghost')], nextCursor: null })
    loadConversationMessagesPage.mockResolvedValue(ghostPage())
    saveConversationMeta.mockResolvedValue(undefined)
    getDispatcherQueueSnapshot.mockResolvedValue(idleSnapshot())
    getTaskBoardSnapshot.mockResolvedValue({})
    waitForChatStreamReady.mockResolvedValue(undefined)
  })

  it('服务端队列空闲时，DB 残留的 streaming/pending ask_user 不再复活执行中', async () => {
    const store = useChatStore()
    await store.init()
    await flushAsync()

    expect(store.isConversationGenerating('conv-ghost')).toBe(false)
    const conv = store.conversations.find(c => c.id === 'conv-ghost')!
    const asst = conv.messages.find(m => m.id === 'a1')!
    expect(asst.status).toBe('done')
    expect(asst.toolCalls?.[0]?.status).toBe('failed')
    expect(asst.toolCalls?.[0]?.error).toBe('interrupted')
  })

  it('服务端队列仍有活跃 run 时，刷新后仍恢复执行中', async () => {
    getDispatcherQueueSnapshot.mockResolvedValue({
      ...idleSnapshot(),
      lanes: [
        {
          lane: 'session:conv-ghost',
          active: 1,
          waiting: 0,
          maxConcurrent: 1,
          activeRuns: [{ runId: 'run-live', conversationId: 'conv-ghost' }],
          waiters: []
        }
      ]
    })
    const store = useChatStore()
    await store.init()
    await flushAsync()

    expect(store.isConversationGenerating('conv-ghost')).toBe(true)
    const conv = store.conversations.find(c => c.id === 'conv-ghost')!
    const asst = conv.messages.find(m => m.id === 'a1')!
    expect(asst.status).toBe('streaming')
    expect(asst.toolCalls?.[0]?.status).toBe('pending')
  })
})
