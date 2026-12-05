import { describe, expect, it, vi } from 'vitest'
import { handleWorkspaceUpdated } from './sessionHandlers'
import { createMockStreamHandlerContext, sampleConversation } from './testUtils'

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
