// 设置页「可启用」区：勾选企业目录里还没下载的技能，必须落到
// `agentSkillState`（后端保存设置时据此触发按需下载）。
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
    // 本地开关有三个，后端只解析出一个：UI 必须显示后端结果。
    settings.userSettings.agentSkillState = { general: { a: 'on', b: 'on', c: 'on' } }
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

  it('勾选未下载的企业技能会写进 agentSkillState', async () => {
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
      agentSkillState: Record<string, Record<string, 'on' | 'off'>>
    }
    // 只记「比默认多出来」的项。
    expect(saved.agentSkillState.general).toEqual({ travel: 'on' })
    // 后端下载是异步的：勾选后先给 loading，轮询到落盘再收掉。
    expect(store.isDownloading('travel')).toBe(true)

    await vi.advanceTimersByTimeAsync(1500)
    expect(store.available).toHaveLength(0)
    expect(store.isDownloading('travel')).toBe(false)
  })

  it('enableAvailableAndWait 启用并等到下载完成后返回本地技能 id', async () => {
    vi.useFakeTimers()
    const store = useSkillsStore()
    await store.load()
    const item = store.available[0]
    listAvailableOrgSkills.mockResolvedValue([])
    listSkills.mockResolvedValue([
      {
        id: 'travel',
        name: 'travel',
        description: '差旅费报销',
        tags: [],
        toolNames: [],
        scenario: '',
        builtin: false,
        provenance: 'org',
        mutable: false
      }
    ])

    const pending = store.enableAvailableAndWait('general', item)
    await Promise.resolve()
    await vi.advanceTimersByTimeAsync(1500)

    await expect(pending).resolves.toBe('travel')
    expect(store.isDownloading('travel')).toBe(false)
  })

  it('兼容旧设置里用显示名启用的平台技能', async () => {
    const store = useSkillsStore()
    const settings = useSettingsStore()
    settings.userSettings.agentSkillState = { general: { 贝壳找房: 'on' } }
    listAvailableOrgSkills.mockResolvedValue([
      orgSkill({
        id: 'beike-assistant',
        slug: 'beike-assistant',
        name: '贝壳找房'
      })
    ])
    getEffectiveSkillIds.mockResolvedValue({
      agentId: 'general',
      ids: ['beike-assistant'],
      missing: [],
      defaultEnabled: []
    })
    await store.load()
    await store.loadEffectiveIds('general')
    const item = store.available[0]
    expect(store.availableEnabled('general', item)).toBe(true)

    await store.setAvailableEnabled('general', item, false)
    const calls = updateUserSettings.mock.calls
    const saved = calls[calls.length - 1]?.[0] as {
      agentSkillState: Record<string, Record<string, 'on' | 'off'>>
    }
    expect(saved.agentSkillState.general).toEqual({
      贝壳找房: 'off',
      'beike-assistant': 'off'
    })
  })

  it('取消勾选会把它从启用列表里关掉', async () => {
    const store = useSkillsStore()
    const settings = useSettingsStore()
    // 已启用（并集里含 travel），但包还没落盘。
    settings.userSettings.agentSkillState = { general: { travel: 'on' } }
    listAvailableOrgSkills.mockResolvedValue([orgSkill({ enabled: true })])
    await store.load()

    await store.setAvailableEnabled('general', store.available[0], false)

    const saved = updateUserSettings.mock.calls[0][0] as {
      agentSkillState: Record<string, Record<string, 'on' | 'off'>>
    }
    expect(saved.agentSkillState.general).toEqual({ travel: 'off' })
    expect(store.isDownloading('travel')).toBe(false)
  })

  it('关掉企业默认技能写 off，新开一个写 on', async () => {
    const store = useSkillsStore()
    getEffectiveSkillIds.mockResolvedValue({
      agentId: 'general',
      ids: ['pdf', 'travel'],
      missing: [],
      defaultEnabled: ['travel']
    })
    await store.loadEffectiveIds('general')

    await store.setAgentEnabledIds('general', ['pdf'])

    const calls = updateUserSettings.mock.calls
    const saved = calls[calls.length - 1][0] as {
      agentSkillState: Record<string, Record<string, 'on' | 'off'>>
    }
    expect(saved.agentSkillState.general).toEqual({ travel: 'off', pdf: 'on' })
    // 旧的 opt-out 保留键不再写入。
    expect(saved.agentSkillState['_orgOptOut:general']).toBeUndefined()
  })

  it('与默认一致的项不落键，空状态不留 agent 键', async () => {
    const store = useSkillsStore()
    getEffectiveSkillIds.mockResolvedValue({
      agentId: 'general',
      ids: ['pdf', 'travel'],
      missing: [],
      defaultEnabled: ['travel']
    })
    await store.loadEffectiveIds('general')

    await store.setAgentEnabledIds('general', ['travel'])

    const calls = updateUserSettings.mock.calls
    const saved = calls[calls.length - 1][0] as {
      agentSkillState: Record<string, Record<string, 'on' | 'off'>>
    }
    expect(saved.agentSkillState.general).toBeUndefined()
  })
})
