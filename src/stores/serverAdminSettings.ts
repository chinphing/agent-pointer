import { defineStore } from 'pinia'
import { ref } from 'vue'
import {
  getTriggerPluginHooksEnabled,
  setTriggerPluginHooksEnabled
} from '../lib/serverAdminSettings'

/** 服务端管理员设置（部署级开关），仅管理员可见/可改。 */
export const useServerAdminSettingsStore = defineStore('serverAdminSettings', () => {
  const triggerPluginHooksEnabled = ref(false)
  const loaded = ref(false)
  const loading = ref(false)
  const updating = ref(false)
  const error = ref('')
  let inflight: Promise<void> | null = null

  async function load(force = false): Promise<void> {
    if (!force && loaded.value) return
    if (inflight) return inflight
    loading.value = true
    error.value = ''
    inflight = (async () => {
      try {
        triggerPluginHooksEnabled.value = await getTriggerPluginHooksEnabled()
        loaded.value = true
      } catch (e) {
        error.value = e instanceof Error ? e.message : String(e)
      } finally {
        loading.value = false
        inflight = null
      }
    })()
    return inflight
  }

  async function updateTriggerPluginHooks(next: boolean): Promise<boolean> {
    const previous = triggerPluginHooksEnabled.value
    triggerPluginHooksEnabled.value = next
    updating.value = true
    error.value = ''
    try {
      const saved = await setTriggerPluginHooksEnabled(next)
      triggerPluginHooksEnabled.value = saved
      loaded.value = true
      return saved
    } catch (e) {
      triggerPluginHooksEnabled.value = previous
      error.value = e instanceof Error ? e.message : String(e)
      throw e
    } finally {
      updating.value = false
    }
  }

  function reset(): void {
    triggerPluginHooksEnabled.value = false
    loaded.value = false
    loading.value = false
    updating.value = false
    error.value = ''
    inflight = null
  }

  return {
    triggerPluginHooksEnabled,
    loaded,
    loading,
    updating,
    error,
    load,
    updateTriggerPluginHooks,
    reset
  }
})
