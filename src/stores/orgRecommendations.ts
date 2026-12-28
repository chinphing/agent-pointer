import { defineStore } from 'pinia'
import { ref } from 'vue'
import { getOrgRecommendations } from '../lib/api'
import { usePlatformAuthStore } from './platformAuth'

/**
 * 管理端配置的技能 / 专家推荐位（有序 slug 列表）。
 *
 * 数据来自本地目录缓存（企业目录下发时随 `recommended` 落盘），不联网。
 * App 启动在 `refreshOrgCatalog()` 之后加载一次；面板兜底刷新时也会带上。
 */
export const useOrgRecommendationsStore = defineStore('orgRecommendations', () => {
  const skills = ref<string[]>([])
  const experts = ref<string[]>([])
  /** 是否已成功加载过一次（未加载 / 失败时面板可自行兜底刷新）。 */
  const loaded = ref(false)
  let pending: Promise<void> | null = null

  async function load(force = false): Promise<void> {
    // standalone 没有控制面：不请求推荐位接口，旧缓存也不展示。
    if (usePlatformAuthStore().isStandalone) {
      skills.value = []
      experts.value = []
      loaded.value = true
      return
    }
    if (loaded.value && !force) return
    if (pending) return pending
    pending = (async () => {
      try {
        const res = await getOrgRecommendations()
        skills.value = Array.isArray(res?.skills) ? res.skills : []
        experts.value = Array.isArray(res?.experts) ? res.experts : []
        loaded.value = true
      } catch {
        // 读取失败（老控制面 / 未登录）：保留空列表，推荐区整段隐藏。
      } finally {
        pending = null
      }
    })()
    return pending
  }

  return { skills, experts, loaded, load }
})
