// @vitest-environment happy-dom
import { beforeEach, describe, expect, it, vi } from 'vitest'

const hoisted = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn()
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: hoisted.invoke,
  isTauri: () => true
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: hoisted.listen
}))

import {
  authorizeConnector,
  connectorCliAuth,
  connectorCliAuthCancel,
  connectorCliInstall,
  connectorCliInstallCancel,
  connectorCliLogout,
  connectorCliStatus,
  disableConnector,
  enableConnector,
  unbindConnector,
  saveConnectorToken,
  clearConnectorToken,
  importConnectorLocal,
  installConnectorFromMarket,
  getConnector,
  listConnectorMarket,
  connectorMarketAvatarPath,
  skillOrgAvatarPath,
  orgPluginAvatarPath,
  listConnectors,
  refreshOrgCatalog,
  rescanConnectors
} from './tauri'

describe('tauri connector commands', () => {
  beforeEach(() => {
    hoisted.invoke.mockReset()
    hoisted.invoke.mockResolvedValue(undefined)
  })

  it('listConnectors invokes list_connectors', async () => {
    hoisted.invoke.mockResolvedValue([])
    await expect(listConnectors()).resolves.toEqual([])
    expect(hoisted.invoke).toHaveBeenCalledWith('list_connectors')
  })

  it('getConnector invokes get_connector with connectorId', async () => {
    await getConnector('getnote')
    expect(hoisted.invoke).toHaveBeenCalledWith('get_connector', { connectorId: 'getnote' })
  })

  it('rescanConnectors invokes rescan_connectors and returns the scanned count', async () => {
    hoisted.invoke.mockResolvedValue(8)
    await expect(rescanConnectors()).resolves.toBe(8)
    expect(hoisted.invoke).toHaveBeenCalledWith('rescan_connectors')
  })

  it('enableConnector invokes enable_connector with connectorId', async () => {
    await enableConnector('getnote')
    expect(hoisted.invoke).toHaveBeenCalledWith('enable_connector', { connectorId: 'getnote' })
  })

  it('disableConnector invokes disable_connector with connectorId', async () => {
    await disableConnector('getnote')
    expect(hoisted.invoke).toHaveBeenCalledWith('disable_connector', { connectorId: 'getnote' })
  })

  it('unbindConnector invokes unbind_connector with connectorId', async () => {
    await unbindConnector('getnote')
    expect(hoisted.invoke).toHaveBeenCalledWith('unbind_connector', { connectorId: 'getnote' })
  })

  it('authorizeConnector invokes authorize_connector and returns the start payload', async () => {
    const start = { connectorId: 'getnote', authorizeUrl: 'https://example.test/auth', state: 's' }
    hoisted.invoke.mockResolvedValue(start)
    await expect(authorizeConnector('getnote')).resolves.toEqual(start)
    expect(hoisted.invoke).toHaveBeenCalledWith('authorize_connector', { connectorId: 'getnote' })
  })

  it('saveConnectorToken invokes save_connector_token with fields', async () => {
    await saveConnectorToken('itjuzi-mcp', { ITJUZI_MCP_API_KEY: 'secret' })
    expect(hoisted.invoke).toHaveBeenCalledWith('save_connector_token', {
      connectorId: 'itjuzi-mcp',
      values: { ITJUZI_MCP_API_KEY: 'secret' }
    })
  })

  it('clearConnectorToken invokes clear_connector_token', async () => {
    await clearConnectorToken('itjuzi-mcp')
    expect(hoisted.invoke).toHaveBeenCalledWith('clear_connector_token', {
      connectorId: 'itjuzi-mcp'
    })
  })

  it('connectorCliStatus invokes connector_cli_status', async () => {
    await connectorCliStatus('feishu')
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_cli_status', { connectorId: 'feishu' })
  })

  it('connectorCliInstall invokes connector_cli_install', async () => {
    await connectorCliInstall('feishu')
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_cli_install', { connectorId: 'feishu' })
  })

  it('connectorCliAuth invokes connector_cli_auth', async () => {
    await connectorCliAuth('feishu')
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_cli_auth', { connectorId: 'feishu' })
  })

  it('connectorCliAuthCancel invokes connector_cli_auth_cancel', async () => {
    await connectorCliAuthCancel('feishu')
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_cli_auth_cancel', {
      connectorId: 'feishu'
    })
  })

  it('connectorCliInstallCancel invokes connector_cli_install_cancel', async () => {
    await connectorCliInstallCancel('feishu')
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_cli_install_cancel', {
      connectorId: 'feishu'
    })
  })

  it('connectorCliLogout invokes connector_cli_logout and returns the command result', async () => {
    const out = { success: true, exitCode: 0, stdout: 'ok', stderr: '', timedOut: false }
    hoisted.invoke.mockResolvedValue(out)
    await expect(connectorCliLogout('feishu')).resolves.toEqual(out)
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_cli_logout', { connectorId: 'feishu' })
  })

  it('listConnectorMarket invokes connector_market_catalog', async () => {
    const catalog = { connectors: [], catalogHash: 'h' }
    hoisted.invoke.mockResolvedValue(catalog)
    await expect(listConnectorMarket()).resolves.toEqual(catalog)
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_market_catalog')
  })

  it('connectorMarketAvatarPath invokes connector_market_avatar with slug', async () => {
    hoisted.invoke.mockResolvedValue('/app/connectors-marketplace/avatars/feishu/1.0.0')
    await expect(connectorMarketAvatarPath('feishu')).resolves.toBe(
      '/app/connectors-marketplace/avatars/feishu/1.0.0'
    )
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_market_avatar', { slug: 'feishu' })
    hoisted.invoke.mockResolvedValue(null)
    await expect(connectorMarketAvatarPath('no-avatar')).resolves.toBeNull()
  })

  it('skillOrgAvatarPath invokes skill_org_avatar with slug', async () => {
    hoisted.invoke.mockResolvedValue('/app/org-marketplace/avatars/skills/travel/1.0.0')
    await expect(skillOrgAvatarPath('travel')).resolves.toBe(
      '/app/org-marketplace/avatars/skills/travel/1.0.0'
    )
    expect(hoisted.invoke).toHaveBeenCalledWith('skill_org_avatar', { slug: 'travel' })
    hoisted.invoke.mockResolvedValue(null)
    await expect(skillOrgAvatarPath('no-avatar')).resolves.toBeNull()
  })

  it('orgPluginAvatarPath invokes org_plugin_avatar with slug', async () => {
    hoisted.invoke.mockResolvedValue('/app/org-marketplace/avatars/plugins/expert/1.0.0')
    await expect(orgPluginAvatarPath('expert')).resolves.toBe(
      '/app/org-marketplace/avatars/plugins/expert/1.0.0'
    )
    expect(hoisted.invoke).toHaveBeenCalledWith('org_plugin_avatar', { slug: 'expert' })
    hoisted.invoke.mockResolvedValue(null)
    await expect(orgPluginAvatarPath('no-avatar')).resolves.toBeNull()
  })

  it('refreshOrgCatalog invokes refresh_org_catalog', async () => {
    await refreshOrgCatalog()
    expect(hoisted.invoke).toHaveBeenCalledWith('refresh_org_catalog')
  })

  it('installConnectorFromMarket invokes connector_market_install with slug', async () => {
    await installConnectorFromMarket('feishu')
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_market_install', { slug: 'feishu' })
  })

  it('importConnectorLocal invokes connector_import_local with path', async () => {
    await importConnectorLocal('/tmp/connector')
    expect(hoisted.invoke).toHaveBeenCalledWith('connector_import_local', {
      path: '/tmp/connector'
    })
  })
})
