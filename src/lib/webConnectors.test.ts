import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
  listConnectors,
  getConnector,
  rescanConnectors,
  enableConnector,
  disableConnector,
  unbindConnector,
  authorizeConnector,
  saveConnectorToken,
  clearConnectorToken,
  connectorCliStatus,
  connectorCliInstall,
  connectorCliAuth,
  connectorCliAuthCancel,
  connectorCliInstallCancel,
  connectorCliLogout,
  listConnectorMarket,
  installConnectorFromMarket,
  connectorMarketAvatarPath,
  skillOrgAvatarPath,
  getSkillDetailContent,
  orgPluginAvatarPath,
  importConnectorLocal,
  refreshOrgCatalog,
  listOrgPlugins,
  previewOrgPlugin,
  installOrgPlugin
} from './web'

/** 连接器 API 的前端封装：路径、方法与参数编码必须与 pointer-server 路由一致。 */
describe('web connector API', () => {
  let fetchMock: ReturnType<typeof vi.fn>

  beforeEach(() => {
    vi.stubGlobal('window', globalThis)
    fetchMock = vi.fn().mockImplementation(
      async () => new Response(JSON.stringify({}), { status: 200, headers: { 'Content-Type': 'application/json' } })
    )
    vi.stubGlobal('fetch', fetchMock)
  })

  afterEach(() => {
    vi.unstubAllGlobals()
    vi.clearAllMocks()
  })

  function lastCall(): { url: URL; init: RequestInit | undefined } {
    const calls = fetchMock.mock.calls
    const [raw, init] = calls[calls.length - 1] as [string, RequestInit | undefined]
    return { url: new URL(raw, 'http://localhost'), init }
  }

  it('lists connectors from GET /api/connectors', async () => {
    await listConnectors()
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/connectors')
    expect((init?.method ?? 'GET').toUpperCase()).toBe('GET')
  })

  it('loads a connector detail from GET /api/connectors/:id', async () => {
    await getConnector('a/b')
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/connectors/a%2Fb')
    expect((init?.method ?? 'GET').toUpperCase()).toBe('GET')
  })

  it('posts rescan to /api/connectors/rescan and returns the scanned count', async () => {
    fetchMock.mockImplementation(
      async () =>
        new Response(JSON.stringify(8), { status: 200, headers: { 'Content-Type': 'application/json' } })
    )
    await expect(rescanConnectors()).resolves.toBe(8)
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/connectors/rescan')
    expect(init?.method).toBe('POST')
  })

  it('encodes connector id and posts enable/disable', async () => {
    await enableConnector('a/b')
    let call = lastCall()
    expect(call.url.pathname).toBe('/api/connectors/a%2Fb/enable')
    expect(call.init?.method).toBe('POST')

    await disableConnector('getnote')
    call = lastCall()
    expect(call.url.pathname).toBe('/api/connectors/getnote/disable')
    expect(call.init?.method).toBe('POST')

    await unbindConnector('a/b')
    call = lastCall()
    expect(call.url.pathname).toBe('/api/connectors/a%2Fb/unbind')
    expect(call.init?.method).toBe('POST')
  })

  it('posts authorize and CLI actions to their routes', async () => {
    await authorizeConnector('getnote')
    expect(lastCall().url.pathname).toBe('/api/connectors/getnote/authorize')
    expect(lastCall().init?.method).toBe('POST')

    await connectorCliStatus('feishu')
    expect(lastCall().url.pathname).toBe('/api/connectors/feishu/cli/status')
    expect(lastCall().init?.method).toBe('POST')

    await connectorCliInstall('feishu')
    expect(lastCall().url.pathname).toBe('/api/connectors/feishu/cli/install')
    expect(lastCall().init?.method).toBe('POST')

    await connectorCliAuth('feishu')
    expect(lastCall().url.pathname).toBe('/api/connectors/feishu/cli/auth')
    expect(lastCall().init?.method).toBe('POST')

    await connectorCliAuthCancel('feishu')
    expect(lastCall().url.pathname).toBe('/api/connectors/feishu/cli/auth/cancel')
    expect(lastCall().init?.method).toBe('POST')

    await connectorCliInstallCancel('feishu')
    expect(lastCall().url.pathname).toBe('/api/connectors/feishu/cli/install/cancel')
    expect(lastCall().init?.method).toBe('POST')

    await connectorCliLogout('feishu')
    expect(lastCall().url.pathname).toBe('/api/connectors/feishu/cli/logout')
    expect(lastCall().init?.method).toBe('POST')
  })

  it('loads the connector market from GET /api/connectors/market', async () => {
    await listConnectorMarket()
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/connectors/market')
    expect((init?.method ?? 'GET').toUpperCase()).toBe('GET')
  })

  it('installs a market connector with an encoded slug', async () => {
    await installConnectorFromMarket('a/b')
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/connectors/market/a%2Fb/install')
    expect(init?.method).toBe('POST')
  })

  it('returns the local market avatar route with an encoded slug', async () => {
    await expect(connectorMarketAvatarPath('a/b')).resolves.toBe(
      '/api/connectors/market/a%2Fb/avatar'
    )
  })

  it('returns the local org-skill avatar route with an encoded slug', async () => {
    await expect(skillOrgAvatarPath('a/b')).resolves.toBe('/api/skills/available/a%2Fb/avatar')
  })

  it('reads skill detail content via POST /api/skills/detail with a key body', async () => {
    fetchMock.mockImplementation(
      async () =>
        new Response(JSON.stringify({ body: '# 正文', path: '/skills/travel/SKILL.md' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' }
        })
    )
    await expect(getSkillDetailContent('travel')).resolves.toEqual({
      body: '# 正文',
      path: '/skills/travel/SKILL.md'
    })
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/skills/detail')
    expect(init?.method).toBe('POST')
    expect(JSON.parse(String(init?.body))).toEqual({ key: 'travel' })
  })

  it('returns the local org-plugin avatar route with an encoded slug', async () => {
    await expect(orgPluginAvatarPath('a/b')).resolves.toBe('/api/plugins/org/a%2Fb/avatar')
  })

  it('lists enterprise plugins from GET /api/plugins/org', async () => {
    fetchMock.mockImplementation(
      async () =>
        new Response(JSON.stringify([{ slug: 'workbuddy.remote', name: '远程专家' }]), {
          status: 200,
          headers: { 'Content-Type': 'application/json' }
        })
    )
    await expect(listOrgPlugins()).resolves.toEqual([
      { slug: 'workbuddy.remote', name: '远程专家' }
    ])
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/plugins/org')
    expect((init?.method ?? 'GET').toUpperCase()).toBe('GET')
  })

  it('previews an enterprise plugin via GET /api/plugins/org/:slug/preview', async () => {
    fetchMock.mockImplementation(
      async () =>
        new Response(JSON.stringify({ description: '专家', tags: [] }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' }
        })
    )
    await expect(previewOrgPlugin('a/b')).resolves.toEqual({ description: '专家', tags: [] })
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/plugins/org/a%2Fb/preview')
    expect((init?.method ?? 'GET').toUpperCase()).toBe('GET')
  })

  it('installs an enterprise plugin via POST /api/plugins/org/:slug/install', async () => {
    fetchMock.mockImplementation(async () => new Response(null, { status: 204 }))
    await expect(installOrgPlugin('a/b')).resolves.toBeUndefined()
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/plugins/org/a%2Fb/install')
    expect(init?.method).toBe('POST')
  })

  it('imports a local connector with a JSON path body', async () => {
    await importConnectorLocal('/tmp/connector')
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/connectors/import-local')
    expect(init?.method).toBe('POST')
    expect(JSON.parse(String(init?.body))).toEqual({ path: '/tmp/connector' })
  })

  it('refreshes the org catalog via POST /api/org/refresh and tolerates 204', async () => {
    fetchMock.mockImplementation(async () => new Response(null, { status: 204 }))
    await expect(refreshOrgCatalog()).resolves.toBeUndefined()
    const { url, init } = lastCall()
    expect(url.pathname).toBe('/api/org/refresh')
    expect(init?.method).toBe('POST')
  })

  it('posts token fields and deletes token credentials', async () => {
    await saveConnectorToken('itjuzi-mcp', { ITJUZI_MCP_API_KEY: 'secret' })
    let call = lastCall()
    expect(call.url.pathname).toBe('/api/connectors/itjuzi-mcp/token')
    expect(call.init?.method).toBe('POST')
    expect(JSON.parse(String(call.init?.body))).toEqual({ ITJUZI_MCP_API_KEY: 'secret' })

    await clearConnectorToken('itjuzi-mcp')
    call = lastCall()
    expect(call.url.pathname).toBe('/api/connectors/itjuzi-mcp/token')
    expect(call.init?.method).toBe('DELETE')
  })

  it('passes through CLI status streaming fields', async () => {
    fetchMock.mockImplementation(
      async () =>
        new Response(
          JSON.stringify({
            status: 'disconnected',
            versionOk: null,
            installed: true,
            authState: 'running',
            authUrl: 'https://open.feishu.cn/page/cli?code=1',
            authOutput: 'QR',
            authError: null,
            installState: 'idle',
            installOutput: '',
            installError: null
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        )
    )
    const st = await connectorCliStatus('zspace-nas')
    expect(st.installed).toBe(true)
    expect(st.authState).toBe('running')
    expect(st.authUrl).toContain('open.feishu.cn')
  })
})
