// 设置页「可启用」区：勾选企业目录里还没下载的技能，必须落到
// `agentSkillOverrides`（后端保存设置时据此触发按需下载）。
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { AvailableOrgSkill } from '../types/chat'

const listSkills = vi.hoisted(() => vi.fn())
const reloadSkillMeta = vi.hoisted(() => vi.fn())
const listAvailableOrgSkills = vi.hoisted(() => vi.fn())
const getEffectiveSkillIds = vi.hoisted(() => vi.fn())
const updateUserSettings = vi.hoisted(() => vi.fn())
const ensureAgentsCatalog = vi.hoisted(() => vi.fn())

vi.mock('../lib/theme', () => ({ applyTheme: vi.fn() }))
vi.mock('../lib/api', () => ({
  getSettings: vi.fn(),
  updateUserSettings,
  updatePlatformSettings: vi.fn(),
  updateDebugSessionSettings: vi.fn(),
  setApiKey: vi.fn(),
  clearApiKey: vi.fn(),
  testConnection: vi.fn(),
  listSkills,
  reloadSkillMeta,
  importSkillZip: vi.fn(),
  listAvailableOrgSkills,
  getEffectiveSkillIds
}))
vi.mock('../composables/useAgentUi', () => ({
  agentsCache: { value: [] },
  ensureAgentsCatalog
}))

import { useSettingsStore } from './settings'
import { useSkillsStore } from './skills'

function orgSkill(overrides: Partial<AvailableOrgSkill> = {}): AvailableOrgSkill {
  return {
    id: 'travel',
    slug: 'travel',
    name: 'travel',
    description: '差旅费报销',
    library: 'org',
    version: '1.0.0',
    sizeBytes: 2048,
    enabled: false,
    ...overrides
  }
}

describe('skills store 可启用清单', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    ensureAgentsCatalog.mockResolvedValue(undefined)
    listSkills.mockResolvedValue([])
    reloadSkillMeta.mockResolvedValue([])
    listAvailableOrgSkills.mockResolvedValue([orgSkill()])
    getEffectiveSkillIds.mockImplementation(async (agentId: string) => ({
      agentId,
      ids: [],
      missing: [],
      defaultEnabled: []
    }))
    updateUserSettings.mockImplementation(async (patch: Record<string, unknown>) => {
      const settings = useSettingsStore()
      return {
        user: { ...JSON.parse(JSON.stringify(settings.userSettings)), ...patch },
        platform: JSON.parse(JSON.stringify(settings.platformSettings)),
        merged: JSON.parse(JSON.stringify(settings.settings)),
        canEditPlatform: true,
        isPlatformAdmin: true,
        isLocalAdmin: true
      }
    })
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('enabledIdsForAgent 读后端解析结果，不再本地合并企业默认技能', async () => {
    const store = useSkillsStore()
    const settings = useSettingsStore()
    // 本地 override 有三个，后端只解析出一个：UI 必须显示后端结果。
    settings.userSettings.agentSkillOverrides = { general: ['a', 'b', 'c'] }
    getEffectiveSkillIds.mockResolvedValue({
      agentId: 'general',
      ids: ['pdf'],
      missing: ['ghost'],
      defaultEnabled: ['travel']
    })

    await store.loadEffectiveIds('general')

    expect(store.enabledIdsForAgent('general')).toEqual(['pdf'])
    expect(store.missingIdsForAgent('general')).toEqual(['ghost'])
    expect(store.defaultEnabledIds('general')).toEqual(['travel'])
  })

  it('勾选未下载的企业技能会写进 agentSkillOverrides', async () => {
    vi.useFakeTimers()
    const store = useSkillsStore()
    await store.load()
    expect(store.available).toHaveLength(1)

    const item = store.available[0]
    // 下载完成后它会离开「可启用」清单（进入注册表）。
    listAvailableOrgSkills.mockResolvedValue([])
    await store.setAvailableEnabled('general', item, true)

    expect(updateUserSettings).toHaveBeenCalledTimes(1)
    const saved = updateUserSettings.mock.calls[0][0] as {
      agentSkillOverrides: Record<string, string[]>
    }
    expect(saved.agentSkillOverrides.general).toContain('travel')
    // 后端下载是异步的：勾选后先给 loading，轮询到落盘再收掉。
    expect(store.isDownloading('travel')).toBe(true)

    await vi.advanceTimersByTimeAsync(1500)
    expect(store.available).toHaveLength(0)
    expect(store.isDownloading('travel')).toBe(false)
  })

  it('取消勾选会把它从 agentSkillOverrides 里去掉', async () => {
    const store = useSkillsStore()
    const settings = useSettingsStore()
    // 已启用（并集里含 travel），但包还没落盘。
    settings.userSettings.agentSkillOverrides = { general: ['travel'] }
    listAvailableOrgSkills.mockResolvedValue([orgSkill({ enabled: true })])
    await store.load()

    await store.setAvailableEnabled('general', store.available[0], false)

    const saved = updateUserSettings.mock.calls[0][0] as {
      agentSkillOverrides: Record<string, string[]>
    }
    expect(saved.agentSkillOverrides.general ?? []).not.toContain('travel')
    expect(store.isDownloading('travel')).toBe(false)
  })

  it('关掉企业默认技能只写该 agent 的 opt-out 键', async () => {
    const store = useSkillsStore()
    const settings = useSettingsStore()
    settings.userSettings.agentSkillOverrides = { general: ['pdf', 'travel'] }
    getEffectiveSkillIds.mockResolvedValue({
      agentId: 'general',
      ids: ['pdf', 'travel'],
      missing: [],
      defaultEnabled: ['travel']
    })
    await store.loadEffectiveIds('general')

    await store.setAgentEnabledIds('general', ['pdf'])

    const calls = updateUserSettings.mock.calls;
    const saved = calls[calls.length - 1][0] as {
      agentSkillOverrides: Record<string, string[]>
    }
    expect(saved.agentSkillOverrides['_orgOptOut:general']).toEqual(['travel'])
    // 旧版全局保留键不再写入。
    expect(saved.agentSkillOverrides._orgOptOut).toBeUndefined()
  })

  it('opt-out 为空时不落盘，并清掉旧的全局键', async () => {
    const store = useSkillsStore()
    const settings = useSettingsStore()
    settings.userSettings.agentSkillOverrides = {
      general: ['pdf', 'travel'],
      _orgOptOut: ['travel']
    }
    getEffectiveSkillIds.mockResolvedValue({
      agentId: 'general',
      ids: ['pdf', 'travel'],
      missing: [],
      defaultEnabled: ['travel']
    })
    await store.loadEffectiveIds('general')

    await store.setAgentEnabledIds('general', ['pdf', 'travel'])

    const calls = updateUserSettings.mock.calls;
    const saved = calls[calls.length - 1][0] as {
      agentSkillOverrides: Record<string, string[]>
    }
    expect(saved.agentSkillOverrides['_orgOptOut:general']).toBeUndefined()
    expect(saved.agentSkillOverrides._orgOptOut).toBeUndefined()
  })
})
