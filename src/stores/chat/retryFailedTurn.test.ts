// @vitest-environment happy-dom

import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { ChatMessage, MediaAttachment, StreamEvent } from '../../types/chat'
import { resetTurnElapsedStateForTests } from '../../lib/turnElapsed'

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

/** 每条 sendChat 携带的最后一条消息 = 这一轮真正发出去的东西。 */
function lastSentMessage(): ChatMessage {
  const calls = sendChat.mock.calls
  const messages = calls[calls.length - 1]![0].messages as ChatMessage[]
  return messages[messages.length - 1]!
}

const zip: MediaAttachment = {
  id: 'att-1',
  kind: 'file',
  mimeType: 'application/zip',
  fileName: '报销材料.zip',
  sizeBytes: 2048,
  storageRelPath: 'chat-attachments/c1/att-1/报销材料.zip'
}

function errorRow(id: string): ChatMessage {
  return {
    id,
    role: 'assistant',
    content: '',
    status: 'error',
    createdAt: Date.now(),
    errorMessage: '容器创建超时'
  }
}

/** 发一条带附件的 user 回合，然后让该回合结束（generating 归零）。 */
async function seedFailedTurn(store: ReturnType<typeof useChatStore>) {
  await store.sendUserMessage('把这份报销材料过一遍', [zip])
  const conv = store.current!
  feedStream({ kind: 'done', conversationId: conv.id })
  await flushAsync()
  expect(store.isConversationGenerating(conv.id)).toBe(false)
  conv.messages.push(errorRow('err-1'))
  return conv
}

describe('chat retryFailedTurn', () => {
  beforeEach(async () => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    resetTurnElapsedStateForTests()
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

  it('用前置 user 消息的原文与附件重发，附件引用原样复用', async () => {
    const store = useChatStore()
    await store.init()
    await seedFailedTurn(store)
    expect(sendChat).toHaveBeenCalledTimes(1)

    const ok = await store.retryFailedTurn('err-1')
    await flushAsync()

    expect(ok).toBe(true)
    expect(sendChat).toHaveBeenCalledTimes(2)
    const sent = lastSentMessage()
    expect(sent.role).toBe('user')
    expect(sent.content).toBe('把这份报销材料过一遍')
    // 复用已有附件引用：id / storageRelPath 不变，没有重新上传或复制。
    expect(sent.attachments).toEqual([zip])
  })

  it('没有前置 user 消息时不发送', async () => {
    const store = useChatStore()
    await store.init()
    await store.sendUserMessage('第一轮')
    const conv = store.current!
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    conv.messages.length = 0
    conv.messages.push(errorRow('err-1'))

    const ok = await store.retryFailedTurn('err-1')
    await flushAsync()

    expect(ok).toBe(false)
    expect(sendChat).toHaveBeenCalledTimes(1)
  })

  it('回合进行中不重发', async () => {
    const store = useChatStore()
    await store.init()
    const conv = await seedFailedTurn(store)
    // 重新开一个回合：generating 为 true。
    await store.sendUserMessage('另一个问题')
    expect(store.isConversationGenerating(conv.id)).toBe(true)
    const sentBefore = sendChat.mock.calls.length

    const ok = await store.retryFailedTurn('err-1')
    await flushAsync()

    expect(ok).toBe(false)
    expect(sendChat.mock.calls.length).toBe(sentBefore)
  })
})
