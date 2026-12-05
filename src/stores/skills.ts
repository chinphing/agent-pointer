import { defineStore } from 'pinia'
import { ref } from 'vue'
import { importSkillZip, listAvailableOrgSkills, listSkills, reloadSkillMeta } from '../lib/api'
import type { AvailableOrgSkill, SkillDef, SkillImportResult } from '../types/chat'
import { GENERAL_AGENT_ID } from '../lib/agentUi'
import { useSettingsStore } from './settings'
import { agentsCache, ensureAgentsCatalog } from '../composables/useAgentUi'
import { missingDefaultSystemSkillIds, missingSystemSkillIds, mergeOrgDefaultOn } from '../lib/skillEnablement'

/** `agentSkillOverrides` 里记录「员工显式关掉的企业技能」的保留键（与 Rust 侧 ORG_OPT_OUT_KEY 一致）。 */
const ORG_OPT_OUT_KEY = '_orgOptOut'

export const useSkillsStore = defineStore('skills', () => {
  const skills = ref<SkillDef[]>([])
  /** 企业目录里还没下载的平台技能（设置页「可启用」区）。 */
  const available = ref<AvailableOrgSkill[]>([])
  /** 正在等待后端下载完成的技能键（id → true），UI 用它显示 loading。 */
  const downloading = ref<Record<string, boolean>>({})
  const loaded = ref(false)

  // ── init / migration ──

  /** One-time migration: move legacy enabledSkillIds into agentSkillOverrides['general']. */
  function initEnabledFromUserSettings() {
    const user = useSettingsStore().userSettings
    const legacy = user.enabledSkillIds
    if (!legacy || legacy.length === 0) return
    if (user.agentSkillOverrides?.[GENERAL_AGENT_ID]) return
    const next = { ...(user.agentSkillOverrides ?? {}) }
    next[GENERAL_AGENT_ID] = [...legacy]
    console.info(
      '[skills] initEnabledFromUserSettings: migrated legacy enabledSkillIds → general override',
      legacy.length
    )
    void useSettingsStore().saveUser({ agentSkillOverrides: next })
  }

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

  /** UI effective list: override ?? defaults，再合并企业 `default_on`（员工显式关过的除外）。 */
  function enabledIdsForAgent(agentId: string): string[] {
    const ids = agentOverrideIds(agentId) ?? agentDefaultSkillIds(agentId)
    const defaultOn = skills.value.filter(s => s.defaultEnabled).map(s => s.id)
    return mergeOrgDefaultOn(ids, defaultOn, orgOptOutIds())
  }

  /** 员工显式关掉的企业技能（存在保留键里，与运行时同一口径）。 */
  function orgOptOutIds(): string[] {
    return useSettingsStore().userSettings.agentSkillOverrides?.[ORG_OPT_OUT_KEY] ?? []
  }

  function hasAgentOverride(agentId: string): boolean {
    return Object.prototype.hasOwnProperty.call(
      useSettingsStore().userSettings.agentSkillOverrides ?? {},
      agentId
    )
  }

  // ── mutation ──

  async function setAgentEnabledIds(agentId: string, ids: string[]) {
    const settings = useSettingsStore()
    const overrides = { ...(settings.userSettings.agentSkillOverrides ?? {}) }
    const next = [...new Set(ids)]
    overrides[agentId] = next

    // 企业 `default_on` 的技能被关掉时要记进 opt-out，否则下次合并又给开回来。
    const optOut = new Set(orgOptOutIds())
    for (const skill of skills.value) {
      if (!skill.defaultEnabled) continue
      if (next.includes(skill.id)) optOut.delete(skill.id)
      else optOut.add(skill.id)
    }
    overrides[ORG_OPT_OUT_KEY] = [...optOut]

    await settings.saveUser({ agentSkillOverrides: overrides })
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
    await settings.saveUser({ agentSkillOverrides: overrides })
  }

  /**
   * Persist missing bundled defaults into agentSkillOverrides so the picker matches
   * runtime resolve (`override ?? defaults` + merge bundled defaults).
   */
  async function ensureSystemSkillsEnabled() {
    const systemIds = skills.value
      .filter(s => s.provenance === 'system')
      .map(s => s.id)
    if (systemIds.length === 0) return
    const systemSet = new Set(systemIds)
    const settings = useSettingsStore()
    const overrides = { ...(settings.userSettings.agentSkillOverrides ?? {}) }
    let changed = false

    try {
      await ensureAgentsCatalog()
    } catch (e) {
      console.warn('[skills] ensureSystemSkillsEnabled: agents catalog unavailable', e)
      return
    }

    for (const agent of agentsCache.value) {
      const defaults = agent.defaultSkillIds ?? []
      if (defaults.length === 0) continue
      if (!hasAgentOverride(agent.id) && agent.id !== GENERAL_AGENT_ID) continue
      const current = enabledIdsForAgent(agent.id)
      const missing =
        agent.id === GENERAL_AGENT_ID
          ? missingSystemSkillIds(systemIds, current)
          : missingDefaultSystemSkillIds(defaults, systemSet, current)
      if (missing.length === 0) continue
      console.info(
        '[skills] ensureSystemSkillsEnabled: merged default system skills into',
        agent.id,
        missing
      )
      overrides[agent.id] = [...current, ...missing]
      changed = true
    }

    if (changed) {
      await settings.saveUser({ agentSkillOverrides: overrides })
    }
  }

  // ── lifecycle ──

  async function load(options?: { rescan?: boolean }) {
    try {
      skills.value = options?.rescan ? await reloadSkillMeta() : await listSkills()
      await ensureSystemSkillsEnabled()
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
      if (agentId === ORG_OPT_OUT_KEY || !ids.includes(skillId)) continue
      overrides[agentId] = ids.filter(id => id !== skillId)
      changed = true
    }
    if (changed) await settings.saveUser({ agentSkillOverrides: overrides })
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
    load,
    loadAvailable,
    importZip,
    agentOverrideIds,
    enabledIdsForAgent,
    hasAgentOverride,
    setAgentEnabledIds,
    toggleForAgent,
    resetAgentOverride,
    initEnabledFromUserSettings,
    ensureSystemSkillsEnabled,
    availableEnabled,
    isDownloading,
    setAvailableEnabled
  }
})
