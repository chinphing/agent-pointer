/**
 * 专家 / 技能目录（加号菜单、斜杠菜单头像、技能 chip）共享 composable。
 *
 * - 目录数据来自 `useSkillsStore`（本地技能 + 可启用平台技能）与 `usePluginsStore`
 *   （本地专家插件 + 企业目录专家）。
 * - 平台目录头像（企业专家 / 企业技能）在桌面端按需缓存本地路径，失败回退占位。
 * - 选择状态（已选专家 / 技能 id）由调用方维护：传入 getter 即可得到 chips 数据；
 *   未启用平台技能的启用/下载等待与企业专家安装也在这里提供可复用能力。
 */
import { computed, ref, toValue, watch, type MaybeRefOrGetter } from 'vue'
import { storeToRefs } from 'pinia'
import { orgPluginAvatarPath, skillOrgAvatarPath } from '../lib/api'
import { isTauriRuntime } from '../lib/runtime'
import {
  summonExpertsFromOrgPlugins,
  summonExpertsFromPlugins,
  summonSkillsFromCatalog,
  type SummonItem
} from '../lib/summonCatalog'
import { expertAvatarSrc, skillAvatarSrc, skillOrgAvatarSrc } from '../lib/summonAvatars'
import type { SlashMenuSkill } from '../lib/composerSlashMenu'
import type { AvailableOrgSkill } from '../types/chat'
import type { OrgPluginView, PluginView } from '../types/plugin'
import { usePluginsStore } from '../stores/plugins'
import { useSkillsStore } from '../stores/skills'
import { useAgentsCatalog } from './useAgentUi'

export interface SummonExpertChip {
  id: string
  name: string
  avatar?: string | null
}

export interface SummonChipSkill {
  id: string
  name: string
  avatarSrc: string | null
}

export interface UseSummonCatalogsOptions {
  /** 已选技能 id（调用方维护），用于生成 `summonChipSkills`。 */
  selectedSkillIds?: MaybeRefOrGetter<readonly string[]>
  /** 已选专家 id（调用方维护），用于生成 `summonExpertChip`。 */
  selectedExpertId?: MaybeRefOrGetter<string | null>
}

