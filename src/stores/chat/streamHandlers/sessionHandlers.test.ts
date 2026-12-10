import { describe, expect, it, vi } from 'vitest'
import { handleDone, handleWorkspaceUpdated } from './sessionHandlers'
import { createMockStreamHandlerContext, sampleConversation } from './testUtils'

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
})

describe('handleWorkspaceUpdated', () => {
  it('临时工作区不提示、不改会话状态', () => {
    const conv = sampleConversation('conv-ephemeral')
    conv.workspaceRoot = ''
    conv.workspaceInheritDisabled = false
    conv.workspaceUserSet = false
    const markMetaDirty = vi.fn()
    const showUiToast = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { markMetaDirty, showUiToast })

    handleWorkspaceUpdated(ctx, {
      kind: 'workspace_updated',
      conversationId: conv.id,
      workspaceRoot: '/data/workspaces/default',
      isEphemeralSandbox: true
    })

    expect(conv.workspaceInheritDisabled).toBe(false)
    expect(conv.workspaceUserSet).toBe(false)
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
})
