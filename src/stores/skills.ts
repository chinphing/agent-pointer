import { defineStore } from 'pinia'
import { ref } from 'vue'
import {
  getEffectiveSkillIds,
  getOrgSkillInstallStatus,
  importSkillZip,
  listAvailableOrgSkills,
  listSkills,
  reloadSkillMeta
} from '../lib/api'
import type {
  AvailableOrgSkill,
  EffectiveSkillIds,
  OrgSkillInstallStatus,
  SkillDef,
  SkillImportResult
} from '../types/chat'
import { GENERAL_AGENT_ID } from '../lib/agentUi'
import { useSettingsStore } from './settings'
import { usePlatformAuthStore } from './platformAuth'
import { agentsCache } from '../composables/useAgentUi'

/** 平台技能在设置/注册表里的键：只有稳定 slug（= 后端 `SkillDef.id`）。 */
export function availableAliases(item: AvailableOrgSkill): string[] {
  const out = new Set<string>()
  for (const value of [item.id, item.slug]) {
    const key = (value ?? '').trim()
    if (key) out.add(key)
  }
  return [...out]
}

/** 本地技能 `source` 的目录名（包的稳定目录名，通常等于 slug）。 */
function sourceDirName(source: string | undefined): string {
  return (source ?? '')
    .replace(/\\/g, '/')
    .split('/')
    .filter(Boolean)
    .pop() ?? ''
}

/**
 * 本地已安装技能是否就是这条「可启用」平台技能：
 * slug 与本地 id 相等（`SkillDef.id` 就是 slug），兼容包目录名。
 */
export function skillMatchesAvailable(skill: SkillDef, item: AvailableOrgSkill): boolean {
  const aliases = new Set(availableAliases(item))
  if (aliases.has(skill.id)) return true
  const dir = sourceDirName(skill.source)
  return !!dir && aliases.has(dir)
}

