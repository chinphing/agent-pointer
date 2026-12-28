import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import {
  installOrgPlugin,
  listOrgPlugins,
  listPlugins,
  refreshOrgCatalog
} from '../lib/api'
import type { OrgPluginView, PluginView } from '../types/plugin'
import { usePlatformAuthStore } from './platformAuth'

/**
 * 专家插件目录（本地已装 + 企业提供）。
 *
 * 与 `useSkillsStore` 同一套加载口径：
 * - App 启动时统一刷新一次企业目录元数据并拉取两个列表，面板与输入框复用内存结果；
 * - 本地列表与企业列表并行请求，全部返回后一次性赋值，避免「已装 + 可安装」同名卡片闪一下；
 * - 安装企业专家时自动重拉两个列表，调用方拿到安装后的本地插件后直接召唤。
 */
export const usePluginsStore = defineStore('plugins', () => {
  const plugins = ref<PluginView[]>([])
  const orgPlugins = ref<OrgPluginView[]>([])
  const loaded = ref(false)
  const loading = ref(false)
  /** 正在下载/安装的企业专家 slug（空串 = 没有安装任务）。 */
  const installing = ref('')

  /** 企业目录里还没安装的专家。 */
  const availableOrgPlugins = computed(() =>
    orgPlugins.value.filter(plugin => !plugin.installed)
  )

  let loadPromise: Promise<void> | null = null

  async function fetchLists() {
    // standalone 没有控制面：不请求企业目录，企业专家列表恒为空。
    const standalone = usePlatformAuthStore().isStandalone
    const [localResult, orgResult] = await Promise.allSettled([
      listPlugins(),
      standalone ? Promise.resolve<OrgPluginView[]>([]) : listOrgPlugins()
    ] as const)
    let ok = false
    if (localResult.status === 'fulfilled') {
      plugins.value = localResult.value
      ok = true
    } else {
      console.error('[plugins] listPlugins failed', localResult.reason)
    }
    if (orgResult.status === 'fulfilled') {
      orgPlugins.value = orgResult.value
      ok = true
    } else {
      console.error('[plugins] listOrgPlugins failed', orgResult.reason)
    }
    return ok
  }

  /**
   * 拉一次本地 + 企业插件列表。
   * 并发调用复用同一个在途 Promise；失败保留旧值，且不置 loaded 以便下次重试。
   */
  async function load(options?: { refreshCatalog?: boolean }): Promise<void> {
    if (loadPromise) return loadPromise
    loading.value = true
    loadPromise = (async () => {
      try {
        if (options?.refreshCatalog && !usePlatformAuthStore().isStandalone) {
          await refreshOrgCatalog().catch(() => {})
        }
        const ok = await fetchLists()
        if (ok) loaded.value = true
      } finally {
        loading.value = false
        loadPromise = null
      }
    })()
    return loadPromise
  }

  /** 安装/启用/停用/卸载后的强制刷新（不走 loaded 缓存）。 */
  async function reload(): Promise<void> {
    const ok = await fetchLists()
    if (ok) loaded.value = true
  }

  /**
   * 按需安装一个企业专家，安装完成后返回对应的本地插件视图。
   * 列表重拉与本地/企业两个列表一起更新，调用方可直接拿返回值发起召唤。
   */
  async function install(slug: string): Promise<PluginView | undefined> {
    if (installing.value) return undefined
    // standalone 没有企业下发链路，直接跳过安装请求。
    if (usePlatformAuthStore().isStandalone) return undefined
    const org = orgPlugins.value.find(plugin => plugin.slug === slug)
    const before = new Set(plugins.value.map(plugin => plugin.pluginId))
    installing.value = slug
    try {
      await installOrgPlugin(slug)
      await reload()
      const targetId = (org?.pluginId ?? '').trim() || slug
      return (
        plugins.value.find(plugin => plugin.pluginId === targetId) ||
        plugins.value.find(plugin => plugin.isExpert && !before.has(plugin.pluginId)) ||
        (org ? plugins.value.find(plugin => plugin.name === org.name) : undefined)
      )
    } finally {
      installing.value = ''
    }
  }

  return {
    plugins,
    orgPlugins,
    availableOrgPlugins,
    loaded,
    loading,
    installing,
    load,
    reload,
    install
  }
})
