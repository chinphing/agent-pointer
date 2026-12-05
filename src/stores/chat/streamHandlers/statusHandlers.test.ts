import { describe, expect, it, vi } from 'vitest'
import { handleRunStatus } from './statusHandlers'
import { createMockStreamHandlerContext, sampleConversation } from './testUtils'

describe('statusHandlers', () => {
  it('handleRunStatus stores the line on the conversation run state', () => {
    const patchRunState = vi.fn()
    const ctx = createMockStreamHandlerContext([sampleConversation()], { patchRunState })
    handleRunStatus(ctx, {
      kind: 'run_status',
      conversationId: 'conv1',
      messageId: '',
      text: '正在重试连接（2/3）…'
    })
    expect(patchRunState).toHaveBeenCalledWith('conv1', {
      runStatusText: '正在重试连接（2/3）…'
    })
  })

  it('handleRunStatus clears the line on empty text', () => {
    const patchRunState = vi.fn()
    const ctx = createMockStreamHandlerContext([sampleConversation()], { patchRunState })
    handleRunStatus(ctx, {
      kind: 'run_status',
      conversationId: 'conv1',
      messageId: '',
      text: ''
    })
    expect(patchRunState).toHaveBeenCalledWith('conv1', { runStatusText: null })
  })

  it('handleRunStatus ignores events without a conversation id', () => {
    const patchRunState = vi.fn()
    const ctx = createMockStreamHandlerContext([sampleConversation()], { patchRunState })
    handleRunStatus(ctx, {
      kind: 'run_status',
      conversationId: '   ',
      messageId: '',
      text: '重试中'
    })
    expect(patchRunState).not.toHaveBeenCalled()
  })

  it('handleRunStatus never writes message rows', () => {
    const conv = sampleConversation()
    const ctx = createMockStreamHandlerContext([conv])
    handleRunStatus(ctx, {
      kind: 'run_status',
      conversationId: 'conv1',
      messageId: '',
      text: '正在重试连接（1/3）…'
    })
    expect(conv.messages).toHaveLength(0)
  })
})
