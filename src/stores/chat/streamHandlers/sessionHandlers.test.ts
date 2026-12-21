import { beforeEach, describe, expect, it, vi } from 'vitest'
import {
  handleDone,
  handleStreamCancelled,
  handleStreamError,
  handleWorkspaceUpdated
} from './sessionHandlers'
import { createMockStreamHandlerContext, sampleConversation } from './testUtils'
import { resetTurnStatusStateForTests, turnStatus } from '../../../lib/turnStatus'

describe('handleStreamError', () => {
  beforeEach(() => resetTurnStatusStateForTests())

  it('没有 messageId 时不往正文里塞报错卡，只写运行态', () => {
    const conv = sampleConversation('conv-err')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleStreamError(ctx, {
      kind: 'error',
      conversationId: conv.id,
      message: 'error sending request for url (https://api.deepseek.com/v1/chat/completions)'
    })

    // The bug: this used to push an empty `status: 'error'` card, so three
    // failed retries stacked three identical「助手消息异常」cards in the thread.
    expect(conv.messages).toHaveLength(1)
    expect(setRunError).toHaveBeenCalledWith(conv.id, {
      text: 'error sending request for url (https://api.deepseek.com/v1/chat/completions)',
      userMessageId: 'u1'
    })
  })

  it('命中空 assistant 壳时移除该行，不留下空错误卡', () => {
    const conv = sampleConversation('conv-err-shell')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      { id: 'a1', role: 'assistant', content: '', status: 'streaming', createdAt: 1 }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleStreamError(ctx, {
      kind: 'error',
      conversationId: conv.id,
      messageId: 'a1',
      message: 'boom'
    })

    expect(conv.messages.map(m => m.id)).toEqual(['u1'])
    expect(setRunError).toHaveBeenCalledWith(conv.id, { text: 'boom', userMessageId: 'u1' })
  })

  it('命中已有正文的 assistant 行时保留正文，不当成错误卡', () => {
    const conv = sampleConversation('conv-err-body')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      {
        id: 'a1',
        role: 'assistant',
        content: '已经写了半截回答',
        status: 'streaming',
        createdAt: 1
      }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleStreamError(ctx, {
      kind: 'error',
      conversationId: conv.id,
      messageId: 'a1',
      message: 'boom'
    })

    // Body stays as a normal reply; failure surfaces as the strip instead.
    expect(conv.messages).toHaveLength(2)
    expect(conv.messages[1]!.status).toBe('done')
    expect(conv.messages[1]!.content).toBe('已经写了半截回答')
    expect(setRunError).toHaveBeenCalledWith(conv.id, { text: 'boom', userMessageId: 'u1' })
  })

  it('取消丢掉空壳行，只把结局记在该轮上', () => {
    const conv = sampleConversation('conv-cancel')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      { id: 'a1', role: 'assistant', content: '', status: 'streaming', createdAt: 1 }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleStreamCancelled(ctx, {
      kind: 'cancelled',
      conversationId: conv.id,
      messageId: 'a1'
    })

    // The empty shell used to survive as a `cancelled` row — a message row that
    // replayed to the model as an empty assistant turn. The stop caption now
    // lives on the turn, so the shell has nothing left to carry.
    expect(conv.messages.map(m => m.id)).toEqual(['u1'])
    expect(turnStatus(conv.id, 'u1')).toBe('cancelled')
    expect(setRunError).not.toHaveBeenCalled()
  })

  it('取消保留已写出的正文，只把结局记在该轮上', () => {
    const conv = sampleConversation('conv-cancel-body')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      { id: 'a1', role: 'assistant', content: '写到一半', status: 'streaming', createdAt: 1 }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleStreamCancelled(ctx, {
      kind: 'cancelled',
      conversationId: conv.id,
      messageId: 'a1'
    })

    expect(conv.messages).toHaveLength(2)
    expect(conv.messages[1]!.content).toBe('写到一半')
    expect(conv.messages[1]!.status).toBe('done')
    expect(turnStatus(conv.id, 'u1')).toBe('cancelled')
    expect(setRunError).not.toHaveBeenCalled()
  })

  it('无 messageId 的取消事件同样记录轮次并丢掉空壳', () => {
    const conv = sampleConversation('conv-cancel-no-id')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      { id: 'a1', role: 'assistant', content: '', status: 'streaming', createdAt: 1 }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleStreamCancelled(ctx, {
      kind: 'cancelled',
      conversationId: conv.id
    })

    expect(conv.messages.map(m => m.id)).toEqual(['u1'])
    expect(turnStatus(conv.id, 'u1')).toBe('cancelled')
    expect(setRunError).not.toHaveBeenCalled()
  })

  it('跳过合成 user 行，锚点落在真实用户回合上', () => {
    const conv = sampleConversation('conv-err-synthetic')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      {
        id: 'env1',
        role: 'user',
        content: '【环境反馈】本回合模型输出异常，请重试',
        status: 'done',
        createdAt: 1
      }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleStreamError(ctx, {
      kind: 'error',
      conversationId: conv.id,
      message: 'boom'
    })

    expect(setRunError).toHaveBeenCalledWith(conv.id, { text: 'boom', userMessageId: 'u1' })
  })
})

