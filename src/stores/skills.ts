import { defineStore } from 'pinia'
import { ref } from 'vue'
import {
  getEffectiveSkillIds,
  importSkillZip,
  listAvailableOrgSkills,
  listSkills,
  reloadSkillMeta
} from '../lib/api'
import type {
  AvailableOrgSkill,
  EffectiveSkillIds,
  SkillDef,
  SkillImportResult
} from '../types/chat'
import { GENERAL_AGENT_ID } from '../lib/agentUi'
import { useSettingsStore } from './settings'
import { agentsCache } from '../composables/useAgentUi'

/** `agentSkillOverrides` 里记录「员工显式关掉的企业技能」的保留键前缀（与 Rust 侧 ORG_OPT_OUT_PREFIX 一致）。 */
const ORG_OPT_OUT_PREFIX = '_orgOptOut'

/** 该 agent 的 opt-out 保留键。 */
function orgOptOutKey(agentId: string): string {
  return `${ORG_OPT_OUT_PREFIX}:${agentId}`
}

export const useSkillsStore = defineStore('skills', () => {
  const skills = ref<SkillDef[]>([])
  /** 企业目录里还没下载的平台技能（设置页「可启用」区）。 */
  const available = ref<AvailableOrgSkill[]>([])
  /** 正在等待后端下载完成的技能键（id → true），UI 用它显示 loading。 */
  const downloading = ref<Record<string, boolean>>({})
  const loaded = ref(false)
  /** 每个 agent 的最终启用结果：后端解析，UI 不再自己算。 */
  const effective = ref<Record<string, EffectiveSkillIds>>({})

  // ── helpers ──

  function agentOverrideIds(agentId: string): string[] | undefined {
    const override = useSettingsStore().userSettings.agentSkillOverrides?.[agentId]
    return override ? [...override] : undefined
  }

  /** Resolve the agent's default skill ids from its definition (from AGENT.md). */
  function agentDefaultSkillIds(agentId: string): string[] {
    const agent = agentsCache.value.find(a => a.id === agentId)
    return agent ? [...agent.defaultSkillIds] : []
  }

  /**
   * UI effective list。
   *
   * 以后端解析结果为准（与运行时 `build_plan` 同一条规则）；IPC 还没回来时先用
   * `override ?? defaults` 顶上，避免首帧空白。不要在这里再合并企业默认技能——
   * 那会让 UI 与运行时各算一套，正是「配了 12 个只注入 5 个」的来源。
   */
  function enabledIdsForAgent(agentId: string): string[] {
    const resolved = effective.value[agentId]
    if (resolved) return [...resolved.ids]
    return agentOverrideIds(agentId) ?? agentDefaultSkillIds(agentId)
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

  /** 该 agent 显式关掉的企业技能（保留键 `_orgOptOut:<agentId>`，与运行时同一口径）。 */
  function orgOptOutIds(agentId: string): string[] {
    return useSettingsStore().userSettings.agentSkillOverrides?.[orgOptOutKey(agentId)] ?? []
  }

  function hasAgentOverride(agentId: string): boolean {
    return Object.prototype.hasOwnProperty.call(
      useSettingsStore().userSettings.agentSkillOverrides ?? {},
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

  async function setAgentEnabledIds(agentId: string, ids: string[]) {
    const settings = useSettingsStore()
    const overrides = { ...(settings.userSettings.agentSkillOverrides ?? {}) }
    const next = [...new Set(ids)]
    overrides[agentId] = next

    // 企业 `default_on` 的技能被关掉时要记进该 agent 的 opt-out，否则后端下次
    // 解析又给开回来。空集合不落盘，避免 settings.json 里堆空数组。
    const optOut = new Set(orgOptOutIds(agentId))
    for (const id of defaultEnabledIds(agentId)) {
      if (next.includes(id)) optOut.delete(id)
      else optOut.add(id)
    }
    const optOutKey = orgOptOutKey(agentId)
    if (optOut.size > 0) overrides[optOutKey] = [...optOut]
    else delete overrides[optOutKey]
    // 旧版本用的全局保留键，顺手清掉（不做迁移）。
    delete overrides[ORG_OPT_OUT_PREFIX]

    await settings.saveUser({ agentSkillOverrides: overrides })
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
    const overrides = { ...(settings.userSettings.agentSkillOverrides ?? {}) }
    delete overrides[agentId]
    // 重置 = 回到默认：该 agent 的 opt-out 也一起清掉，否则企业默认技能回不来。
    delete overrides[orgOptOutKey(agentId)]
    await settings.saveUser({ agentSkillOverrides: overrides })
    await loadEffectiveIds(agentId)
  }

  // ── lifecycle ──

  async function load(options?: { rescan?: boolean }) {
    try {
      skills.value = options?.rescan ? await reloadSkillMeta() : await listSkills()
    } catch (e) {
      console.error('skills.load failed', e)
      skills.value = []
    } finally {
      loaded.value = true
    }
    await loadAvailable()
  }

  /** 读「可启用」清单：目录里有、本地还没下载的平台技能。 */
  async function loadAvailable() {
    try {
      available.value = await listAvailableOrgSkills()
    } catch (e) {
      console.error('skills.loadAvailable failed', e)
      available.value = []
    }
  }

  // ── 可启用（按需下载）──

  /** 后端下载是异步的：轮询到它离开「可启用」清单（或超时）为止。 */
  const DOWNLOAD_POLL_MS = 1500
  const DOWNLOAD_POLL_ATTEMPTS = 10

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
    return item.enabled || enabledIdsForAgent(agentId).includes(item.id)
  }

  async function waitForDownload(key: string) {
    for (let attempt = 0; attempt < DOWNLOAD_POLL_ATTEMPTS; attempt += 1) {
      await new Promise(resolve => setTimeout(resolve, DOWNLOAD_POLL_MS))
      await load()
      if (!available.value.some(item => item.id === key)) break
    }
    markDownloading(key, false)
  }

  /**
   * 勾选 / 取消勾选一条「可启用」技能。
   *
   * 只走现有的用户设置保存接口：写 `agentSkillOverrides` 后，后端保存路径会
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
      if (ids.includes(item.id)) {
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
      void waitForDownload(item.id)
      return
    }

    setLocalAvailableEnabled(item.id, false)
    markDownloading(item.id, false)
    try {
      await disableAvailableForAllAgents(item.id)
    } catch (e) {
      setLocalAvailableEnabled(item.id, true)
      throw e
    }
  }

  /** 把技能从所有 agent 的启用列表里摘掉（保留键不动）。 */
  async function disableAvailableForAllAgents(skillId: string) {
    const settings = useSettingsStore()
    const overrides = { ...(settings.userSettings.agentSkillOverrides ?? {}) }
    let changed = false
    for (const [agentId, ids] of Object.entries(overrides)) {
      if (agentId.startsWith(ORG_OPT_OUT_PREFIX) || !ids.includes(skillId)) continue
      overrides[agentId] = ids.filter(id => id !== skillId)
      changed = true
    }
    if (changed) {
      await settings.saveUser({ agentSkillOverrides: overrides })
      await Promise.all(Object.keys(effective.value).map(id => loadEffectiveIds(id)))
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
    agentOverrideIds,
    enabledIdsForAgent,
    missingIdsForAgent,
    defaultEnabledIds,
    hasAgentOverride,
    setAgentEnabledIds,
    toggleForAgent,
    resetAgentOverride,
    availableEnabled,
    isDownloading,
    setAvailableEnabled
  }
})
