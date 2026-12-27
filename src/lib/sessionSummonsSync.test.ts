// @vitest-environment node
import { beforeEach, describe, expect, it, vi } from 'vitest'

const apiMock = vi.hoisted(() => ({
  getConversationSummons: vi.fn(),
  setConversationSummons: vi.fn()
}))

vi.mock('./api', () => apiMock)

import {
  clearConversationSummonExpert,
  sessionSummonsChangedConversationId,
  sessionSummonsRevision
} from './sessionSummonsSync'

beforeEach(() => {
  apiMock.getConversationSummons.mockReset()
  apiMock.setConversationSummons.mockReset()
  apiMock.setConversationSummons.mockResolvedValue(undefined)
})

describe('clearConversationSummonExpert', () => {
  it('clears expertId, keeps skillIds and notifies Composer', async () => {
    apiMock.getConversationSummons.mockResolvedValue({
      expertId: 'com.example.expert',
      skillIds: ['skill-b', 'skill-a']
    })
    const revBefore = sessionSummonsRevision.value

    const cleared = await clearConversationSummonExpert(' conv-1 ')

    expect(cleared).toBe(true)
    expect(apiMock.getConversationSummons).toHaveBeenCalledWith('conv-1')
    expect(apiMock.setConversationSummons).toHaveBeenCalledWith('conv-1', {
      expertId: null,
      skillIds: ['skill-a', 'skill-b']
    })
    expect(sessionSummonsRevision.value).toBe(revBefore + 1)
    expect(sessionSummonsChangedConversationId.value).toBe('conv-1')
  })

  it('does nothing when the conversation has no expert summon', async () => {
    apiMock.getConversationSummons.mockResolvedValue({ expertId: null, skillIds: ['skill-a'] })
    const revBefore = sessionSummonsRevision.value

    await expect(clearConversationSummonExpert('conv-2')).resolves.toBe(false)

    expect(apiMock.setConversationSummons).not.toHaveBeenCalled()
    expect(sessionSummonsRevision.value).toBe(revBefore)
  })

  it('does nothing without a conversation id', async () => {
    const revBefore = sessionSummonsRevision.value

    await expect(clearConversationSummonExpert('  ')).resolves.toBe(false)
    await expect(clearConversationSummonExpert(undefined)).resolves.toBe(false)

    expect(apiMock.getConversationSummons).not.toHaveBeenCalled()
    expect(apiMock.setConversationSummons).not.toHaveBeenCalled()
    expect(sessionSummonsRevision.value).toBe(revBefore)
  })

  it('warns and does not notify when the read fails', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    apiMock.getConversationSummons.mockRejectedValue(new Error('boom'))
    const revBefore = sessionSummonsRevision.value

    await expect(clearConversationSummonExpert('conv-3')).resolves.toBe(false)

    expect(warn).toHaveBeenCalled()
    expect(apiMock.setConversationSummons).not.toHaveBeenCalled()
    expect(sessionSummonsRevision.value).toBe(revBefore)
    warn.mockRestore()
  })

  it('warns and does not notify when the write fails', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    apiMock.getConversationSummons.mockResolvedValue({ expertId: 'expert-1', skillIds: [] })
    apiMock.setConversationSummons.mockRejectedValue(new Error('write failed'))
    const revBefore = sessionSummonsRevision.value

    await expect(clearConversationSummonExpert('conv-4')).resolves.toBe(false)

    expect(warn).toHaveBeenCalled()
    expect(sessionSummonsRevision.value).toBe(revBefore)
    warn.mockRestore()
  })
})
