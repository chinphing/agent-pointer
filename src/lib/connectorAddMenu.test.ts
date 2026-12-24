import { describe, expect, it } from 'vitest'
import {
  buildConnectorEntries,
  connectorNeedsAuth,
  connectorToggleAction,
  isConnectorConnected
} from './connectorAddMenu'
import { filterSummonItems } from './summonCatalog'
import type { ConnectorView } from '../types/connector'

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
})
