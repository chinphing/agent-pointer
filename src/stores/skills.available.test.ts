// 设置页「可启用」区：勾选企业目录里还没下载的技能，必须落到
// `agentSkillState`（后端保存设置时据此触发按需下载）。
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { AvailableOrgSkill, SkillDef } from '../types/chat'

const listSkills = vi.hoisted(() => vi.fn())
const reloadSkillMeta = vi.hoisted(() => vi.fn())
const listAvailableOrgSkills = vi.hoisted(() => vi.fn())
const getOrgSkillInstallStatus = vi.hoisted(() => vi.fn())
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
  getOrgSkillInstallStatus,
  getEffectiveSkillIds
}))
vi.mock('../composables/useAgentUi', () => ({
  agentsCache: { value: [] },
  ensureAgentsCatalog
}))

import { useSettingsStore } from './settings'
import { useSkillsStore } from './skills'
import { usePlatformAuthStore } from './platformAuth'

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

function localSkill(overrides: Partial<SkillDef> = {}): SkillDef {
  return {
    id: 'travel',
    name: 'travel',
    description: '差旅费报销',
    tags: [],
    toolNames: [],
    scenario: '',
    builtin: false,
    provenance: 'org',
    mutable: false,
    ...overrides
  }
}

/** 手动控制 resolve 时机的 promise，用来验证 load() 的赋值时机。 */
function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('skills store 可启用清单', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    ensureAgentsCatalog.mockResolvedValue(undefined)
    listSkills.mockResolvedValue([])
    reloadSkillMeta.mockResolvedValue([])
    listAvailableOrgSkills.mockResolvedValue([orgSkill()])
    getOrgSkillInstallStatus.mockResolvedValue([])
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

  it('standalone：load 不请求企业可启用技能清单', async () => {
    usePlatformAuthStore().authMode = 'standalone'
    const store = useSkillsStore()
    await store.load()
    expect(listAvailableOrgSkills).not.toHaveBeenCalled()
    expect(listSkills).toHaveBeenCalledTimes(1)
    expect(store.available).toEqual([])
    expect(store.loaded).toBe(true)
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
    const listSkillsCalls = listSkills.mock.calls.length
    const listAvailableCalls = listAvailableOrgSkills.mock.calls.length

    const item = store.available[0]
    // 后端下载完成：只按 key 查状态，不再全量拉列表。
    getOrgSkillInstallStatus.mockResolvedValue([
      { key: 'travel', installed: true, skill: localSkill() }
    ])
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
    expect(getOrgSkillInstallStatus).toHaveBeenCalledTimes(1)
    expect(getOrgSkillInstallStatus).toHaveBeenCalledWith(['travel'])
    // 轮询不触发全量 load。
    expect(listSkills).toHaveBeenCalledTimes(listSkillsCalls)
    expect(listAvailableOrgSkills).toHaveBeenCalledTimes(listAvailableCalls)
    // 落盘后的技能合并进本地列表，可启用条目移除。
    expect(store.available).toHaveLength(0)
    expect(store.skills.map(s => s.id)).toContain('travel')
    expect(store.isDownloading('travel')).toBe(false)
  })

  it('enableAvailableAndWait 启用并等到下载完成后返回本地技能 id', async () => {
    vi.useFakeTimers()
    const store = useSkillsStore()
    await store.load()
    const item = store.available[0]
    getOrgSkillInstallStatus.mockResolvedValue([
      { key: 'travel', installed: true, skill: localSkill() }
    ])

    const pending = store.enableAvailableAndWait('general', item)
    await Promise.resolve()
    await vi.advanceTimersByTimeAsync(1500)

    await expect(pending).resolves.toBe('travel')
    expect(getOrgSkillInstallStatus).toHaveBeenCalledWith(['travel'])
    expect(store.isDownloading('travel')).toBe(false)
  })

  it('多个下载合并为一次轮询，只查 downloading 的键', async () => {
    vi.useFakeTimers()
    const store = useSkillsStore()
    listAvailableOrgSkills.mockResolvedValue([
      orgSkill(),
      orgSkill({ id: 'alpha', slug: 'alpha', name: 'alpha', description: '报销' })
    ])
    await store.load()

    getOrgSkillInstallStatus.mockImplementation(async (keys: string[]) =>
      keys.map(key =>
        key === 'alpha'
          ? { key, installed: true, skill: localSkill({ id: 'alpha', name: 'alpha' }) }
          : { key, installed: false }
      )
    )

    await store.setAvailableEnabled('general', store.available[0], true)
    await store.setAvailableEnabled('general', store.available[1], true)
    expect(store.isDownloading('travel')).toBe(true)
    expect(store.isDownloading('alpha')).toBe(true)

    await vi.advanceTimersByTimeAsync(1500)
    expect(getOrgSkillInstallStatus).toHaveBeenCalledTimes(1)
    expect(getOrgSkillInstallStatus).toHaveBeenCalledWith(['travel', 'alpha'])
    // alpha 落盘：合并进本地、移出可启用；travel 继续等。
    expect(store.skills.map(s => s.id)).toContain('alpha')
    expect(store.available.map(i => i.id)).toEqual(['travel'])
    expect(store.isDownloading('alpha')).toBe(false)
    expect(store.isDownloading('travel')).toBe(true)

    await vi.advanceTimersByTimeAsync(1500)
    // 下一轮只剩还在下载的 travel。
    expect(getOrgSkillInstallStatus).toHaveBeenLastCalledWith(['travel'])
  })

  it('轮询超时（10 次）后保留可启用条目并收掉 loading', async () => {
    vi.useFakeTimers()
    const store = useSkillsStore()
    await store.load()
    const listSkillsCalls = listSkills.mock.calls.length
    const listAvailableCalls = listAvailableOrgSkills.mock.calls.length
    getOrgSkillInstallStatus.mockResolvedValue([{ key: 'travel', installed: false }])

    await store.setAvailableEnabled('general', store.available[0], true)
    for (let i = 0; i < 10; i += 1) {
      await vi.advanceTimersByTimeAsync(1500)
    }

    expect(getOrgSkillInstallStatus).toHaveBeenCalledTimes(10)
    expect(store.isDownloading('travel')).toBe(false)
    expect(store.available.map(i => i.id)).toEqual(['travel'])
    expect(store.skills).toEqual([])
    expect(listSkills).toHaveBeenCalledTimes(listSkillsCalls)
    expect(listAvailableOrgSkills).toHaveBeenCalledTimes(listAvailableCalls)
  })

  it('轮询请求异常也计次，不抛到 UI', async () => {
    vi.useFakeTimers()
    const store = useSkillsStore()
    await store.load()
    getOrgSkillInstallStatus.mockRejectedValue(new Error('network down'))
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {})
    try {
      await store.setAvailableEnabled('general', store.available[0], true)
      for (let i = 0; i < 10; i += 1) {
        await vi.advanceTimersByTimeAsync(1500)
      }
      expect(getOrgSkillInstallStatus).toHaveBeenCalledTimes(10)
      expect(store.isDownloading('travel')).toBe(false)
      expect(store.available.map(i => i.id)).toEqual(['travel'])
    } finally {
      consoleError.mockRestore()
    }
  })

  it('下载完成后重拉启用过该 key 的 agent effective，不触发全量 load', async () => {
    vi.useFakeTimers()
    const store = useSkillsStore()
    await store.load()
    getOrgSkillInstallStatus.mockResolvedValue([
      { key: 'travel', installed: true, skill: localSkill() }
    ])

    await store.setAvailableEnabled('general', store.available[0], true)
    getEffectiveSkillIds.mockClear()
    const listSkillsCalls = listSkills.mock.calls.length
    const listAvailableCalls = listAvailableOrgSkills.mock.calls.length
    await vi.advanceTimersByTimeAsync(1500)

    expect(getEffectiveSkillIds).toHaveBeenCalledWith('general')
    expect(listSkills).toHaveBeenCalledTimes(listSkillsCalls)
    expect(listAvailableOrgSkills).toHaveBeenCalledTimes(listAvailableCalls)
    expect(reloadSkillMeta).not.toHaveBeenCalled()
  })

  it('显示名不是启用键，只认 slug', async () => {
    const store = useSkillsStore()
    const settings = useSettingsStore()
    // 旧设置里用显示名写的启用项不再被当成启用。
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
      ids: ['贝壳找房'],
      missing: [],
      defaultEnabled: []
    })
    await store.load()
    await store.loadEffectiveIds('general')
    const item = store.available[0]
    expect(store.availableEnabled('general', item)).toBe(false)

    // 按 slug 启用后，取消勾选只写 slug 的 off。
    settings.userSettings.agentSkillState = { general: { 'beike-assistant': 'on' } }
    getEffectiveSkillIds.mockResolvedValue({
      agentId: 'general',
      ids: ['beike-assistant'],
      missing: [],
      defaultEnabled: []
    })
    await store.loadEffectiveIds('general')
    expect(store.availableEnabled('general', item)).toBe(true)

    await store.setAvailableEnabled('general', item, false)
    const calls = updateUserSettings.mock.calls
    const saved = calls[calls.length - 1]?.[0] as {
      agentSkillState: Record<string, Record<string, 'on' | 'off'>>
    }
    expect(saved.agentSkillState.general).toEqual({ 'beike-assistant': 'off' })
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

  it('load 并行拉取 skills 与 available，两者都回来之前不改 store', async () => {
    const store = useSkillsStore()
    listSkills.mockResolvedValue([localSkill({ id: 'old', name: 'old' })])
    listAvailableOrgSkills.mockResolvedValue([orgSkill()])
    await store.load()
    expect(store.skills.map(s => s.id)).toEqual(['old'])
    expect(store.available.map(i => i.id)).toEqual(['travel'])

    // 下载完成：skills 先回来（已含 travel），available 稍后才回来（还带 travel）。
    const skillsDeferred = deferred<SkillDef[]>()
    const availableDeferred = deferred<AvailableOrgSkill[]>()
    listSkills.mockReturnValueOnce(skillsDeferred.promise)
    listAvailableOrgSkills.mockReturnValueOnce(availableDeferred.promise)

    const pending = store.load()
    // 两个请求是并行发出的，不是「等 skills 回来才发 available」。
    expect(listSkills).toHaveBeenCalledTimes(2)
    expect(listAvailableOrgSkills).toHaveBeenCalledTimes(2)

    skillsDeferred.resolve([localSkill({ id: 'old', name: 'old' }), localSkill()])
    await Promise.resolve()
    await Promise.resolve()
    // 只有 skills 回来时不能单独赋值：否则就是「skills 已新、available 仍旧」的跳变帧。
    expect(store.skills.map(s => s.id)).toEqual(['old'])
    expect(store.available.map(i => i.id)).toEqual(['travel'])

    availableDeferred.resolve([])
    await pending
    expect(store.skills.map(s => s.id)).toEqual(['old', 'travel'])
    expect(store.available).toEqual([])
  })

  it('load({ rescan: true }) 走 reloadSkillMeta，available 仍一起刷新', async () => {
    const store = useSkillsStore()
    reloadSkillMeta.mockResolvedValueOnce([localSkill()])
    listAvailableOrgSkills.mockResolvedValueOnce([])
    await store.load({ rescan: true })

    expect(reloadSkillMeta).toHaveBeenCalledTimes(1)
    expect(listSkills).not.toHaveBeenCalled()
    expect(store.skills.map(s => s.id)).toEqual(['travel'])
    expect(store.available).toEqual([])
    expect(store.loaded).toBe(true)
  })

  it('一个请求失败时保留旧值，另一个仍正常更新', async () => {
    const store = useSkillsStore()
    listSkills.mockResolvedValueOnce([localSkill({ id: 'old', name: 'old' })])
    listAvailableOrgSkills.mockResolvedValueOnce([orgSkill()])
    await store.load()

    listSkills.mockRejectedValueOnce(new Error('boom'))
    listAvailableOrgSkills.mockResolvedValueOnce([])
    await store.load()

    expect(store.skills.map(s => s.id)).toEqual(['old'])
    expect(store.available).toEqual([])
    expect(store.loaded).toBe(true)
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
