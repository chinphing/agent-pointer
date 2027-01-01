import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const getTriggerPluginHooksEnabled = vi.hoisted(() => vi.fn())
const setTriggerPluginHooksEnabled = vi.hoisted(() => vi.fn())

vi.mock('../lib/serverAdminSettings', () => ({
  getTriggerPluginHooksEnabled,
  setTriggerPluginHooksEnabled
}))

import { useServerAdminSettingsStore } from './serverAdminSettings'

describe('serverAdminSettings store', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    getTriggerPluginHooksEnabled.mockReset()
    setTriggerPluginHooksEnabled.mockReset()
  })

  it('load 读取服务端开关', async () => {
    getTriggerPluginHooksEnabled.mockResolvedValue(true)
    const store = useServerAdminSettingsStore()
    await store.load()
    expect(store.triggerPluginHooksEnabled).toBe(true)
    expect(store.loaded).toBe(true)
    expect(store.error).toBe('')

    await store.load()
    expect(getTriggerPluginHooksEnabled).toHaveBeenCalledTimes(1)
    await store.load(true)
    expect(getTriggerPluginHooksEnabled).toHaveBeenCalledTimes(2)
  })

  it('update 成功后以服务端返回值为准', async () => {
    setTriggerPluginHooksEnabled.mockResolvedValue(false)
    const store = useServerAdminSettingsStore()
    expect(await store.updateTriggerPluginHooks(false)).toBe(false)
    expect(store.triggerPluginHooksEnabled).toBe(false)
    expect(store.updating).toBe(false)
  })

  it('update 失败回滚开关并保留错误', async () => {
    setTriggerPluginHooksEnabled.mockRejectedValue(new Error('仅管理员可以修改插件钩子设置'))
    const store = useServerAdminSettingsStore()
    store.triggerPluginHooksEnabled = true
    await expect(store.updateTriggerPluginHooks(false)).rejects.toThrow(
      '仅管理员可以修改插件钩子设置'
    )
    expect(store.triggerPluginHooksEnabled).toBe(true)
    expect(store.error).toBe('仅管理员可以修改插件钩子设置')
    expect(store.updating).toBe(false)
  })
})
