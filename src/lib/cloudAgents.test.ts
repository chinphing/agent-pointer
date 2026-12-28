import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const { invokeMock, isTauriRuntimeMock } = vi.hoisted(() => ({
  invokeMock: vi.fn(),
  isTauriRuntimeMock: vi.fn()
}))

vi.mock('@tauri-apps/api/core', () => ({ invoke: invokeMock }))
vi.mock('./runtime', () => ({
  isTauriRuntime: isTauriRuntimeMock,
  WEB_API_BASE: ''
}))

import { getCloudPlatformMe } from './cloudAgents'

describe('getCloudPlatformMe', () => {
  beforeEach(() => {
    invokeMock.mockReset()
    isTauriRuntimeMock.mockReset()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('uses the Tauri command on desktop', async () => {
    isTauriRuntimeMock.mockReturnValue(true)
    invokeMock.mockResolvedValue({ balance_yuan: '12.34' })

    await expect(getCloudPlatformMe()).resolves.toEqual({ balance_yuan: '12.34' })
    expect(invokeMock).toHaveBeenCalledWith('get_cloud_platform_me')
  })

  it('reads the server route on web instead of Tauri IPC', async () => {
    vi.stubGlobal('window', globalThis)
    const fetchMock = vi.fn().mockResolvedValue(
      new Response(JSON.stringify({ balance_yuan: '9.50' }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' }
      })
    )
    vi.stubGlobal('fetch', fetchMock)
    isTauriRuntimeMock.mockReturnValue(false)

    await expect(getCloudPlatformMe()).resolves.toEqual({ balance_yuan: '9.50' })
    expect(invokeMock).not.toHaveBeenCalled()

    const [raw, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    const url = new URL(raw, 'http://localhost')
    expect(url.pathname).toBe('/api/platform/me')
    expect((init.method ?? 'GET').toUpperCase()).toBe('GET')
    expect(init.credentials).toBe('include')
  })
})
