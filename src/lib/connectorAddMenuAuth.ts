/**
 * Composer "+" 菜单里「需授权」连接器的一键授权流程。
 *
 * 与设置页 ConnectorsPanel 的连接逻辑保持一致，但不依赖面板 UI：
 * - OAuth / server-side：authorizeConnector → 打开授权 URL → 每 2s 轮询列表，授权成功后补一次启用。
 * - CLI：查状态 → 未安装先安装、未登录再登录 → 出现 authUrl 时打开 → 登录成功后启用。
 *
 * 每个连接器独立计时与状态，互不阻塞；dispose() 清掉所有定时器。
 */

import type {
  ConnectorAuthorizeStart,
  ConnectorCliStatusView,
  ConnectorView
} from '../types/connector'
import { isCliConnector, isOAuthConnector, isTokenConnector } from './connectorAddMenu'

export const CONNECTOR_AUTH_POLL_MS = 2000
/** OAuth 后台等 loopback 回调的最长时间（与后端 180s 超时对齐）。 */
export const CONNECTOR_OAUTH_WAIT_MS = 180_000
/** CLI 安装 / 登录后台任务的轮询上限（与后端 300s 超时对齐）。 */
export const CONNECTOR_CLI_WAIT_MS = 300_000

export type ConnectorAuthPhase = 'oauth' | 'installing' | 'authorizing'

export interface ConnectorAuthDeps {
  authorizeConnector(connectorId: string): Promise<ConnectorAuthorizeStart>
  listConnectors(): Promise<ConnectorView[]>
  enableConnector(connectorId: string): Promise<ConnectorView>
  connectorCliStatus(connectorId: string): Promise<ConnectorCliStatusView>
  connectorCliInstall(connectorId: string): Promise<unknown>
  connectorCliAuth(connectorId: string): Promise<unknown>
  openExternalUrl(url: string): Promise<unknown>
  /** 轮询拿到的新列表回写到 UI。 */
  onConnectors(list: ConnectorView[]): void
  /** 启用结果回写到 UI。 */
  onConnectorUpdated?(updated: ConnectorView): void
  /** 单个连接器的「授权中」状态变化。 */
  onPendingChange?(connectorId: string, pending: boolean): void
  /** 进行中的阶段（安装 CLI / 登录授权 / OAuth），null 表示结束。 */
  onPhaseChange?(connectorId: string, phase: ConnectorAuthPhase | null): void
  pollIntervalMs?: number
  oauthWaitMs?: number
  cliWaitMs?: number
}

export interface ConnectorAuthRunner {
  /** 按连接器类型发起授权；已在授权中的连接器重复调用会被忽略。 */
  start(connector: ConnectorView): Promise<void>
  isPending(connectorId: string): boolean
  /** 组件卸载时清理所有定时器。 */
  dispose(): void
}

