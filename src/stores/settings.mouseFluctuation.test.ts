import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { EffectiveSettingsView, UserSettings } from '../types/chat'

const updateUserSettings = vi.hoisted(() => vi.fn())

vi.mock('../lib/theme', () => ({ applyTheme: vi.fn() }))
vi.mock('../lib/api', () => ({
  getSettings: vi.fn(),
  updateUserSettings,
  updatePlatformSettings: vi.fn(),
  updateDebugSessionSettings: vi.fn(),
  setApiKey: vi.fn(),
  clearApiKey: vi.fn(),
  testConnection: vi.fn()
}))

import {
  clampComputerMouseFluctuationPercent,
  DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT,
  MAX_COMPUTER_MOUSE_FLUCTUATION_PERCENT,
  useSettingsStore
} from './settings'

function jsonClone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

describe('settings computerMouseFluctuationPercent', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
  })

  it('defaults to 2 and clamps to the 0–20 range', () => {
    expect(clampComputerMouseFluctuationPercent(undefined)).toBe(
      DEFAULT_COMPUTER_MOUSE_FLUCTUATION_PERCENT
    )
    expect(clampComputerMouseFluctuationPercent(Number.NaN)).toBe(2)
    expect(clampComputerMouseFluctuationPercent(-3)).toBe(0)
    expect(clampComputerMouseFluctuationPercent(7.34)).toBe(7.3)
    expect(clampComputerMouseFluctuationPercent(99)).toBe(
      MAX_COMPUTER_MOUSE_FLUCTUATION_PERCENT
    )
  })

  it('clamps out-of-range merged values and round-trips a saved percent', async () => {
    const store = useSettingsStore()
    expect(store.settings.computerMouseFluctuationPercent).toBe(2)

    store.applyEffectiveView({
      canEditPlatform: false,
      isPlatformAdmin: false,
      isLocalAdmin: false,
      user: jsonClone(store.userSettings),
      platform: jsonClone(store.platformSettings),
      merged: { ...jsonClone(store.settings), computerMouseFluctuationPercent: 30 }
    } as EffectiveSettingsView)
    expect(store.settings.computerMouseFluctuationPercent).toBe(20)

    updateUserSettings.mockImplementation(async (snapshot: UserSettings) => {
      const view: EffectiveSettingsView = {
        canEditPlatform: false,
        isPlatformAdmin: false,
        isLocalAdmin: false,
        user: { ...jsonClone(store.userSettings), ...snapshot },
        platform: jsonClone(store.platformSettings),
        merged: {
          ...jsonClone(store.settings),
          computerMouseFluctuationPercent: snapshot.computerMouseFluctuationPercent
        }
      }
      return view
    })

    await store.saveUser({ computerMouseFluctuationPercent: 7.5 })

    expect(store.userSettings.computerMouseFluctuationPercent).toBe(7.5)
    expect(store.settings.computerMouseFluctuationPercent).toBe(7.5)
  })
})
