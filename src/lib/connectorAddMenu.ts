/**
 * Pure helpers for the composer "+" add menu connector panel.
 *
 * Connectors are user-level global toggles (not session summons): the menu
 * lists them, filters them with the same token search as skills / experts,
 * and maps a click to disable / enable / open-settings-for-auth.
 */

import type { ConnectorMarketItem, ConnectorView } from '../types/connector'
import type { SummonItem } from './summonCatalog'

type ConnectorAuthShape = Pick<ConnectorView, 'authMode' | 'kind'>

export function isCliConnector(c: ConnectorAuthShape): boolean {
  return c.authMode === 'cli'
}

export function isOAuthConnector(c: ConnectorAuthShape): boolean {
  // server-side 的 HTTP MCP 连接器同样走 OAuth 授权流程。
  return c.authMode === 'oauth' || c.kind === 'mcp-server-side'
}

/** token-schema 连接器：需要在设置页填写凭证，不走 OAuth / CLI。 */
export function isTokenConnector(c: ConnectorAuthShape): boolean {
  return c.authMode === 'token' || c.kind === 'mcp-token'
}

/** 已连接 = 已启用且状态为已授权 / 已启用。 */
export function isConnectorConnected(
  c: Pick<ConnectorView, 'enabled' | 'status'>
): boolean {
  return c.enabled && (c.status === 'enabled' || c.status === 'authorized')
}

/** 需要授权（OAuth / CLI 登录）才能启用。 */
export function connectorNeedsAuth(
  c: Pick<ConnectorView, 'enabled' | 'status' | 'authMode' | 'kind'>
): boolean {
  if (isConnectorConnected(c)) return false
  if (c.status === 'needs-auth') return true
  if (isCliConnector(c)) return true
  if (isTokenConnector(c)) return c.status !== 'authorized' && c.status !== 'enabled'
  if (isOAuthConnector(c)) return c.status !== 'authorized' && c.status !== 'enabled'
  return false
}

export type ConnectorToggleAction = 'disable' | 'enable' | 'authorize'

export function connectorToggleAction(
  c: Pick<ConnectorView, 'enabled' | 'status' | 'authMode' | 'kind'>
): ConnectorToggleAction {
  if (c.enabled) return 'disable'
  if (connectorNeedsAuth(c)) return 'authorize'
  return 'enable'
}

/** 市场目录里的未安装连接器（kind='market'，仅用于加号菜单展示）。 */
export function isMarketOnlyConnector(c: Pick<ConnectorView, 'kind'>): boolean {
  return c.kind === 'market'
}

/**
 * 合并本地已安装连接器与市场未安装连接器：本地优先，
 * 市场目录里已安装或与本地同 id 的条目不再重复出现。
 */
export function mergeConnectorsWithMarket(
  local: readonly ConnectorView[],
  market: readonly ConnectorMarketItem[] | null | undefined
): ConnectorView[] {
  const localIds = new Set(local.map(c => c.connectorId))
  const marketOnly = (market ?? [])
    .filter(item => !item.installed && !localIds.has(item.slug))
    .map<ConnectorView>(item => ({
      connectorId: item.slug,
      name: item.name || item.slug,
      description: item.description,
      kind: 'market',
      authMode: '',
      enabled: false,
      status: 'disabled',
      skills: [],
      tools: [],
      avatar: null
    }))
  return [...local, ...marketOnly]
}

export interface ConnectorAddMenuEntry extends SummonItem {
  connector: ConnectorView
}

/** 映射成可复用的 summon 条目形状，交给 filterSummonItems / paginateSummonItems。 */
export function buildConnectorEntries(
  connectors: readonly ConnectorView[]
): ConnectorAddMenuEntry[] {
  return connectors.map(c => ({
    id: c.connectorId,
    name: c.name || c.connectorId,
    description: c.description,
    tags: [c.kind, c.authMode],
    connector: c
  }))
}
