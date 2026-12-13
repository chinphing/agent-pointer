import { beforeEach, describe, expect, it } from 'vitest'
import { applyUiLocale } from './uiLocale'
import {
  buildCompressionNoticeContent,
  buildCompressionProgressLabel,
  isCompressionSummaryContent,
  isInRunCompressionSummaryMessage,
  isParentThreadCompressionProgress,
  isPrefixCompressionSummaryMessage
} from './compressionMessage'

// The copy under test comes from the i18n catalogue, and the UI locale is
// resolved from the host language — pin it so the assertions do not depend on
// the machine locale (jsdom's `navigator.language` follows LC_ALL / LANG).
beforeEach(() => {
  applyUiLocale('zh-CN')
})

describe('compression summary roles', () => {
  it('matches the summary prefix on bare text (sub-agent rounds carry no message)', () => {
    expect(isCompressionSummaryContent('[Conversation summary (auto-compression)]\nbody')).toBe(true)
    expect(isCompressionSummaryContent('  [Conversation summary (auto-compression)\nbody')).toBe(true)
    expect(isCompressionSummaryContent('## Progress\nbody')).toBe(false)
    expect(isCompressionSummaryContent('')).toBe(false)
  })

  it('treats user summaries as prefix and assistant summaries as in-run', () => {
    const prefix = {
      id: 'p',
      role: 'user' as const,
      content: '[Conversation summary (auto-compression)]\nbody',
      status: 'done' as const,
      createdAt: 1
    }
    const inRun = {
      id: 'r',
      role: 'assistant' as const,
      content: '[Conversation summary (auto-compression)]\nmid',
      status: 'done' as const,
      createdAt: 2,
      toolCalls: []
    }
    expect(isPrefixCompressionSummaryMessage(prefix)).toBe(true)
    expect(isInRunCompressionSummaryMessage(prefix)).toBe(false)
    expect(isInRunCompressionSummaryMessage(inRun)).toBe(true)
    expect(isPrefixCompressionSummaryMessage(inRun)).toBe(false)
  })
})

describe('buildCompressionProgressLabel', () => {
  it('uses main-thread copy by default', () => {
    expect(buildCompressionProgressLabel({ scope: 'main' })).toBe('正在压缩较早记录')
  })

  it('includes sub-agent name', () => {
    expect(
      buildCompressionProgressLabel({ scope: 'sub_agent', subAgentName: 'explore' })
    ).toBe('explore 子任务内正在压缩较早记录')
  })

  it('uses parent-thread copy inside the sub-agent frame', () => {
    expect(
      buildCompressionProgressLabel({
        scope: 'sub_agent',
        subAgentName: 'explore',
        inSubAgentFrame: true
      })
    ).toBe('正在压缩较早记录')
  })
})

describe('isParentThreadCompressionProgress', () => {
  it('keeps the lead-thread marker on the parent list', () => {
    expect(isParentThreadCompressionProgress({ scope: 'main' })).toBe(true)
  })

  it('does not park a sub-agent cut on the parent process list', () => {
    expect(isParentThreadCompressionProgress({ scope: 'sub_agent' })).toBe(false)
  })

  it('rejects a missing progress state', () => {
    expect(isParentThreadCompressionProgress(null)).toBe(false)
  })
})

describe('buildCompressionNoticeContent', () => {
  it('does not mention keep-N user turns', () => {
    expect(
      buildCompressionNoticeContent({
        reason: 'budget',
        messagesBefore: 10,
        messagesAfter: 4,
        droppedCount: 6,
        keepRecentUserTurns: 6,
        scope: 'main'
      })
    ).toBe('【压缩】已将较早 6 条对话摘要为 1 条，并保留最近对话原文。')
  })

  it('uses in-run copy for current-turn compression', () => {
    expect(
      buildCompressionNoticeContent({
        reason: 'in_run',
        messagesBefore: 40,
        messagesAfter: 12,
        droppedCount: 28,
        keepRecentUserTurns: 1,
        scope: 'main'
      })
    ).toBe('【压缩】已将当前轮次 28 条过程摘要为 1 条，并保留你的消息与最近原文。')
  })
})
