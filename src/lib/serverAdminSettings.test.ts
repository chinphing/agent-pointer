// @vitest-environment node
import { beforeEach, describe, expect, it, vi } from 'vitest'

const invokeMock = vi.hoisted(() => vi.fn())
const runtime = vi.hoisted(() => ({ tauri: false }))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('./runtime', () => ({
  isTauriRuntime: () => runtime.tauri,
  WEB_API_BASE: ''
}))

import {
  getTriggerPluginHooksEnabled,
  setTriggerPluginHooksEnabled
} from './serverAdminSettings'

describe('serverAdminSettings API', () => {
  const fetchMock = vi.fn()

  beforeEach(() => {
    runtime.tauri = false
    invokeMock.mockReset()
    fetchMock.mockReset()
    vi.stubGlobal('window', {
      setTimeout: globalThis.setTimeout.bind(globalThis),
      clearTimeout: globalThis.clearTimeout.bind(globalThis)
    })
    vi.stubGlobal('fetch', fetchMock)
  })

  it('web 端 GET/PUT 走 /api/system/trigger-plugin-hooks', async () => {
    fetchMock.mockImplementation(async (_url: string, init?: RequestInit) => {
      if (init?.method === 'PUT') {
        const body = JSON.parse(String(init.body))
        return new Response(JSON.stringify({ enabled: body.enabled }), { status: 200 })
      }
      return new Response(JSON.stringify({ enabled: true }), { status: 200 })
    })

    expect(await getTriggerPluginHooksEnabled()).toBe(true)
    const [getUrl, getInit] = fetchMock.mock.calls[0]
    expect(getUrl).toBe('/api/system/trigger-plugin-hooks')
    expect(getInit.credentials).toBe('include')

    expect(await setTriggerPluginHooksEnabled(false)).toBe(false)
    const [putUrl, putInit] = fetchMock.mock.calls[1]
    expect(putUrl).toBe('/api/system/trigger-plugin-hooks')
    expect(putInit.method).toBe('PUT')
    expect(JSON.parse(String(putInit.body))).toEqual({ enabled: false })
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it('桌面端走 Tauri 命令', async () => {
    runtime.tauri = true
    invokeMock.mockResolvedValueOnce({ enabled: true })
    expect(await getTriggerPluginHooksEnabled()).toBe(true)
    expect(invokeMock).toHaveBeenCalledWith('get_trigger_plugin_hooks_enabled')

    invokeMock.mockResolvedValueOnce({ enabled: false })
    expect(await setTriggerPluginHooksEnabled(false)).toBe(false)
    expect(invokeMock).toHaveBeenCalledWith('set_trigger_plugin_hooks_enabled', {
      enabled: false
    })
    expect(fetchMock).not.toHaveBeenCalled()
  })
})
