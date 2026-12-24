import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  CONNECTOR_AUTH_POLL_MS,
  CONNECTOR_OAUTH_WAIT_MS,
  createConnectorAuthRunner
} from './connectorAddMenuAuth'
import type {
  ConnectorAuthorizeStart,
  ConnectorCliStatusView,
  ConnectorView
} from '../types/connector'

function connector(over: Partial<ConnectorView> = {}): ConnectorView {
  return {
    connectorId: 'demo',
    name: 'Demo',
    description: '',
    kind: 'mcp-oauth',
    authMode: 'oauth',
    enabled: false,
    status: 'needs-auth',
    skills: [],
    tools: [],
    ...over
  }
}

function cliStatus(over: Partial<ConnectorCliStatusView> = {}): ConnectorCliStatusView {
  return {
    status: 'disconnected',
    versionOk: null,
    installed: false,
    authState: 'idle',
    installState: 'idle',
    authUrl: null,
    ...over
  }
}

function makeDeps() {
  return {
    authorizeConnector: vi.fn(
      async (id: string): Promise<ConnectorAuthorizeStart> => ({
        connectorId: id,
        authorizeUrl: `https://auth.example.com/${id}`,
        state: 's'
      })
    ),
    listConnectors: vi.fn(async (): Promise<ConnectorView[]> => []),
    enableConnector: vi.fn(async (id: string) =>
      connector({ connectorId: id, enabled: true, status: 'enabled' })
    ),
    connectorCliStatus: vi.fn(async (): Promise<ConnectorCliStatusView> => cliStatus()),
    connectorCliInstall: vi.fn(async () => ({ started: true })),
    connectorCliAuth: vi.fn(async () => ({ started: true })),
    openExternalUrl: vi.fn(async () => undefined),
    onConnectors: vi.fn(),
    onConnectorUpdated: vi.fn(),
    onPendingChange: vi.fn(),
    onPhaseChange: vi.fn()
  }
}

