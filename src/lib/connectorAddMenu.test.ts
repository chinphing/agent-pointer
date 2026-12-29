import { describe, expect, it } from 'vitest'
import {
  buildConnectorEntries,
  connectorNeedsAuth,
  connectorToggleAction,
  isConnectorConnected,
  isMarketOnlyConnector,
  isTokenConnector,
  mergeConnectorsWithMarket
} from './connectorAddMenu'
import { filterSummonItems } from './summonCatalog'
import type { ConnectorMarketItem, ConnectorView } from '../types/connector'

function connector(over: Partial<ConnectorView> = {}): ConnectorView {
  return {
    connectorId: 'demo',
    name: 'Demo',
    description: '',
    kind: 'mcp-oauth',
    authMode: 'oauth',
    enabled: false,
    status: 'disabled',
    skills: [],
    tools: [],
    ...over
  }
}

function marketItem(over: Partial<ConnectorMarketItem> = {}): ConnectorMarketItem {
  return {
    slug: 'demo',
    name: 'Demo',
    description: '',
    version: '1.0.0',
    hash: '',
    sizeBytes: 0,
    activation: 'optional',
    installed: false,
    installedVersion: '',
    installedHash: '',
    enabled: false,
    ...over
  }
}

describe('connector add-menu helpers', () => {
  it('treats a connector as connected only when enabled with ready status', () => {
    expect(isConnectorConnected(connector({ enabled: true, status: 'enabled' }))).toBe(true)
    expect(isConnectorConnected(connector({ enabled: true, status: 'authorized' }))).toBe(true)
    expect(isConnectorConnected(connector({ enabled: true, status: 'needs-auth' }))).toBe(false)
    expect(isConnectorConnected(connector({ enabled: false, status: 'authorized' }))).toBe(false)
  })

  it('flags oauth / server-side / cli connectors as needing auth until authorized', () => {
    expect(connectorNeedsAuth(connector({ status: 'needs-auth' }))).toBe(true)
    expect(connectorNeedsAuth(connector({ authMode: 'oauth', status: 'disabled' }))).toBe(true)
    expect(
      connectorNeedsAuth(connector({ authMode: 'oauth', status: 'authorized' }))
    ).toBe(false)
    expect(
      connectorNeedsAuth(
        connector({ authMode: 'server-side', kind: 'mcp-server-side', status: 'disabled' })
      )
    ).toBe(true)
    expect(connectorNeedsAuth(connector({ authMode: 'cli', status: 'disabled' }))).toBe(true)
    expect(
      connectorNeedsAuth(connector({ authMode: 'server-side', kind: 'builtin', status: 'disabled' }))
    ).toBe(false)
  })

  it('treats token connectors as needing credentials until authorized', () => {
    expect(isTokenConnector(connector({ authMode: 'token', kind: 'mcp-token' }))).toBe(true)
    expect(
      connectorNeedsAuth(connector({ authMode: 'token', kind: 'mcp-token', status: 'disabled' }))
    ).toBe(true)
    expect(
      connectorNeedsAuth(connector({ authMode: 'token', kind: 'mcp-token', status: 'authorized' }))
    ).toBe(false)
    expect(
      connectorToggleAction(connector({ authMode: 'token', kind: 'mcp-token', status: 'disabled' }))
    ).toBe('authorize')
    expect(
      connectorToggleAction(connector({ authMode: 'token', kind: 'mcp-token', status: 'authorized' }))
    ).toBe('enable')
  })

  it('maps a click to disable / enable / authorize', () => {
    expect(connectorToggleAction(connector({ enabled: true, status: 'enabled' }))).toBe('disable')
    expect(connectorToggleAction(connector({ authMode: 'oauth', status: 'needs-auth' }))).toBe(
      'authorize'
    )
    expect(connectorToggleAction(connector({ authMode: 'cli', status: 'disabled' }))).toBe(
      'authorize'
    )
    expect(
      connectorToggleAction(connector({ authMode: 'oauth', status: 'authorized' }))
    ).toBe('enable')
    expect(
      connectorToggleAction(connector({ authMode: 'server-side', kind: 'builtin', status: 'disabled' }))
    ).toBe('enable')
  })

  it('builds searchable entries and filters them by name / description / kind', () => {
    const entries = buildConnectorEntries([
      connector({ connectorId: 'github', name: 'GitHub', description: 'Repos & issues' }),
      connector({ connectorId: 'feishu-cli', name: '', authMode: 'cli', kind: 'cli-only' })
    ])
    expect(entries[0]).toMatchObject({ id: 'github', name: 'GitHub' })
    expect(entries[1].name).toBe('feishu-cli')
    expect(filterSummonItems(entries, 'github').map(e => e.id)).toEqual(['github'])
    expect(filterSummonItems(entries, 'issues').map(e => e.id)).toEqual(['github'])
    expect(filterSummonItems(entries, 'cli').map(e => e.id)).toEqual(['feishu-cli'])
    expect(filterSummonItems(entries, 'nope')).toEqual([])
  })

  it('merges market-only connectors after local ones and skips installed / duplicate slugs', () => {
    const merged = mergeConnectorsWithMarket(
      [connector({ connectorId: 'github', name: 'GitHub' })],
      [
        marketItem({ slug: 'github', name: 'GitHub 市场', description: 'dup' }),
        marketItem({ slug: 'feishu', name: '飞书', description: '飞书连接器' }),
        marketItem({ slug: 'already', name: '已安装', installed: true })
      ]
    )
    expect(merged.map(c => c.connectorId)).toEqual(['github', 'feishu'])
    expect(merged[0].name).toBe('GitHub')
    expect(merged[1]).toMatchObject({
      connectorId: 'feishu',
      name: '飞书',
      description: '飞书连接器',
      kind: 'market',
      authMode: '',
      enabled: false,
      status: 'disabled',
      skills: [],
      tools: [],
      avatar: null
    })
    expect(isMarketOnlyConnector(merged[0])).toBe(false)
    expect(isMarketOnlyConnector(merged[1])).toBe(true)
  })

  it('falls back to slug for unnamed market connectors and tolerates missing catalog', () => {
    const merged = mergeConnectorsWithMarket([], [
      marketItem({ slug: 'unnamed', name: '', description: '' })
    ])
    expect(merged[0]).toMatchObject({ connectorId: 'unnamed', name: 'unnamed' })
    expect(mergeConnectorsWithMarket([], null)).toEqual([])
    expect(mergeConnectorsWithMarket([], undefined)).toEqual([])
  })
})
