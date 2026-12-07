import { describe, expect, it } from 'vitest'
import { nextPollDelayMs } from './pollBackoff'

const WORKSPACE_REFRESH = { baseMs: 1_500, maxMs: 30_000 }

describe('nextPollDelayMs', () => {
  it('returns the normal cadence after a success', () => {
    expect(nextPollDelayMs(1_500, true, WORKSPACE_REFRESH)).toBe(1_500)
    // 退避到很慢之后，只要成功一次就立刻回到正常节奏。
    expect(nextPollDelayMs(24_000, true, WORKSPACE_REFRESH)).toBe(1_500)
  })

  it('doubles the delay while failures continue', () => {
    let delay = 1_500
    const seen: number[] = []
    for (let attempt = 0; attempt < 4; attempt += 1) {
      delay = nextPollDelayMs(delay, false, WORKSPACE_REFRESH)
      seen.push(delay)
    }
    expect(seen).toEqual([3_000, 6_000, 12_000, 24_000])
  })

  it('caps at maxMs and stays there', () => {
    expect(nextPollDelayMs(24_000, false, WORKSPACE_REFRESH)).toBe(30_000)
    expect(nextPollDelayMs(30_000, false, WORKSPACE_REFRESH)).toBe(30_000)
  })

  it('treats a missing or broken current delay as a first failure', () => {
    expect(nextPollDelayMs(0, false, WORKSPACE_REFRESH)).toBe(3_000)
    expect(nextPollDelayMs(Number.NaN, false, WORKSPACE_REFRESH)).toBe(3_000)
    expect(nextPollDelayMs(-5, false, WORKSPACE_REFRESH)).toBe(3_000)
  })

  it('never exceeds a maxMs that is smaller than the doubled base', () => {
    expect(nextPollDelayMs(1_000, false, { baseMs: 1_000, maxMs: 1_200 })).toBe(1_200)
  })
})
