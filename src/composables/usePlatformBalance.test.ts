import { describe, expect, it } from 'vitest'
import {
  isLowPlatformBalance,
  LOW_PLATFORM_BALANCE_YUAN,
  shouldShowPlatformBalance
} from './usePlatformBalance'

describe('platform balance display rules', () => {
  it('shows for a logged-in platform account on desktop and web, hidden on standalone', () => {
    expect(shouldShowPlatformBalance(false, true)).toBe(true)
    expect(shouldShowPlatformBalance(true, true)).toBe(false)
    expect(shouldShowPlatformBalance(false, false)).toBe(false)
    expect(shouldShowPlatformBalance(true, false)).toBe(false)
  })

  it('marks finite non-negative balances below the shared threshold as low', () => {
    expect(isLowPlatformBalance(String(LOW_PLATFORM_BALANCE_YUAN - 0.01))).toBe(true)
    expect(isLowPlatformBalance(String(LOW_PLATFORM_BALANCE_YUAN))).toBe(false)
    expect(isLowPlatformBalance('0')).toBe(true)
    expect(isLowPlatformBalance('-1')).toBe(false)
    expect(isLowPlatformBalance('unknown')).toBe(false)
    expect(isLowPlatformBalance(null)).toBe(false)
  })
})