export function createConnectorAuthRunner(deps: ConnectorAuthDeps): ConnectorAuthRunner {
  const pollIntervalMs = deps.pollIntervalMs ?? CONNECTOR_AUTH_POLL_MS
  const oauthWaitMs = deps.oauthWaitMs ?? CONNECTOR_OAUTH_WAIT_MS
  const cliWaitMs = deps.cliWaitMs ?? CONNECTOR_CLI_WAIT_MS

  const pending = new Set<string>()
  const phases = new Map<string, ConnectorAuthPhase>()
  const timers = new Map<string, ReturnType<typeof setTimeout>>()
  const gens = new Map<string, number>()
  let disposed = false

  function nextGen(id: string): number {
    const g = (gens.get(id) ?? 0) + 1
    gens.set(id, g)
    return g
  }

  function cancelPoll(id: string) {
    const timer = timers.get(id)
    if (timer !== undefined) {
      clearTimeout(timer)
      timers.delete(id)
    }
    nextGen(id)
  }

  function setPending(id: string, value: boolean) {
    if (value) pending.add(id)
    else pending.delete(id)
    deps.onPendingChange?.(id, value)
  }

  function setPhase(id: string, phase: ConnectorAuthPhase | null) {
    if (phase) phases.set(id, phase)
    else phases.delete(id)
    deps.onPhaseChange?.(id, phase)
  }

  function finish(id: string) {
    cancelPoll(id)
    setPhase(id, null)
    setPending(id, false)
  }

  function schedule(id: string, gen: number, fn: () => void | Promise<void>) {
    if (disposed || gens.get(id) !== gen) return
    const timer = setTimeout(() => {
      timers.delete(id)
      if (gens.get(id) === gen) void fn()
    }, pollIntervalMs)
    timers.set(id, timer)
  }

  async function enableAndFinish(id: string) {
    try {
      const updated = await deps.enableConnector(id)
      deps.onConnectorUpdated?.(updated)
    } catch {
      /* 启用失败不阻塞：下次点击可重试 */
    }
    finish(id)
  }

  // ---- OAuth / server-side ----

  async function runOAuth(c: ConnectorView) {
    const id = c.connectorId
    cancelPoll(id)
    const gen = nextGen(id)
    setPhase(id, 'oauth')
    setPending(id, true)
    try {
      if (c.status === 'authorized' || c.status === 'enabled') {
        await enableAndFinish(id)
        return
      }
      const start = await deps.authorizeConnector(id)
      if (gens.get(id) !== gen) return
      if (start.noAuth) {
        try {
          const list = await deps.listConnectors()
          if (gens.get(id) === gen) deps.onConnectors(list)
        } catch {
          /* 列表刷新失败不阻塞：后端已启用 */
        }
        finish(id)
        return
      }
      await deps.openExternalUrl(start.authorizeUrl)
      if (gens.get(id) !== gen) return
      const deadline = Date.now() + oauthWaitMs
      const tick = async () => {
        try {
          const list = await deps.listConnectors()
          if (gens.get(id) !== gen) return
          deps.onConnectors(list)
          const cur = list.find(x => x.connectorId === id)
          if (cur && (cur.status === 'authorized' || cur.status === 'enabled')) {
            if (cur.enabled) finish(id)
            else await enableAndFinish(id)
            return
          }
        } catch {
          /* 轮询期间瞬时失败忽略 */
        }
        if (gens.get(id) !== gen) return
        if (Date.now() >= deadline) {
          finish(id)
          return
        }
        schedule(id, gen, tick)
      }
      schedule(id, gen, tick)
    } catch {
      finish(id)
    }
  }

  // ---- CLI ----

  async function startCliInstall(id: string, gen: number) {
    try {
      await deps.connectorCliInstall(id)
    } catch {
      finish(id)
      return
    }
    if (gens.get(id) !== gen) return
    const deadline = Date.now() + cliWaitMs
    const tick = async () => {
      try {
        const st = await deps.connectorCliStatus(id)
        if (gens.get(id) !== gen) return
        const done =
          st.installState === 'succeeded' || st.versionOk === true || st.installed === true
        if (done) {
          await startCliAuth(id, gen)
          return
        }
        if (st.installState === 'failed' || st.installState === 'cancelled') {
          finish(id)
          return
        }
      } catch {
        /* 轮询期间瞬时失败忽略 */
      }
      if (gens.get(id) !== gen) return
      if (Date.now() >= deadline) {
        finish(id)
        return
      }
      schedule(id, gen, tick)
    }
    schedule(id, gen, tick)
  }

  async function finishCliAuth(id: string) {
    try {
      const list = await deps.listConnectors()
      deps.onConnectors(list)
    } catch {
      /* 列表刷新失败不阻塞启用 */
    }
    await enableAndFinish(id)
  }

  async function startCliAuth(id: string, gen: number) {
    setPhase(id, 'authorizing')
    try {
      await deps.connectorCliAuth(id)
    } catch {
      finish(id)
      return
    }
    if (gens.get(id) !== gen) return
    let openedAuthUrl: string | null = null
    const deadline = Date.now() + cliWaitMs
    const tick = async () => {
      try {
        const st = await deps.connectorCliStatus(id)
        if (gens.get(id) !== gen) return
        if (st.authUrl && st.authUrl !== openedAuthUrl) {
          openedAuthUrl = st.authUrl
          try {
            await deps.openExternalUrl(st.authUrl)
          } catch {
            /* 打开失败时用户可稍后在设置页手动打开 */
          }
          if (gens.get(id) !== gen) return
        }
        if (st.authState === 'succeeded' || st.status === 'connected') {
          await finishCliAuth(id)
          return
        }
        if (st.authState === 'failed' || st.authState === 'cancelled') {
          finish(id)
          return
        }
      } catch {
        /* 轮询期间瞬时失败忽略 */
      }
      if (gens.get(id) !== gen) return
      if (Date.now() >= deadline) {
        finish(id)
        return
      }
      schedule(id, gen, tick)
    }
    schedule(id, gen, tick)
  }

  async function runCli(c: ConnectorView) {
    const id = c.connectorId
    cancelPoll(id)
    const gen = nextGen(id)
    setPhase(id, 'installing')
    setPending(id, true)
    try {
      const st = await deps.connectorCliStatus(id)
      if (gens.get(id) !== gen) return
      if (st.status === 'connected') {
        await enableAndFinish(id)
        return
      }
      if (st.installed === true || st.versionOk === true) {
        await startCliAuth(id, gen)
      } else {
        await startCliInstall(id, gen)
      }
    } catch {
      finish(id)
    }
  }

  async function start(c: ConnectorView) {
    if (disposed) return
    const id = c.connectorId
    if (pending.has(id)) return
    // token 连接器需要表单输入，不能在加号菜单里无交互地完成。
    if (isTokenConnector(c)) return
    if (isCliConnector(c)) {
      await runCli(c)
      return
    }
    if (isOAuthConnector(c)) {
      await runOAuth(c)
      return
    }
    cancelPoll(id)
    const gen = nextGen(id)
    setPhase(id, 'authorizing')
    setPending(id, true)
    if (gens.get(id) === gen) await enableAndFinish(id)
  }

  function dispose() {
    disposed = true
    for (const timer of timers.values()) clearTimeout(timer)
    timers.clear()
    for (const id of Array.from(pending)) setPending(id, false)
    for (const id of Array.from(phases.keys())) setPhase(id, null)
    for (const id of Array.from(gens.keys())) nextGen(id)
  }

  return {
    start,
    isPending: id => pending.has(id),
    dispose
  }
}