describe('connector add-menu auth runner', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('oauth: authorizes, opens the auth url, polls and finishes when enabled', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)
    const c = connector()

    await runner.start(c)
    expect(deps.authorizeConnector).toHaveBeenCalledWith('demo')
    expect(deps.openExternalUrl).toHaveBeenCalledWith('https://auth.example.com/demo')
    expect(runner.isPending('demo')).toBe(true)
    expect(deps.onPendingChange).toHaveBeenLastCalledWith('demo', true)

    deps.listConnectors.mockResolvedValue([
      connector({ enabled: true, status: 'enabled' })
    ])
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS)

    expect(runner.isPending('demo')).toBe(false)
    expect(deps.onPendingChange).toHaveBeenLastCalledWith('demo', false)
    expect(deps.enableConnector).not.toHaveBeenCalled()
    expect(deps.onConnectors).toHaveBeenCalled()
    runner.dispose()
  })

  it('oauth: enables an open endpoint directly without opening an auth url', async () => {
    const deps = makeDeps()
    deps.authorizeConnector.mockResolvedValue({
      connectorId: 'demo',
      authorizeUrl: '',
      state: '',
      noAuth: true
    })
    deps.listConnectors.mockResolvedValue([
      connector({ enabled: true, status: 'enabled' })
    ])
    const runner = createConnectorAuthRunner(deps)

    await runner.start(connector())

    expect(deps.openExternalUrl).not.toHaveBeenCalled()
    expect(deps.listConnectors).toHaveBeenCalled()
    expect(deps.onConnectors).toHaveBeenCalledWith([
      expect.objectContaining({ connectorId: 'demo', enabled: true, status: 'enabled' })
    ])
    expect(runner.isPending('demo')).toBe(false)
    runner.dispose()
  })

  it('oauth: enables the connector when authorized but not yet enabled', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)

    await runner.start(connector())
    deps.listConnectors.mockResolvedValue([connector({ enabled: false, status: 'authorized' })])
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS)

    expect(deps.enableConnector).toHaveBeenCalledWith('demo')
    expect(deps.onConnectorUpdated).toHaveBeenCalledWith(
      expect.objectContaining({ connectorId: 'demo', enabled: true })
    )
    expect(runner.isPending('demo')).toBe(false)
    runner.dispose()
  })

  it('oauth: clears pending after the wait timeout without enabling', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)

    await runner.start(connector())
    deps.listConnectors.mockResolvedValue([connector({ enabled: false, status: 'needs-auth' })])
    await vi.advanceTimersByTimeAsync(CONNECTOR_OAUTH_WAIT_MS + CONNECTOR_AUTH_POLL_MS)

    expect(runner.isPending('demo')).toBe(false)
    expect(deps.enableConnector).not.toHaveBeenCalled()
    runner.dispose()
  })

  it('cli: installs, then logs in, opens auth url once and enables on success', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)
    const c = connector({ kind: 'cli-only', authMode: 'cli', status: 'disabled' })

    await runner.start(c)
    expect(deps.connectorCliStatus).toHaveBeenCalledTimes(1)
    expect(deps.connectorCliInstall).toHaveBeenCalledWith('demo')
    expect(runner.isPending('demo')).toBe(true)
    expect(deps.onPhaseChange).toHaveBeenLastCalledWith('demo', 'installing')

    // 安装完成 → 自动进入登录
    deps.connectorCliStatus.mockResolvedValue(
      cliStatus({ installed: true, installState: 'succeeded' })
    )
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS)
    expect(deps.connectorCliAuth).toHaveBeenCalledWith('demo')
    expect(deps.onPhaseChange).toHaveBeenLastCalledWith('demo', 'authorizing')

    // 登录输出 authUrl → 打开授权页
    deps.connectorCliStatus.mockResolvedValue(
      cliStatus({ installed: true, authState: 'running', authUrl: 'https://cli.example.com/auth' })
    )
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS)
    expect(deps.openExternalUrl).toHaveBeenCalledWith('https://cli.example.com/auth')
    expect(runner.isPending('demo')).toBe(true)

    // 再次轮询同一个 authUrl 不重复打开；登录成功 → 刷新并启用
    deps.listConnectors.mockResolvedValue([
      connector({ connectorId: 'demo', kind: 'cli-only', authMode: 'cli', status: 'authorized' })
    ])
    deps.connectorCliStatus.mockResolvedValue(
      cliStatus({ installed: true, authState: 'succeeded', authUrl: 'https://cli.example.com/auth' })
    )
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS)
    expect(deps.openExternalUrl).toHaveBeenCalledTimes(1)
    expect(deps.enableConnector).toHaveBeenCalledWith('demo')
    expect(runner.isPending('demo')).toBe(false)
    expect(deps.onPhaseChange).toHaveBeenLastCalledWith('demo', null)
    runner.dispose()
  })

  it('cli: already logged in enables directly without install or login', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)
    deps.connectorCliStatus.mockResolvedValue(cliStatus({ status: 'connected' }))

    await runner.start(connector({ kind: 'cli-only', authMode: 'cli', status: 'disabled' }))

    expect(deps.connectorCliInstall).not.toHaveBeenCalled()
    expect(deps.connectorCliAuth).not.toHaveBeenCalled()
    expect(deps.enableConnector).toHaveBeenCalledWith('demo')
    expect(runner.isPending('demo')).toBe(false)
    runner.dispose()
  })

  it('cli: stops polling when login fails or is cancelled', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)
    deps.connectorCliStatus.mockResolvedValueOnce(cliStatus({ installed: true }))

    await runner.start(connector({ kind: 'cli-only', authMode: 'cli', status: 'disabled' }))
    deps.connectorCliStatus.mockResolvedValue(
      cliStatus({ installed: true, authState: 'failed', authError: 'nope' })
    )
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS)

    expect(runner.isPending('demo')).toBe(false)
    expect(deps.enableConnector).not.toHaveBeenCalled()
    const calls = deps.connectorCliStatus.mock.calls.length
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS * 3)
    expect(deps.connectorCliStatus.mock.calls.length).toBe(calls)
    runner.dispose()
  })

  it('tracks pending state per connector so one auth does not lock others', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)

    await runner.start(connector({ connectorId: 'a' }))
    await runner.start(connector({ connectorId: 'b' }))
    expect(runner.isPending('a')).toBe(true)
    expect(runner.isPending('b')).toBe(true)

    // 重复点击已在授权中的连接器不再发起授权
    await runner.start(connector({ connectorId: 'a' }))
    expect(deps.authorizeConnector).toHaveBeenCalledTimes(2)

    deps.listConnectors.mockResolvedValue([
      connector({ connectorId: 'a', enabled: true, status: 'enabled' }),
      connector({ connectorId: 'b', enabled: false, status: 'needs-auth' })
    ])
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS)
    expect(runner.isPending('a')).toBe(false)
    expect(runner.isPending('b')).toBe(true)
    runner.dispose()
  })

  it('dispose clears pending state and stops all polling timers', async () => {
    const deps = makeDeps()
    const runner = createConnectorAuthRunner(deps)

    await runner.start(connector())
    runner.dispose()
    expect(runner.isPending('demo')).toBe(false)

    const calls = deps.listConnectors.mock.calls.length
    await vi.advanceTimersByTimeAsync(CONNECTOR_AUTH_POLL_MS * 5)
    expect(deps.listConnectors.mock.calls.length).toBe(calls)
  })
})