export function useSummonCatalogs(options: UseSummonCatalogsOptions = {}) {
  const skillsStore = useSkillsStore()
  const pluginsStore = usePluginsStore()
  const agents = useAgentsCatalog()

  const {
    plugins: expertPlugins,
    availableOrgPlugins: orgExpertPlugins,
    installing: orgExpertInstallingSlug,
    loaded: expertsLoaded
  } = storeToRefs(pluginsStore)

  /** 企业专家插件头像本地缓存（slug → 本地路径）。 */
  const orgExpertAvatars = ref<Record<string, string>>({})
  const orgExpertAvatarPending = new Set<string>()
  /** 平台未启用技能头像本地缓存（slug → 本地路径）。 */
  const orgSkillAvatars = ref<Record<string, string>>({})
  const orgSkillAvatarPending = new Set<string>()

  async function resolveOrgExpertAvatar(item: OrgPluginView) {
    if (!isTauriRuntime() || !(item.avatarUrl ?? '').trim()) return
    if (orgExpertAvatars.value[item.slug] || orgExpertAvatarPending.has(item.slug)) return
    orgExpertAvatarPending.add(item.slug)
    try {
      const path = await orgPluginAvatarPath(item.slug)
      if (path) orgExpertAvatars.value = { ...orgExpertAvatars.value, [item.slug]: path }
    } catch {
      // 失败回退 Sparkles，下次打开面板再试。
    } finally {
      orgExpertAvatarPending.delete(item.slug)
    }
  }

  async function resolveOrgSkillAvatar(item: AvailableOrgSkill) {
    if (!isTauriRuntime() || !(item.avatarUrl ?? '').trim()) return
    if (orgSkillAvatars.value[item.slug] || orgSkillAvatarPending.has(item.slug)) return
    orgSkillAvatarPending.add(item.slug)
    try {
      const path = await skillOrgAvatarPath(item.slug)
      if (path) orgSkillAvatars.value = { ...orgSkillAvatars.value, [item.slug]: path }
    } catch {
      // 失败回退首字占位，下次目录刷新再试。
    } finally {
      orgSkillAvatarPending.delete(item.slug)
    }
  }

  watch(
    orgExpertPlugins,
    items => {
      orgExpertAvatars.value = {}
      for (const item of items) void resolveOrgExpertAvatar(item)
    },
    { immediate: true }
  )

  watch(
    () => skillsStore.available.map(item => `${item.slug}@${item.version}@${item.avatarUrl ?? ''}`).join('|'),
    () => {
      orgSkillAvatars.value = {}
      for (const item of skillsStore.available) void resolveOrgSkillAvatar(item)
    },
    { immediate: true }
  )

  let expertsLoadPromise: Promise<void> | null = null

  function ensureExpertsLoaded(): Promise<void> {
    if (expertsLoaded.value) return Promise.resolve()
    // 预热与打开菜单可能同时触发：复用在途请求，避免重复打 /api/plugins。
    if (expertsLoadPromise) return expertsLoadPromise
    expertsLoadPromise = pluginsStore.load().finally(() => {
      expertsLoadPromise = null
    })
    return expertsLoadPromise
  }

  function ensureSkillsLoaded(): void {
    if (!skillsStore.loaded) void skillsStore.load()
  }

  /** 预热加号菜单 / 斜杠菜单依赖的技能与专家目录。 */
  function ensureSummonCatalogLoaded(): void {
    ensureSkillsLoaded()
    void ensureExpertsLoaded()
  }

  const selectedSkillIds = computed<readonly string[]>(() => toValue(options.selectedSkillIds) ?? [])
  const selectedExpertId = computed<string | null>(() => toValue(options.selectedExpertId) ?? null)

  const summonSkillCatalog = computed<SummonItem[]>(() => {
    const items = summonSkillsFromCatalog(skillsStore.skills, skillsStore.available)
    return items.map(item => {
      const pending = item.needsEnable ? skillsStore.isDownloading(item.id) : item.pending
      if (!item.orgSlug || !item.avatarUrl) return pending === item.pending ? item : { ...item, pending }
      return {
        ...item,
        avatar: orgSkillAvatars.value[item.orgSlug] ?? item.avatar,
        pending
      }
    })
  })

  const summonExpertCatalog = computed<SummonItem[]>(() => {
    const local = summonExpertsFromPlugins(expertPlugins.value)
    const pending = new Set<string>()
    if (orgExpertInstallingSlug.value) pending.add(orgExpertInstallingSlug.value)
    const remote = summonExpertsFromOrgPlugins(orgExpertPlugins.value, pending).map(item => ({
      ...item,
      avatar: item.orgSlug ? orgExpertAvatars.value[item.orgSlug] : item.avatar
    }))
    const seen = new Set(local.map(item => item.id))
    return [...local, ...remote.filter(item => !seen.has(item.id))]
  })

  const summonChipSkills = computed<SummonChipSkill[]>(() =>
    selectedSkillIds.value.map(id => {
      const local = skillsStore.skills.find(s => s.id === id)
      const available = skillsStore.available.find(item => item.id === id)
      let avatarSrc: string | null = null
      if (local?.avatar) {
        avatarSrc = skillAvatarSrc(local.id, local.avatar)
      } else if (available && (available.avatarUrl ?? '').trim()) {
        avatarSrc = skillOrgAvatarSrc(available.slug, orgSkillAvatars.value[available.slug])
      }
      return {
        id,
        name: local?.displayName?.trim() || local?.name || available?.name || id,
        avatarSrc
      }
    })
  )

  const summonExpertChip = computed<SummonExpertChip | null>(() => {
    const id = selectedExpertId.value
    if (!id) return null
    const found = expertPlugins.value.find(p => p.pluginId === id)
    const agent = agents.value.find(a => a.pluginId === id)
    return { id, name: found?.name || agent?.name || id, avatar: found?.avatar ?? null }
  })

  /** 斜杠菜单里技能行头像：专家自带技能按所属专家插件取头像，普通技能回退 PanelGlyph。 */
  function slashSkillAvatar(s: SlashMenuSkill): string | null {
    if (!s.pluginId) return null
    const plugin = expertPlugins.value.find(p => p.pluginId === s.pluginId)
    return expertAvatarSrc(s.pluginId, plugin?.avatar ?? null)
  }

  /**
   * 启用并等待未下载的平台技能落盘：返回本地 SkillDef.id；超时返回 null，请求失败抛出。
   */
  async function enableAvailableSummonSkill(
    agentId: string,
    item: AvailableOrgSkill
  ): Promise<string | null> {
    return await skillsStore.enableAvailableAndWait(agentId, item)
  }

  /** 安装企业专家插件，返回安装后的本地插件视图。 */
  async function installOrgExpert(slug: string): Promise<PluginView | undefined> {
    return await pluginsStore.install(slug)
  }

  return {
    skillsStore,
    pluginsStore,
    agents,
    expertPlugins,
    orgExpertPlugins,
    orgExpertInstallingSlug,
    expertsLoaded,
    orgExpertAvatars,
    orgSkillAvatars,
    ensureExpertsLoaded,
    ensureSkillsLoaded,
    ensureSummonCatalogLoaded,
    resolveOrgExpertAvatar,
    resolveOrgSkillAvatar,
    summonSkillCatalog,
    summonExpertCatalog,
    summonChipSkills,
    summonExpertChip,
    slashSkillAvatar,
    enableAvailableSummonSkill,
    installOrgExpert
  }
}
