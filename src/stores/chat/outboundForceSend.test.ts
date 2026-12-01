// @vitest-environment happy-dom

import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { StreamEvent } from '../../types/chat'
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

/** 捕获 store 的流事件入口（init 里通过 onStream 绑定）。 */
let feedStream: (e: StreamEvent) => void = () => {}

/** 让挂起的微任务 / 宏任务全部跑完（队列推进由微任务触发）。 */
async function flushAsync() {
  for (let i = 0; i < 5; i++) {
    await new Promise(resolve => setTimeout(resolve, 0))
  }
}

/** 每次 sendChat 携带的最后一条用户消息 = 这一轮发出去的内容。 */
function sentContents(): string[] {
  return sendChat.mock.calls.map(call => {
    const messages = call[0].messages as { role: string; content: string }[]
    return messages[messages.length - 1]!.content
  })
}

function queuedContents(store: ReturnType<typeof useChatStore>, convId: string): string[] {
  return store.outboundQueueItems(convId).map(item => item.content)
}

describe('chat forceSendOutbound', () => {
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

  /**
   * 复现用户报的现象：会话在跑 + 队列 [A, B] 时插队发 C。
   * 被打断回合的 Done 落在 cancel 回执与 drain 之间，队列第一条 A 也被发出去。
   */
  it('晚到的被打断回合 Done 不会再发出队列第一条', async () => {
    const store = useChatStore()
    await store.init()
    expect(typeof feedStream).toBe('function')

    await store.sendUserMessage('T1')
    const conv = store.current!
    expect(sentContents()).toEqual(['T1'])

    await store.sendUserMessage('A')
    await store.sendUserMessage('B')
    await store.sendUserMessage('C')
    expect(queuedContents(store, conv.id)).toEqual(['A', 'B', 'C'])
    const cId = store.outboundQueueItems(conv.id)[2]!.id

    // cancel RPC 挂起，模拟「回执比流事件慢」的真实时序。
    let resolveCancel: () => void = () => {}
    cancelChat.mockImplementation(() => new Promise<void>(resolve => { resolveCancel = resolve }))

    const pending = store.forceSendOutbound(conv.id, cId)
    await flushAsync()
    expect(sentContents()).toEqual(['T1'])

    // 被打断回合的 Done 在 cancel 回执之前到达，并推进了一次队列。
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    expect(sentContents()).toEqual(['T1', 'C'])

    resolveCancel()
    await pending
    await flushAsync()

    // 取消回执回来时新回合已接管，不得再发队列下一条。
    expect(sentContents()).toEqual(['T1', 'C'])
    expect(queuedContents(store, conv.id)).toEqual(['A', 'B'])
  })

  it('插队那条结束后，队列按原顺序继续发', async () => {
    const store = useChatStore()
    await store.init()
    await store.sendUserMessage('T1')
    const conv = store.current!
    await store.sendUserMessage('A')
    await store.sendUserMessage('B')
    await store.sendUserMessage('C')
    const cId = store.outboundQueueItems(conv.id)[2]!.id

    let resolveCancel: () => void = () => {}
    cancelChat.mockImplementation(() => new Promise<void>(resolve => { resolveCancel = resolve }))

    const pending = store.forceSendOutbound(conv.id, cId)
    await flushAsync()
    // 被打断回合的 Done 先到（同时消费掉插队守卫），插队那条发出。
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    resolveCancel()
    await pending
    await flushAsync()
    expect(sentContents()).toEqual(['T1', 'C'])
    expect(queuedContents(store, conv.id)).toEqual(['A', 'B'])

    // 插队回合真正结束 → 队列继续，顺序不变。
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    expect(sentContents()).toEqual(['T1', 'C', 'A'])
    expect(queuedContents(store, conv.id)).toEqual(['B'])

    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    expect(sentContents()).toEqual(['T1', 'C', 'A', 'B'])
    expect(queuedContents(store, conv.id)).toEqual([])
  })

  it('队列里只有插队这条时不多发也不清空别的会话', async () => {
    const store = useChatStore()
    await store.init()
    await store.sendUserMessage('T1')
    const conv = store.current!
    await store.sendUserMessage('C')
    const cId = store.outboundQueueItems(conv.id)[0]!.id

    let resolveCancel: () => void = () => {}
    cancelChat.mockImplementation(() => new Promise<void>(resolve => { resolveCancel = resolve }))

    const pending = store.forceSendOutbound(conv.id, cId)
    await flushAsync()
    feedStream({ kind: 'done', conversationId: conv.id })
    await flushAsync()
    resolveCancel()
    await pending
    await flushAsync()

    expect(sentContents()).toEqual(['T1', 'C'])
    expect(queuedContents(store, conv.id)).toEqual([])
  })

  /** 同源路径：两次「出队派发」撞在一起时，只有一次能出队。 */
  it('并发两次推进队列只出队一条', async () => {
    const store = useChatStore()
    await store.init()
    await store.sendUserMessage('T1')
    const conv = store.current!

    await store.sendUserMessage('A')
    await store.sendUserMessage('B')
    const [aId, bId] = store.outboundQueueItems(conv.id).map(item => item.id)
    expect(queuedContents(store, conv.id)).toEqual(['A', 'B'])

    // 出队前的历史加载会 await：这段窗口正是两次推进能各出队一条的地方。
    const page = store.messagePageByConv[conv.id]
    expect(page).toBeTruthy()
    store.messagePageByConv[conv.id] = { ...page!, hasMoreNewer: true }

    const first = store.forceSendOutbound(conv.id, aId!)
    const second = store.forceSendOutbound(conv.id, bId!)
    await Promise.all([first, second])
    await flushAsync()

    // 后一次插队把 B 提到队首，最终只发 B；A 仍留在队列里等这一轮结束。
    expect(sentContents()).toEqual(['T1', 'B'])
    expect(queuedContents(store, conv.id)).toEqual(['A'])
  })
})
