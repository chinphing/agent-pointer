import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { getSandboxDesktop, setSandboxDesktopActive } from './web'

vi.mock('./runtime', () => ({ WEB_API_BASE: '' }))

/**
 * 网页版沙箱桌面：浏览器只拿同源代理地址（容器端口不外露），
 * 端点缺失时返回 null，pin 走 POST。
 */
describe('getSandboxDesktop (web)', () => {
  let fetchMock: ReturnType<typeof vi.fn>

  beforeEach(() => {
    // `web.ts` 用 `window.setTimeout` 做 abort 计时。
    vi.stubGlobal('window', globalThis)
    fetchMock = vi.fn()
    vi.stubGlobal('fetch', fetchMock)
  })

  afterEach(() => {
    vi.unstubAllGlobals()
    vi.clearAllMocks()
  })

  function respond(body: unknown, status = 200) {
    fetchMock.mockResolvedValue(new Response(JSON.stringify(body), { status }))
  }

  function requestedUrl(): URL {
    const [raw] = fetchMock.mock.calls[0] as [string]
    return new URL(raw, 'http://localhost')
  }

  it('returns the same-origin proxy path and password', async () => {
    respond({
      url: '',
      wsUrl: '/api/sandbox/desktop/ws?conversationId=conv-1',
      password: 'abcd2345'
    })

    const desktop = await getSandboxDesktop('/ws/root', 'conv-1')

    expect(desktop).toEqual({
      url: '',
      wsUrl: '/api/sandbox/desktop/ws?conversationId=conv-1',
      password: 'abcd2345'
    })
    const requestUrl = requestedUrl()
    expect(requestUrl.pathname).toBe('/api/sandbox/desktop')
    expect(requestUrl.searchParams.get('conversationId')).toBe('conv-1')
  })

  it('keeps null when the server has no desktop (no container / not desktop tier)', async () => {
    respond(null)
    await expect(getSandboxDesktop('/ws/root', 'conv-1')).resolves.toBeNull()
  })

  it('does not call the server without a conversation id', async () => {
    await expect(getSandboxDesktop('/ws/root')).resolves.toBeNull()
    await expect(getSandboxDesktop('/ws/root', '  ')).resolves.toBeNull()
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it('pins the container through the active endpoint', async () => {
    fetchMock.mockResolvedValue(new Response(null, { status: 204 }))

    await setSandboxDesktopActive('conv-1', true)

    const [raw, init] = fetchMock.mock.calls[0] as [string, RequestInit]
    expect(new URL(raw, 'http://localhost').pathname).toBe('/api/sandbox/desktop/active')
    expect(init.method).toBe('POST')
    expect(JSON.parse(String(init.body))).toEqual({ conversationId: 'conv-1', active: true })
  })
})

describe('getSandboxDesktop (cross-origin dev)', () => {
  afterEach(() => {
    vi.unstubAllGlobals()
    vi.resetModules()
    vi.clearAllMocks()
  })

  it('turns the proxy path into an absolute wss url on the API origin', async () => {
    vi.stubGlobal('window', globalThis)
    const fetchMock = vi.fn().mockResolvedValue(
      new Response(
        JSON.stringify({
          url: '',
          wsUrl: '/api/sandbox/desktop/ws?conversationId=conv-1',
          password: null
        }),
        { status: 200 }
      )
    )
    vi.stubGlobal('fetch', fetchMock)
    vi.resetModules()
    vi.doMock('./runtime', () => ({ WEB_API_BASE: 'https://api.example.com' }))

    const web = await import('./web')
    const desktop = await web.getSandboxDesktop('/ws/root', 'conv-1')

    expect(desktop?.wsUrl).toBe('wss://api.example.com/api/sandbox/desktop/ws?conversationId=conv-1')
    vi.doUnmock('./runtime')
  })
})
