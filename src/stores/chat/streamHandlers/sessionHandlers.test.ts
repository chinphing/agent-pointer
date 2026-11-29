import { describe, expect, it, vi } from 'vitest'
import { handleWorkspaceUpdated } from './sessionHandlers'
import { createMockStreamHandlerContext, sampleConversation } from './testUtils'

describe('handleWorkspaceUpdated', () => {
  it('临时工作区只提示，不把会话标成已清空', () => {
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
    expect(showUiToast).toHaveBeenCalledTimes(1)
  })

  it('同一个会话只提示一次', () => {
    const conv = sampleConversation('conv-toast-once')
    const showUiToast = vi.fn()
    const ctx = createMockStreamHandlerContext([conv], { showUiToast })
    const event = {
      kind: 'workspace_updated' as const,
      conversationId: conv.id,
      workspaceRoot: '/data/workspaces/default',
      isEphemeralSandbox: true
    }
    handleWorkspaceUpdated(ctx, event)
    handleWorkspaceUpdated(ctx, event)
    expect(showUiToast).toHaveBeenCalledTimes(1)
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