export const useSkillsStore = defineStore('skills', () => {
  const skills = ref<SkillDef[]>([])
  /** 企业目录里还没下载的平台技能（设置页「可启用」区）。 */
  const available = ref<AvailableOrgSkill[]>([])

  function findLocalSkillFor(item: AvailableOrgSkill): SkillDef | undefined {
    return skills.value.find(skill => skillMatchesAvailable(skill, item))
  }
  /** 正在等待后端下载完成的技能键（id → true），UI 用它显示 loading。 */
  const downloading = ref<Record<string, boolean>>({})
  const loaded = ref(false)
  /** 每个 agent 的最终启用结果：后端解析，UI 不再自己算。 */
  const effective = ref<Record<string, EffectiveSkillIds>>({})

  // ── helpers ──

  /** 该 agent 的显式开关（`on` / `off`），没有记录返回 undefined。 */
  function agentToggles(agentId: string): Record<string, 'on' | 'off'> | undefined {
    const toggles = useSettingsStore().userSettings.agentSkillState?.[agentId]
    return toggles ? { ...toggles } : undefined
  }

  /** Resolve the agent's default skill ids from its definition (from AGENT.md). */
  function agentDefaultSkillIds(agentId: string): string[] {
    const agent = agentsCache.value.find(a => a.id === agentId)
    return agent ? [...agent.defaultSkillIds] : []
  }

  /**
   * UI effective list。
   *
   * 以后端解析结果为准（与运行时 `build_plan` 同一条规则）；IPC 还没回来时用
   * 「默认 + 开关」顶上（`off` 减、`on` 加），避免首帧空白。不要在这里再合并
   * 企业默认技能——那会让 UI 与运行时各算一套，正是「配了 12 个只注入 5 个」的来源。
   */
  function enabledIdsForAgent(agentId: string): string[] {
    const resolved = effective.value[agentId]
    if (resolved) return [...resolved.ids]
    const ids = new Set(agentDefaultSkillIds(agentId))
    for (const [id, toggle] of Object.entries(agentToggles(agentId) ?? {})) {
      if (toggle === 'off') ids.delete(id)
      else ids.add(id)
    }
    return [...ids]
  }

  /** 启用列表里后端找不到的 id（包没下载 / 被策略隐藏）。 */
  function missingIdsForAgent(agentId: string): string[] {
    return effective.value[agentId]?.missing ?? []
  }

  /** 企业 `activation = default_on` 的技能 id（后端注册表口径）。 */
  function defaultEnabledIds(agentId: string): string[] {
    const resolved = effective.value[agentId]
    if (resolved) return [...resolved.defaultEnabled]
    return skills.value.filter(skill => skill.defaultEnabled).map(skill => skill.id)
  }

  function hasAgentState(agentId: string): boolean {
    return Object.prototype.hasOwnProperty.call(
      useSettingsStore().userSettings.agentSkillState ?? {},
      agentId
    )
  }

  /** 拉一次后端解析结果。失败保留旧值（旧值至少是上一次的正确结果）。 */
  async function loadEffectiveIds(agentId: string) {
    try {
      const resolved = await getEffectiveSkillIds(agentId)
      effective.value = { ...effective.value, [agentId]: resolved }
    } catch (e) {
      console.error('[skills] loadEffectiveIds failed', agentId, e)
    }
  }

  // ── mutation ──

  /**
   * 写入某 agent 的目标启用集合：只记「和默认不一致」的项。
   *
   * 默认集合 = agent 自带 `defaultSkillIds` + 企业 `default_on`。目标里缺的写 `off`，
   * 目标里多出来的写 `on`，与默认一致的项不落键——settings.json 只留用户真正动过的。
   */
  async function setAgentEnabledIds(agentId: string, ids: string[]) {
    const settings = useSettingsStore()
    const state = { ...(settings.userSettings.agentSkillState ?? {}) }
    const next = new Set(ids)
    const base = new Set([...agentDefaultSkillIds(agentId), ...defaultEnabledIds(agentId)])
    const toggles: Record<string, 'on' | 'off'> = {}
    for (const id of base) {
      if (!next.has(id)) toggles[id] = 'off'
    }
    for (const id of next) {
      if (!base.has(id)) toggles[id] = 'on'
    }
    if (Object.keys(toggles).length > 0) state[agentId] = toggles
    else delete state[agentId]

    await settings.saveUser({ agentSkillState: state })
    await loadEffectiveIds(agentId)
  }

  async function toggleForAgent(agentId: string, skillId: string) {
    const ids = enabledIdsForAgent(agentId)
    const index = ids.indexOf(skillId)
    if (index >= 0) ids.splice(index, 1)
    else ids.push(skillId)
    await setAgentEnabledIds(agentId, ids)
  }

  async function resetAgentOverride(agentId: string) {
    const settings = useSettingsStore()
    const state = { ...(settings.userSettings.agentSkillState ?? {}) }
    // 重置 = 回到默认：整个 agent 键删掉，on/off 都不留。
    delete state[agentId]
    await settings.saveUser({ agentSkillState: state })
    await loadEffectiveIds(agentId)
  }

  // ── lifecycle ──

  /**
   * 同时刷新「本地技能」与「可启用平台技能」。
   *
   * 两个请求并行发出，等**两者都结束**（成功或失败）后再一起赋值，中间不 await：
   * Vue 在同一次渲染里看到新的 skills + 新的 available。否则先写 skills、再等
   * available 的那一帧会同时渲染「已安装卡片 + 可启用卡片」两张同名卡片，随后
   * 可启用卡片消失、网格重排 → 可见跳变。失败时保留旧值（至少是上一次的正确结果）。
   */
  async function load(options?: { rescan?: boolean }) {
    // standalone 没有控制面：不请求企业目录（可启用平台技能恒为空）。
    const availableRequest = usePlatformAuthStore().isStandalone
      ? Promise.resolve<AvailableOrgSkill[]>([])
      : listAvailableOrgSkills()
    const [skillsResult, availableResult] = await Promise.allSettled([
      options?.rescan ? reloadSkillMeta() : listSkills(),
      availableRequest
    ] as const)
    if (skillsResult.status === 'fulfilled') {
      skills.value = skillsResult.value
    } else {
      console.error('skills.load failed', skillsResult.reason)
    }
    if (availableResult.status === 'fulfilled') {
      available.value = availableResult.value
    } else {
      console.error('skills.loadAvailable failed', availableResult.reason)
    }
    loaded.value = true
  }

  /** 读「可启用」清单：目录里有、本地还没下载的平台技能。 */
  async function loadAvailable() {
    if (usePlatformAuthStore().isStandalone) {
      available.value = []
      return
    }
    try {
      available.value = await listAvailableOrgSkills()
    } catch (e) {
      console.error('skills.loadAvailable failed', e)
      available.value = []
    }
  }

  // ── 可启用（按需下载）──

  /** 每 1.5s 批量问后端「这些键落盘了吗」，最多 10 次；多个下载共用一个定时器。 */
  const DOWNLOAD_POLL_MS = 1500
  const DOWNLOAD_POLL_ATTEMPTS = 10

  /** 每个下载键已轮询的次数。 */
  const pollAttempts = new Map<string, number>()
  /** 等待某个键下载结束的 resolve（`waitForDownload` 的调用方）。 */
  const downloadWaiters = new Map<string, Array<(ok: boolean) => void>>()
  /** 启用过某个键的 agent：下载完成后重拉它们的 effective（canonical id 才对齐）。 */
  const downloadAgents = new Map<string, Set<string>>()
  /** 共享轮询定时器。 */
  let pollTimer: ReturnType<typeof setTimeout> | null = null

  function markDownloading(key: string, on: boolean) {
    const next = { ...downloading.value }
    if (on) next[key] = true
    else delete next[key]
    downloading.value = next
  }

  function isDownloading(key: string): boolean {
    return !!downloading.value[key]
  }

  function setLocalAvailableEnabled(key: string, on: boolean) {
    available.value = available.value.map(item =>
      item.id === key ? { ...item, enabled: on } : item
    )
  }

  /** 该用户当前是否已启用（本地勾选状态 + 后端标记）。 */
  function availableEnabled(agentId: string, item: AvailableOrgSkill): boolean {
    if (item.enabled) return true
    const aliases = availableAliases(item)
    return enabledIdsForAgent(agentId).some(id => aliases.includes(id))
  }

  function recordDownloadAgent(key: string, agentId: string) {
    const agents = downloadAgents.get(key) ?? new Set<string>()
    agents.add(agentId)
    downloadAgents.set(key, agents)
  }

  function resolveWaiters(key: string, ok: boolean) {
    const waiters = downloadWaiters.get(key)
    if (!waiters) return
    downloadWaiters.delete(key)
    for (const resolve of waiters) resolve(ok)
  }

  /** 结束一个键的等待：清 downloading / 计次，重拉启用过它的 agent effective，再唤醒等待者。 */
  function finishDownload(key: string, ok: boolean) {
    markDownloading(key, false)
    pollAttempts.delete(key)
    const agents = downloadAgents.get(key)
    downloadAgents.delete(key)
    if (ok && agents) {
      for (const agentId of agents) void loadEffectiveIds(agentId)
    }
    resolveWaiters(key, ok)
  }

  /** 取消一个键的等待（如用户取消勾选）：按未完成唤醒等待者。 */
  function cancelDownload(key: string) {
    if (!downloading.value[key] && !downloadWaiters.has(key)) return
    markDownloading(key, false)
    pollAttempts.delete(key)
    downloadAgents.delete(key)
    resolveWaiters(key, false)
  }

  function schedulePoll() {
    if (pollTimer !== null) return
    pollTimer = setTimeout(() => {
      pollTimer = null
      void pollDownloads()
    }, DOWNLOAD_POLL_MS)
  }

  /** 把落盘的 skill 合并进本地列表：同 id 或同一条可启用项对应的旧条目替换，否则追加。 */
  function mergeDownloadedSkill(current: SkillDef[], key: string, skill: SkillDef): SkillDef[] {
    const item = available.value.find(entry => entry.id === key)
    const index = current.findIndex(
      entry =>
        entry.id === skill.id ||
        (item
          ? skillMatchesAvailable(entry, item)
          : entry.id === key || sourceDirName(entry.source) === key)
    )
    if (index < 0) return [...current, skill]
    return current.map((entry, i) => (i === index ? skill : entry))
  }

  /** 一轮批量轮询：只问当前 downloading 的键；本轮所有变更最后一次性赋值。 */
  async function pollDownloads() {
    const keys = Object.keys(downloading.value).filter(key => !!downloading.value[key])
    if (keys.length === 0) return

    let statuses: OrgSkillInstallStatus[] = []
    try {
      statuses = await getOrgSkillInstallStatus(keys)
    } catch (e) {
      // 请求异常也计次，不抛到 UI。
      console.error('[skills] download poll failed', e)
    }
    const byKey = new Map(statuses.map(status => [status.key, status]))

    let nextSkills: SkillDef[] | null = null
    const removedKeys = new Set<string>()
    const finished: Array<{ key: string; ok: boolean }> = []
    for (const key of keys) {
      const status = byKey.get(key)
      if (status?.installed && status.skill) {
        nextSkills = mergeDownloadedSkill(nextSkills ?? skills.value, key, status.skill)
        removedKeys.add(key)
        finished.push({ key, ok: true })
        continue
      }
      const attempts = (pollAttempts.get(key) ?? 0) + 1
      if (attempts >= DOWNLOAD_POLL_ATTEMPTS) {
        // 超时：保留 available 条目，只收掉 loading（与旧行为一致）。
        finished.push({ key, ok: false })
      } else {
        pollAttempts.set(key, attempts)
      }
    }

    if (nextSkills) skills.value = nextSkills
    if (removedKeys.size > 0) {
      available.value = available.value.filter(item => !removedKeys.has(item.id))
    }
    for (const { key, ok } of finished) finishDownload(key, ok)

    if (Object.values(downloading.value).some(Boolean)) schedulePoll()
  }

  async function waitForDownload(key: string): Promise<boolean> {
    if (!downloading.value[key]) {
      // 已不在「可启用」清单（且不在下载）→ 已经落盘（或本来就不需要等）。
      if (!available.value.some(item => item.id === key)) return true
      // 在清单里但没标 downloading：补标后一起等。
      markDownloading(key, true)
    }
    const done = new Promise<boolean>(resolve => {
      const waiters = downloadWaiters.get(key) ?? []
      waiters.push(resolve)
      downloadWaiters.set(key, waiters)
    })
    schedulePoll()
    return await done
  }

  /**
   * 勾选 / 取消勾选一条「可启用」技能。
   *
   * 只走现有的用户设置保存接口：写 `agentSkillState` 后，后端保存路径会
   * 触发 `schedule_org_skill_reconcile`（启用→下载并物化，停用→删包）。
   *
   * 取消勾选要从**所有** agent 的启用列表里删：后端 `enabled` 是各 agent 并集，
   * 只删当前 agent 可能删不掉（别的 agent 还开着，包不会被删）。
   */
  async function setAvailableEnabled(
    agentId: string,
    item: AvailableOrgSkill,
    on: boolean
  ) {
    if (on) {
      const ids = enabledIdsForAgent(agentId)
      const aliases = availableAliases(item)
      if (aliases.some(id => ids.includes(id))) {
        setLocalAvailableEnabled(item.id, true)
        return
      }
      markDownloading(item.id, true)
      setLocalAvailableEnabled(item.id, true)
      try {
        await setAgentEnabledIds(agentId, [...ids, item.id])
      } catch (e) {
        setLocalAvailableEnabled(item.id, false)
        markDownloading(item.id, false)
        throw e
      }
      recordDownloadAgent(item.id, agentId)
      void waitForDownload(item.id)
      return
    }

    setLocalAvailableEnabled(item.id, false)
    cancelDownload(item.id)
    try {
      await disableAvailableForAllAgents(item)
    } catch (e) {
      setLocalAvailableEnabled(item.id, true)
      throw e
    }
  }

  /**
   * 启用并等待下载落盘，供输入框加号菜单「选中未启用平台技能」使用。
   * 返回本地 SkillDef.id；超时未落盘返回 null。
   */
  async function enableAvailableAndWait(
    agentId: string,
    item: AvailableOrgSkill
  ): Promise<string | null> {
    const existing = findLocalSkillFor(item)
    if (existing) return existing.id
    if (!available.value.some(entry => entry.id === item.id)) {
      await load()
      const loaded = findLocalSkillFor(item)
      if (loaded) return loaded.id
    }
    const ids = enabledIdsForAgent(agentId)
    const aliases = availableAliases(item)
    markDownloading(item.id, true)
    setLocalAvailableEnabled(item.id, true)
    if (!aliases.some(id => ids.includes(id))) {
      try {
        await setAgentEnabledIds(agentId, [...ids, item.id])
      } catch (e) {
        setLocalAvailableEnabled(item.id, false)
        markDownloading(item.id, false)
        throw e
      }
    }
    recordDownloadAgent(item.id, agentId)
    const done = await waitForDownload(item.id)
    if (!done) return null
    return findLocalSkillFor(item)?.id ?? null
  }

  /**
   * 把技能从所有 agent 的启用列表里摘掉。
   *
   * 后端 `enabled` 是各 agent 并集，只关当前 agent 删不掉包；所以对每个「当前启用
   * 了它」的 agent 写 `off`（企业 `default_on` 的也一并写，否则解析又给开回来）。
   */
  async function disableAvailableForAllAgents(item: AvailableOrgSkill) {
    const settings = useSettingsStore()
    const state = { ...(settings.userSettings.agentSkillState ?? {}) }
    const aliases = new Set(availableAliases(item))
    const agentIds = new Set<string>([
      ...Object.keys(state),
      ...agentsCache.value.map(agent => agent.id)
    ])
    let changed = false
    for (const agentId of agentIds) {
      const candidates = new Set<string>([
        ...enabledIdsForAgent(agentId),
        ...Object.keys(agentToggles(agentId) ?? {})
      ])
      const hits = [...candidates].filter(id => aliases.has(id))
      if (hits.length === 0) continue
      const toggles = { ...(state[agentId] ?? {}) }
      for (const id of hits) toggles[id] = 'off'
      state[agentId] = toggles
      changed = true
    }
    if (changed) {
      await settings.saveUser({ agentSkillState: state })
      await Promise.all([...agentIds].map(id => loadEffectiveIds(id)))
    }
  }

  async function importZip(file: File): Promise<SkillImportResult> {
    const result = await importSkillZip(file)
    await load({ rescan: true })
    if (result.imported.length > 0) {
      const current = enabledIdsForAgent(GENERAL_AGENT_ID)
      let changed = false
      for (const s of result.imported) {
        if (!current.includes(s.id)) {
          current.push(s.id)
          changed = true
        }
      }
      if (changed) {
        await setAgentEnabledIds(GENERAL_AGENT_ID, current)
      }
    }
    return result
  }

  return {
    skills,
    available,
    downloading,
    loaded,
    effective,
    load,
    loadAvailable,
    loadEffectiveIds,
    importZip,
    agentToggles,
    enabledIdsForAgent,
    missingIdsForAgent,
    defaultEnabledIds,
    hasAgentState,
    setAgentEnabledIds,
    toggleForAgent,
    resetAgentOverride,
    availableEnabled,
    isDownloading,
    setAvailableEnabled,
    enableAvailableAndWait
  }
})
