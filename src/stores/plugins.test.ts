import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { OrgPluginView, PluginView } from '../types/plugin'

const listPlugins = vi.hoisted(() => vi.fn())
const listOrgPlugins = vi.hoisted(() => vi.fn())
const installOrgPlugin = vi.hoisted(() => vi.fn())
const refreshOrgCatalog = vi.hoisted(() => vi.fn())

vi.mock('../lib/api', () => ({
  listPlugins,
  listOrgPlugins,
  installOrgPlugin,
  refreshOrgCatalog
}))

import { usePluginsStore } from './plugins'
import { usePlatformAuthStore } from './platformAuth'

function localPlugin(overrides: Partial<PluginView> = {}): PluginView {
  return {
    pluginId: 'workbuddy.demo',
    name: '演示专家',
    version: '1.0.0',
    description: '演示',
    isUserLevel: true,
    status: 'enabled',
    isAuthorized: true,
    isEnabled: true,
    capabilities: [],
    isExpert: true,
    ...overrides
  }
}

function orgPlugin(overrides: Partial<OrgPluginView> = {}): OrgPluginView {
  return {
    slug: 'workbuddy.remote',
    pluginId: 'workbuddy.remote',
    name: '远程专家',
    description: '远程',
    version: '1.0.0',
    sizeBytes: 1024,
    activation: 'optional',
    installed: false,
    ...overrides
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('plugins store', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.resetAllMocks()
    refreshOrgCatalog.mockResolvedValue(undefined)
    listPlugins.mockResolvedValue([localPlugin()])
    listOrgPlugins.mockResolvedValue([orgPlugin(), orgPlugin({ slug: 'workbuddy.installed', installed: true })])
    installOrgPlugin.mockResolvedValue(undefined)
  })

  it('load 并行拉本地与企业列表，两者都返回后一次性赋值', async () => {
    const store = usePluginsStore()
    const local = deferred<PluginView[]>()
    const org = deferred<OrgPluginView[]>()
    listPlugins.mockReturnValueOnce(local.promise)
    listOrgPlugins.mockReturnValueOnce(org.promise)

    const pending = store.load()
    expect(store.loading).toBe(true)
    expect(store.plugins).toEqual([])
    expect(store.availableOrgPlugins).toEqual([])

    org.resolve([orgPlugin()])
    await Promise.resolve()
    // 企业列表先回来也不能先渲染，等本地列表一起赋值。
    expect(store.availableOrgPlugins).toEqual([])
    local.resolve([localPlugin()])
    await pending

    expect(store.loading).toBe(false)
    expect(store.loaded).toBe(true)
    expect(store.plugins.map(p => p.pluginId)).toEqual(['workbuddy.demo'])
    expect(store.availableOrgPlugins.map(p => p.slug)).toEqual(['workbuddy.remote'])
  })

  it('load 失败不置 loaded，后续可重试', async () => {
    const store = usePluginsStore()
    listPlugins.mockRejectedValueOnce(new Error('401'))
    listOrgPlugins.mockRejectedValueOnce(new Error('401'))

    await store.load()
    expect(store.loaded).toBe(false)

    await store.load()
    expect(store.loaded).toBe(true)
    expect(listPlugins).toHaveBeenCalledTimes(2)
  })

  it('load 并发调用复用在途请求', async () => {
    const store = usePluginsStore()
    const local = deferred<PluginView[]>()
    const org = deferred<OrgPluginView[]>()
    listPlugins.mockReturnValueOnce(local.promise)
    listOrgPlugins.mockReturnValueOnce(org.promise)

    const first = store.load()
    const second = store.load()
    expect(listPlugins).toHaveBeenCalledTimes(1)
    expect(listOrgPlugins).toHaveBeenCalledTimes(1)
    local.resolve([localPlugin()])
    org.resolve([orgPlugin()])
    await Promise.all([first, second])
    expect(store.loaded).toBe(true)
  })

  it('standalone：跳过企业目录刷新与企业专家列表，仅拉本地插件', async () => {
    usePlatformAuthStore().authMode = 'standalone'
    const store = usePluginsStore()
    await store.load({ refreshCatalog: true })
    expect(refreshOrgCatalog).not.toHaveBeenCalled()
    expect(listOrgPlugins).not.toHaveBeenCalled()
    expect(listPlugins).toHaveBeenCalledTimes(1)
    expect(store.loaded).toBe(true)
    expect(store.availableOrgPlugins).toEqual([])

    // standalone 不发起企业专家安装请求。
    await expect(store.install('workbuddy.remote')).resolves.toBeUndefined()
    expect(installOrgPlugin).not.toHaveBeenCalled()
  })

  it('install 安装后重拉列表，并返回安装好的本地专家', async () => {
    const store = usePluginsStore()
    await store.load()
    listPlugins.mockResolvedValueOnce([
      localPlugin(),
      localPlugin({ pluginId: 'workbuddy.remote', name: '远程专家' })
    ])
    listOrgPlugins.mockResolvedValueOnce([
      orgPlugin({ installed: true }),
      orgPlugin({ slug: 'workbuddy.other', installed: false })
    ])

    const installed = await store.install('workbuddy.remote')
    expect(installOrgPlugin).toHaveBeenCalledWith('workbuddy.remote')
    expect(installed?.pluginId).toBe('workbuddy.remote')
    expect(store.availableOrgPlugins.map(p => p.slug)).toEqual(['workbuddy.other'])
    expect(store.installing).toBe('')
  })
})