describe('handleDone', () => {
  it('成功完成时清掉上一轮遗留的报错卡', () => {
    const conv = sampleConversation('conv-done')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      { id: 'e1', role: 'assistant', content: '', status: 'error', createdAt: 0, errorMessage: 'boom' },
      { id: 'a1', role: 'assistant', content: '好了', status: 'streaming', createdAt: 0 }
    ]
    const pruneStaleErrorMessages = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { pruneStaleErrorMessages })

    handleDone(ctx, { kind: 'done', conversationId: conv.id })

    expect(pruneStaleErrorMessages).toHaveBeenCalledWith(conv.id)
    // Order matters: prune before the append pass can re-persist the card.
    const pruneOrder = pruneStaleErrorMessages.mock.invocationCallOrder[0]!
    const persistOrder = (ctx.persistAppend as ReturnType<typeof vi.fn>).mock.invocationCallOrder[0]!
    expect(pruneOrder).toBeLessThan(persistOrder)
  })

  it('被打断那次运行的 Done 被判定为残留时，仍然把它的行落库', () => {
    // A stop sets the interrupt marker, and the stopped run's Done carries a
    // `startedAtMs` older than it — so this branch always fires on a plain stop.
    // Returning early skipped `persistAppend`, leaving the cancelled partial
    // reply memory-only: no `position`, dropped by the next hydrate, and the
    // turn rendered as an empty gap with no reply and no elapsed chip.
    const conv = sampleConversation('conv-stale-done')
    conv.messages = [
      { id: 'u1', role: 'user', content: '输出1000字关于春节的作文', status: 'done', createdAt: 0, position: 8 },
      { id: 'a1', role: 'assistant', content: '腊月二十三，灶糖的甜香……', status: 'done', createdAt: 1 }
    ]
    const ctx = createMockStreamHandlerContext([conv], {
      consumeStaleDoneAfterInterrupt: () => true
    })

    handleDone(ctx, { kind: 'done', conversationId: conv.id, startedAtMs: 1 })

    expect(ctx.persistAppend).toHaveBeenCalledWith(conv.id)
  })

  it('成功完成时不动运行态报错条（后端失败也会发 Done）', () => {
    const conv = sampleConversation('conv-done-clear')
    conv.messages = [
      { id: 'u1', role: 'user', content: '继续', status: 'done', createdAt: 0 },
      { id: 'a1', role: 'assistant', content: '好了', status: 'streaming', createdAt: 0 }
    ]
    const setRunError = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { setRunError })

    handleDone(ctx, { kind: 'done', conversationId: conv.id })

    // `run_chat` emits Done unconditionally, including `run_outcome=Err`.
    // Clearing here would erase the strip before the user ever sees it.
    expect(setRunError).not.toHaveBeenCalled()
  })
})

describe('handleWorkspaceUpdated', () => {
  it('临时工作区不提示、不改会话状态', () => {
    const conv = sampleConversation('conv-ephemeral')
    conv.workspaceRoot = ''
    const markMetaDirty = vi.fn()
    const showUiToast = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { markMetaDirty, showUiToast })

    handleWorkspaceUpdated(ctx, {
      kind: 'workspace_updated',
      conversationId: conv.id,
      workspaceRoot: '/data/workspaces/default',
      isEphemeralSandbox: true
    })

    expect(conv.workspaceRoot).toBe('')
    expect(markMetaDirty).not.toHaveBeenCalled()
    expect(showUiToast).not.toHaveBeenCalled()
  })

  it('非临时工作区照常写入并持久化', () => {
    const conv = sampleConversation('conv-project')
    const markMetaDirty = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { markMetaDirty })
    handleWorkspaceUpdated(ctx, {
      kind: 'workspace_updated',
      conversationId: conv.id,
      workspaceRoot: '/data/workspaces/projx',
      isEphemeralSandbox: false
    })
    expect(conv.workspaceRoot).toBe('/data/workspaces/projx')
    expect(markMetaDirty).toHaveBeenCalledWith(conv.id)
  })

  it('已有非空工作区不被后端事件改写', () => {
    const conv = sampleConversation('conv-worktree')
    conv.workspaceRoot = '/workspace/worktree'
    const markMetaDirty = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { markMetaDirty })
    handleWorkspaceUpdated(ctx, {
      kind: 'workspace_updated',
      conversationId: conv.id,
      workspaceRoot: '/data/workspaces/default',
      isEphemeralSandbox: false
    })
    expect(conv.workspaceRoot).toBe('/workspace/worktree')
    expect(markMetaDirty).not.toHaveBeenCalled()
  })

  it('旧 sandbox 路径仍接受后端回落的默认工作区', () => {
    const conv = sampleConversation('conv-legacy-sandbox')
    conv.workspaceRoot = '/tmp/pointer/session-sandboxes/conv-legacy/workspace'
    const markMetaDirty = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { markMetaDirty })
    handleWorkspaceUpdated(ctx, {
      kind: 'workspace_updated',
      conversationId: conv.id,
      workspaceRoot: '/data/workspaces/default',
      isEphemeralSandbox: false
    })
    expect(conv.workspaceRoot).toBe('/data/workspaces/default')
    expect(markMetaDirty).toHaveBeenCalledWith(conv.id)
  })
})
