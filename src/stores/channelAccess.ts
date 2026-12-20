import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import {
  getChannelGlobalSettings,
  updateChannelGlobalSettings
} from '../lib/channels'
import type {
  ChannelGlobalSettingsView,
  UpdateChannelGlobalSettingsPayload
} from '../types/channels'

/**
 * Server-owned channel access state.
 *
 * The backend decides whether the signed-in user may manage channels
 * (`isAdmin || allowOrdinaryUsers`) and whether the user may change the
 * deployment-wide switch (`isAdmin`). The UI only mirrors that decision.
 */
export const useChannelAccessStore = defineStore('channelAccess', () => {
  const settings = ref<ChannelGlobalSettingsView | null>(null)
  const loading = ref(false)
  const error = ref('')
  let inflight: Promise<void> | null = null

  const isAdmin = computed(() => settings.value?.isAdmin === true)
  const allowOrdinaryUsers = computed(
    () => settings.value?.allowOrdinaryUsers === true
  )
  const canManageChannels = computed(
    () => settings.value?.canManageChannels === true
  )

  async function load(force = false): Promise<void> {
    if (!force && settings.value) return
    if (inflight) return inflight
    loading.value = true
    error.value = ''
    inflight = (async () => {
      try {
        settings.value = await getChannelGlobalSettings()
      } catch (e) {
        error.value = e instanceof Error ? e.message : String(e)
        // Fail closed: without server permission the channels UI stays closed.
        settings.value = null
      } finally {
        loading.value = false
        inflight = null
      }
    })()
    return inflight
  }

  async function update(
    patch: UpdateChannelGlobalSettingsPayload
  ): Promise<ChannelGlobalSettingsView> {
    const next = await updateChannelGlobalSettings(patch)
    settings.value = next
    error.value = ''
    return next
  }

  function reset(): void {
    settings.value = null
    error.value = ''
    loading.value = false
    inflight = null
  }

  return {
    settings,
    loading,
    error,
    isAdmin,
    allowOrdinaryUsers,
    canManageChannels,
    load,
    update,
    reset
  }
})
