<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { LoaderCircle, Plus, X } from 'lucide-vue-next'
import PanelHeader from '../PanelHeader.vue'
import PanelGlyph from '../PanelGlyph.vue'
import PanelSearch from '../PanelSearch.vue'
import PanelTabs from '../PanelTabs.vue'
import ConnectorDetailSummary from './ConnectorDetailSummary.vue'
import ConnectorTokenForm from './ConnectorTokenForm.vue'
import { openExternalUrl } from '../../../lib/openExternalUrl'
import { isTauriRuntime } from '../../../lib/runtime'
import { usePlatformAuthStore } from '../../../stores/platformAuth'
import { connectorAvatarSrc, connectorMarketAvatarSrc } from '../../../lib/summonAvatars'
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
  listConnectorMarket,
  installConnectorFromMarket,
  connectorMarketAvatarPath,
  importConnectorLocal
} from '../../../lib/api'
import type {
  ConnectorView,
  ConnectorCliStatusView,
  ConnectorMarketCatalog
} from '../../../types/connector'

const { t } = useI18n()

const isDesktop = isTauriRuntime()
const platformAuth = usePlatformAuthStore()
/** standalone 没有控制面：隐藏并跳过连接器市场。 */
const isStandalone = computed(() => platformAuth.isStandalone)

const POLL_INTERVAL_MS = 2000
/** OAuth 后台等待 loopback 回调的最长时间（与后端 180s 超时对齐）。 */
const OAUTH_WAIT_MS = 180_000
/** CLI 安装 / 登录后台任务的轮询上限（与后端 300s 超时对齐）。 */
const CLI_WAIT_MS = 300_000
/** 连接器列表首屏 / 每次增量渲染数量。 */
const PAGE_SIZE = 20

const connectors = ref<ConnectorView[]>([])
const loading = ref(false)
const message = ref('')
const error = ref('')
const q = ref('')
const statusFilter = ref<'all' | 'connected' | 'disconnected'>('all')
/** 当前已渲染的连接器数量（首屏 20，滚动到底或点「加载更多」每次 +20）。 */
const visibleCount = ref(PAGE_SIZE)
const loadMoreSentinel = ref<HTMLElement | null>(null)
let loadMoreObserver: IntersectionObserver | null = null
/** 详情弹窗中的连接器 id。 */
const detailId = ref('')
/** 详情接口返回的技能名 / 工具名（列表只带元数据，打开详情时按需加载）。 */
const detailView = ref<ConnectorView | null>(null)
/** CLI 设备码授权弹窗中的连接器 id。 */
const authModalId = ref('')
/** token 表单输入（key → value）；已保存字段留空表示保持不变。 */
const tokenValues = reactive<Record<string, string>>({})
const tokenSaving = ref(false)
const tokenError = ref('')

/** 自定义连接器弹窗（本地包导入；导入 token 连接器后原地展示凭证表单）。 */
const customModalOpen = ref(false)
const customTokenConnector = ref<ConnectorView | null>(null)
const localPath = ref('')
const localImporting = ref(false)
const localError = ref('')
/** 连接器市场目录（打开面板时并行拉取，失败不阻断本地列表）。 */
const marketLoading = ref(false)
const marketError = ref('')
const marketCatalog = ref<ConnectorMarketCatalog | null>(null)
/** 市场未安装连接器的头像本地缓存路径（桌面端按需解析；slug → 本地路径）。 */
const marketAvatars = ref<Record<string, string>>({})
/** 正在解析头像的 slug（避免重复请求）。 */
const marketAvatarPending = new Set<string>()
/** 目录里带 avatarUrl 的市场条目：没有头像的条目不发起头像请求，直接回退首字占位。 */
const marketAvatarSlugs = computed<Set<string>>(() => {
  const out = new Set<string>()
  for (const item of marketCatalog.value?.connectors ?? []) {
    if ((item.avatarUrl ?? '').trim()) out.add(item.slug)
  }
  return out
})

/** 当前连接器正在进行的同步动作（防重复点击）。 */
const busy = reactive<Record<string, string>>({})
/** CLI 连接器的最近一次状态查询结果。 */
const cliStatuses = reactive<Record<string, ConnectorCliStatusView>>({})
/** OAuth 授权等待中（后台等回调）。 */
const oauthWaiting = reactive<Record<string, boolean>>({})
/** CLI 后台任务进行中：install / auth。 */
const cliRunning = reactive<Record<string, 'install' | 'auth' | ''>>({})
/** CLI 授权链接：每个 URL 只自动打开一次。 */
const openedAuthUrl = reactive<Record<string, string>>({})
/** 用户主动发起登录的连接器：只有这些才允许自动打开浏览器。 */
const autoOpenAuth = new Set<string>()
/** 用户主动发起「连接」的 CLI 连接器：安装 / 登录完成后自动继续下一步并启用。 */
const cliAutoConnect = new Set<string>()

const timers = new Map<string, ReturnType<typeof setTimeout>>()
const pollGen = new Map<string, number>()

function nextGen(key: string): number {
  const g = (pollGen.get(key) ?? 0) + 1
  pollGen.set(key, g)
  return g
}

function cancelPoll(key: string) {
  const timer = timers.get(key)
  if (timer) {
    clearTimeout(timer)
    timers.delete(key)
  }
  nextGen(key)
}

function cancelAllPolls() {
  for (const timer of timers.values()) clearTimeout(timer)
  timers.clear()
  for (const key of Object.keys(pollGen)) nextGen(key)
}

function schedule(key: string, gen: number, fn: () => void | Promise<void>) {
  const timer = setTimeout(() => {
    timers.delete(key)
    if (pollGen.get(key) === gen) void fn()
  }, POLL_INTERVAL_MS)
  timers.set(key, timer)
}

onUnmounted(() => {
  cancelAllPolls()
  loadMoreObserver?.disconnect()
  loadMoreObserver = null
})

const KIND_LABEL = computed<Record<string, string>>(() => ({
  'mcp-oauth': 'MCP OAuth',
  'mcp-token': t('settings.connectors.kindMcpToken'),
  'mcp-server-side': t('settings.connectors.kindMcpServerSide'),
  'mcp-stdio-cli': t('settings.connectors.kindMcpStdioCli'),
  'cli-only': t('settings.connectors.kindCliOnly'),
  'builtin-admin': t('settings.connectors.kindBuiltinAdmin')
}))

const AUTH_MODE_LABEL = computed<Record<string, string>>(() => ({
  oauth: t('settings.connectors.authModeOAuth'),
  token: t('settings.connectors.authModeToken'),
  'server-side': t('settings.connectors.authModeServerSide'),
  cli: t('settings.connectors.authModeCli'),
  platform: t('settings.connectors.authModePlatform')
}))

function isCli(c: ConnectorView): boolean {
  return c.authMode === 'cli'
}

/** 仅存在于市场、尚未安装的连接器（kind 标记为 market）。 */
function isMarketOnly(c: ConnectorView): boolean {
  return c.kind === 'market'
}

function isOAuth(c: ConnectorView): boolean {
  // server-side 的 HTTP MCP 连接器（qcc-company / fbs-connector）同样走 OAuth 授权流程。
  return c.authMode === 'oauth' || c.kind === 'mcp-server-side'
}

/** token-schema 连接器：填写静态凭证后直接启用，不走 OAuth。 */
function isToken(c: ConnectorView): boolean {
  return c.authMode === 'token' || c.kind === 'mcp-token'
}

/** 已连接 = 已启用且凭据 / CLI 登录态就绪。 */
function isConnected(c: ConnectorView): boolean {
  if (isCli(c)) return c.enabled && cliStatuses[c.connectorId]?.status === 'connected'
  if (isOAuth(c)) return c.enabled && (c.status === 'authorized' || c.status === 'enabled')
  return c.enabled && (c.status === 'enabled' || c.status === 'authorized')
}

/** 已授权 / 已绑定：有 OAuth token 或 CLI 登录态；禁用后仍保留，解绑才清除。 */
function hasCredential(c: ConnectorView): boolean {
  if (isCli(c)) return cliStatuses[c.connectorId]?.status === 'connected'
  if (isToken(c)) return c.status === 'authorized' || (c.tokenConfigured?.length ?? 0) > 0
  if (isOAuth(c)) return c.status === 'authorized'
  return false
}

/** 连接进行中（授权等待 / CLI 安装登录 / 启用请求）。 */
function isConnecting(c: ConnectorView): boolean {
  if (isToken(c)) return busy[c.connectorId] === 'token'
  if (isCli(c)) {
    return (
      !!cliRunning[c.connectorId] ||
      busy[c.connectorId] === 'connect' ||
      busy[c.connectorId] === 'install' ||
      busy[c.connectorId] === 'auth'
    )
  }
  if (isOAuth(c)) return !!oauthWaiting[c.connectorId] || busy[c.connectorId] === 'connect'
  return busy[c.connectorId] === 'connect'
}

/** 进行中时按实际阶段显示：安装 CLI / 登录 / 通用连接中。 */
function connectingLabel(c: ConnectorView): string {
  if (isCli(c)) {
    const phase = cliRunning[c.connectorId] || busy[c.connectorId]
    if (phase === 'install') return t('settings.connectors.cliInstalling')
    if (phase === 'auth') return t('settings.connectors.cliAuthing')
  }
  return t('settings.connectors.connecting')
}

function detailStatusLabel(c: ConnectorView): string {
  if (isConnecting(c)) return connectingLabel(c)
  if (isConnected(c)) return t('settings.connectors.statusConnected')
  if (hasCredential(c)) return t('settings.connectors.statusDisabled')
  return t('settings.connectors.statusNotConnected')
}

function detailStatusClass(c: ConnectorView): string {
  if (isConnecting(c)) return 'text-warning'
  if (isConnected(c)) return 'text-foreground'
  if (hasCredential(c)) return 'text-warning'
  return 'text-muted'
}

function detailStatusTone(c: ConnectorView): 'success' | 'warning' | 'idle' {
  if (isConnecting(c)) return 'warning'
  if (isConnected(c)) return 'success'
  if (hasCredential(c)) return 'warning'
  return 'idle'
}

function errText(e: unknown): string {
  return e instanceof Error ? e.message : String(e)
}

function replaceConnector(updated: ConnectorView) {
  const idx = connectors.value.findIndex(c => c.connectorId === updated.connectorId)
  if (idx >= 0) connectors.value[idx] = updated
  else connectors.value.push(updated)
}

/** 重置 token 表单：已保存字段留空表示保持不变，未保存字段预填包内 defaultValue。 */
function resetTokenForm(c: ConnectorView | null) {
  for (const key of Object.keys(tokenValues)) delete tokenValues[key]
  tokenError.value = ''
  const configured = new Set(c?.tokenConfigured ?? [])
  for (const f of c?.tokenSchema?.fields ?? []) {
    const key = f.key.trim()
    if (!key) continue
    tokenValues[key] = configured.has(key) ? '' : (f.defaultValue ?? '')
  }
}

function onTokenFieldUpdate(key: string, value: string) {
  tokenValues[key] = value
}

async function saveConnectorTokenById(c: ConnectorView): Promise<boolean> {
  if (tokenSaving.value) return false
  const payload: Record<string, string> = {}
  for (const f of c.tokenSchema?.fields ?? []) {
    const key = f.key.trim()
    if (!key) continue
    const value = (tokenValues[key] ?? '').trim()
    if (value) payload[key] = value
  }
  tokenSaving.value = true
  tokenError.value = ''
  message.value = ''
  error.value = ''
  busy[c.connectorId] = 'token'
  try {
    const updated = await saveConnectorToken(c.connectorId, payload)
    replaceConnector(updated)
    if (detailId.value === updated.connectorId) detailView.value = updated
    resetTokenForm(updated)
    message.value = t('settings.connectors.tokenSaved', { name: updated.name })
    return true
  } catch (e) {
    tokenError.value = t('settings.connectors.tokenSaveFailed', { error: errText(e) })
    return false
  } finally {
    tokenSaving.value = false
    delete busy[c.connectorId]
  }
}

async function reloadConnectors() {
  try {
    connectors.value = await listConnectors()
  } catch {
    /* 轮询期间的瞬时失败忽略，下次再试 */
  }
}

/** 只为已启用的 CLI 连接器拉取状态：未启用的一定是「未连接」，详情/点击连接时再按需查询。 */
function fetchEnabledCliStatuses(list: ConnectorView[], options: { onlyMissing?: boolean } = {}) {
  for (const c of list) {
    if (!isCli(c) || !c.enabled) continue
    if (options.onlyMissing && cliStatuses[c.connectorId]) continue
    void fetchCliStatus(c.connectorId, true)
  }
}

/** 只刷新本地连接器；默认先重扫包目录，再拉取列表。 */
async function refreshLocal(options: { rescanFirst?: boolean } = {}) {
  const { rescanFirst = true } = options
  loading.value = true
  error.value = ''
  try {
    if (rescanFirst) {
      try {
        // 先重扫包目录：运行期间新导入的连接器包需要重扫后才会进入缓存。
        await rescanConnectors()
      } catch (e) {
        // 重扫失败不阻断列表刷新，仍尝试拉取当前缓存列表并保留错误提示。
        error.value = t('settings.connectors.rescanFailed', { error: errText(e) })
      }
    }
    connectors.value = await listConnectors()
    fetchEnabledCliStatuses(connectors.value)
  } catch (e) {
    connectors.value = []
    error.value = t('settings.connectors.loadFailed', { error: errText(e) })
  } finally {
    loading.value = false
  }
}

/** 首屏先用缓存列表；包目录重扫放到后台，避免打开设置页时被全量扫描阻塞。 */
async function rescanLocalInBackground() {
  try {
    const count = await rescanConnectors()
    if (count === connectors.value.length) return
    await reloadConnectors()
    fetchEnabledCliStatuses(connectors.value, { onlyMissing: true })
  } catch (e) {
    error.value = t('settings.connectors.rescanFailed', { error: errText(e) })
  }
}

/** 桌面端解析市场头像：核心层带 Bearer 拉取并缓存，返回本地路径；失败 / 404 不记负缓存。 */
async function resolveMarketAvatar(slug: string) {
  if (!isDesktop || !marketAvatarSlugs.value.has(slug) || marketAvatars.value[slug]) return
  if (marketAvatarPending.has(slug)) return
  marketAvatarPending.add(slug)
  try {
    const path = await connectorMarketAvatarPath(slug)
    if (path) marketAvatars.value = { ...marketAvatars.value, [slug]: path }
  } catch {
    // 失败回退首字占位；下次刷新目录再试。
  } finally {
    marketAvatarPending.delete(slug)
  }
}

/** 卡片 / 详情 / 授权弹窗的头像地址：市场未安装项用市场头像，本地项沿用 connectorAvatarSrc。 */
function connectorAvatarFor(c: ConnectorView): string | null {
  if (isMarketOnly(c)) {
    if (!marketAvatarSlugs.value.has(c.connectorId)) return null
    return connectorMarketAvatarSrc(c.connectorId, c.avatar)
  }
  return connectorAvatarSrc(c.connectorId, c.avatar)
}

/** 拉取连接器市场目录；失败只记录市场错误，不影响本地列表。 */
async function loadMarketCatalog() {
  // standalone 没有控制面：不请求市场目录，也不展示市场入口。
  if (isStandalone.value) {
    marketCatalog.value = null
    marketError.value = ''
    marketLoading.value = false
    return
  }
  marketLoading.value = true
  marketError.value = ''
  try {
    marketCatalog.value = await listConnectorMarket()
    // 目录可能换了版本；清掉旧的本地头像映射，按新 avatarUrl 重新解析（核心层有磁盘缓存）。
    marketAvatars.value = {}
  } catch (e) {
    marketError.value = t('settings.connectors.marketLoadFailed', { error: errText(e) })
  } finally {
    marketLoading.value = false
  }
}

/** 打开连接器设置页时并行拉取本地连接器与市场目录；重扫包目录在首屏之后后台执行。 */
async function refresh() {
  const local = refreshLocal({ rescanFirst: false })
  const market = loadMarketCatalog()
  void local.then(() => rescanLocalInBackground())
  await Promise.all([local, market])
}

onMounted(() => {
  void refresh()
})

function applyCliStatus(id: string, st: ConnectorCliStatusView) {
  cliStatuses[id] = st
  if (st.authUrl && openedAuthUrl[id] !== st.authUrl) {
    openedAuthUrl[id] = st.authUrl
    // 仅在用户主动点击登录后的流程中自动打开浏览器；
    // 进入面板、刷新或恢复后台已有登录时不自动跳转。
    if (autoOpenAuth.has(id)) {
      autoOpenAuth.delete(id)
      void openExternalUrl(st.authUrl).catch(() => {
        /* 自动打开失败时仍可点击面板里的链接手动打开 */
      })
    }
  }
}

async function fetchCliStatus(id: string, silent = false) {
  if (!silent) {
    busy[id] = 'status'
    error.value = ''
  }
  try {
    const st = await connectorCliStatus(id)
    applyCliStatus(id, st)
    // 页面刷新后若后台仍在登录 / 安装，恢复轮询与取消入口。
    if (st.authState === 'running' && !cliRunning[id]) {
      cliRunning[id] = 'auth'
      startCliPoll(id, 'auth')
    } else if (st.installState === 'running' && !cliRunning[id]) {
      cliRunning[id] = 'install'
      startCliPoll(id, 'install')
    }
  } catch (e) {
    if (!silent) error.value = t('settings.connectors.cliStatusFailed', { error: errText(e) })
  } finally {
    if (!silent) delete busy[id]
  }
}

function cliInstalled(c: ConnectorView): boolean {
  const st = cliStatuses[c.connectorId]
  if (!st) return false
  return st.installed === true || st.versionOk === true
}

function openCliAuthUrl(id: string) {
  const url = cliStatuses[id]?.authUrl
  if (url) void openExternalUrl(url)
}

/** 启用连接器（连接动作的最后一步）：成功后刷新为「已连接」。 */
async function enableConnectorById(id: string) {
  busy[id] = 'connect'
  message.value = ''
  error.value = ''
  try {
    const updated = await enableConnector(id)
    replaceConnector(updated)
    message.value = t('settings.connectors.connectSuccess', { name: updated.name })
  } catch (e) {
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[id]
  }
}

/** 断开连接：关闭连接器并刷新视图（保留已有凭据，下次连接无需重新授权）。 */
async function disconnectConnector(c: ConnectorView) {
  if (busy[c.connectorId]) return
  busy[c.connectorId] = 'disconnect'
  message.value = ''
  error.value = ''
  cancelPoll(c.connectorId)
  oauthWaiting[c.connectorId] = false
  cliAutoConnect.delete(c.connectorId)
  try {
    const updated = await disableConnector(c.connectorId)
    replaceConnector(updated)
    if (isCli(c)) await fetchCliStatus(c.connectorId, true)
  } catch (e) {
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[c.connectorId]
  }
}

/** 解绑：撤销授权并清除本地凭据（详情弹窗里的操作）。 */
async function unbindConnectorById(c: ConnectorView) {
  if (busy[c.connectorId]) return
  const ok = window.confirm(t('settings.connectors.unbindConfirm', { name: c.name }))
  if (!ok) return
  busy[c.connectorId] = 'unbind'
  message.value = ''
  error.value = ''
  cancelPoll(c.connectorId)
  oauthWaiting[c.connectorId] = false
  cliAutoConnect.delete(c.connectorId)
  try {
    const updated = isToken(c)
      ? await clearConnectorToken(c.connectorId)
      : await unbindConnector(c.connectorId)
    replaceConnector(updated)
    if (detailId.value === updated.connectorId) detailView.value = updated
    if (isToken(c)) resetTokenForm(updated)
    if (isCli(c)) await fetchCliStatus(c.connectorId, true)
    message.value = t('settings.connectors.unbindSuccess', { name: c.name })
  } catch (e) {
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[c.connectorId]
  }
}

/** 卡片 / 详情共用的唯一入口：按连接器类型走对应的连接流程。 */
async function connectConnector(c: ConnectorView) {
  if (busy[c.connectorId] || isConnecting(c)) return
  if (isMarketOnly(c)) {
    await installAndConnect(c)
    return
  }
  if (isCli(c)) {
    await connectCli(c)
    return
  }
  if (isToken(c)) {
    openDetail(c)
    return
  }
  if (isOAuth(c)) {
    await connectOAuth(c)
    return
  }
  await enableConnectorById(c.connectorId)
}

/** 市场连接器没有独立下载：点击「连接」先安装到本地，再继续原有连接流程。 */
async function installAndConnect(c: ConnectorView) {
  const id = c.connectorId
  if (busy[id] || isConnecting(c)) return
  busy[id] = 'connect'
  message.value = ''
  error.value = ''
  try {
    const installed = await installConnectorFromMarket(id)
    replaceConnector(installed)
    markMarketInstalled(id)
    // 安装后已自动启用（default_on）：直接提示连接成功。
    if (installed.enabled) {
      message.value = t('settings.connectors.connectSuccess', { name: installed.name || c.name })
      return
    }
    delete busy[id]
    await connectConnector(installed)
  } catch (e) {
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[id]
  }
}

function markMarketInstalled(slug: string) {
  const item = marketCatalog.value?.connectors.find(i => i.slug === slug)
  if (item) item.installed = true
}

/** 进行中的连接动作可取消：OAuth 停止等待，CLI 取消安装 / 登录。 */
function cancelConnect(c: ConnectorView) {
  const id = c.connectorId
  if (isToken(c)) return
  if (isCli(c)) {
    if (cliRunning[id] === 'install') void cancelCliInstall(c)
    else if (cliRunning[id] === 'auth') void cancelCliAuth(c)
    return
  }
  if (isOAuth(c)) cancelOAuthWait(id)
}

// ---- OAuth ----

async function connectOAuth(c: ConnectorView) {
  const id = c.connectorId
  if (busy[id] || oauthWaiting[id]) return
  message.value = ''
  error.value = ''
  // 已有 token（已授权但未启用）：直接启用，无需重新授权。
  if (c.status === 'authorized' || c.status === 'enabled') {
    await enableConnectorById(id)
    return
  }
  busy[id] = 'connect'
  try {
    const start = await authorizeConnector(id)
    if (start.noAuth) {
      await reloadConnectors()
      message.value = t('settings.connectors.connectSuccess', { name: c.name })
      return
    }
    await openExternalUrl(start.authorizeUrl)
    oauthWaiting[id] = true
    message.value = t('settings.connectors.oauthStarted', { name: c.name })
    startOAuthPoll(id)
  } catch (e) {
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[id]
  }
}

function cancelOAuthWait(id: string) {
  cancelPoll(id)
  oauthWaiting[id] = false
}

function startOAuthPoll(id: string) {
  cancelPoll(id)
  const gen = nextGen(id)
  const deadline = Date.now() + OAUTH_WAIT_MS
  const tick = async () => {
    try {
      const list = await listConnectors()
      if (pollGen.get(id) !== gen) return
      connectors.value = list
      const cur = list.find(c => c.connectorId === id)
      if (cur && (cur.status === 'authorized' || cur.status === 'enabled')) {
        oauthWaiting[id] = false
        // 授权成功后后端会启用；未启用时在前端补一次启用，保证「连接」一步到位。
        if (cur.enabled) {
          message.value = t('settings.connectors.connectSuccess', { name: cur.name })
        } else {
          await enableConnectorById(id)
        }
        return
      }
    } catch {
      /* 轮询期间瞬时失败忽略 */
    }
    if (pollGen.get(id) !== gen) return
    if (Date.now() >= deadline) {
      oauthWaiting[id] = false
      error.value = t('settings.connectors.oauthTimeout')
      return
    }
    schedule(id, gen, tick)
  }
  schedule(id, gen, tick)
}

// ---- CLI ----

/** CLI 连接：未安装 → 安装；未登录 → 登录；已登录 → 启用（由 cliAutoConnect 串联）。 */
async function connectCli(c: ConnectorView) {
  const id = c.connectorId
  message.value = ''
  error.value = ''
  cliAutoConnect.add(id)
  busy[id] = 'connect'
  try {
    await fetchCliStatus(id, true)
    const st = cliStatuses[id]
    if (cliRunning[id]) return // 后端已有进行中的安装 / 登录，轮询已恢复
    delete busy[id]
    if (!st) {
      cliAutoConnect.delete(id)
      return
    }
    if (st.status === 'connected') {
      cliAutoConnect.delete(id)
      await enableConnectorById(id)
      return
    }
    if (st.installed === true || st.versionOk === true) {
      await runCliAuth(c)
    } else {
      await runCliInstall(c)
    }
  } catch (e) {
    cliAutoConnect.delete(id)
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[id]
  }
}

async function runCliInstall(c: ConnectorView) {
  if (busy[c.connectorId] || cliRunning[c.connectorId]) return
  busy[c.connectorId] = 'install'
  message.value = ''
  error.value = ''
  try {
    await connectorCliInstall(c.connectorId)
    cliRunning[c.connectorId] = 'install'
    message.value = t('settings.connectors.cliInstallStarted', { name: c.name })
    startCliPoll(c.connectorId, 'install')
  } catch (e) {
    cliAutoConnect.delete(c.connectorId)
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[c.connectorId]
  }
}

async function runCliAuth(c: ConnectorView) {
  if (busy[c.connectorId] || cliRunning[c.connectorId]) return
  busy[c.connectorId] = 'auth'
  message.value = ''
  error.value = ''
  openedAuthUrl[c.connectorId] = ''
  try {
    await connectorCliAuth(c.connectorId)
    autoOpenAuth.add(c.connectorId)
    cliRunning[c.connectorId] = 'auth'
    authModalId.value = c.connectorId
    message.value = t('settings.connectors.cliAuthStarted')
    startCliPoll(c.connectorId, 'auth')
  } catch (e) {
    cliAutoConnect.delete(c.connectorId)
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[c.connectorId]
  }
}

async function cancelCliAuth(c: ConnectorView) {
  if (busy[c.connectorId]) return
  busy[c.connectorId] = 'cancel'
  message.value = ''
  error.value = ''
  autoOpenAuth.delete(c.connectorId)
  cliAutoConnect.delete(c.connectorId)
  try {
    await connectorCliAuthCancel(c.connectorId)
    message.value = t('settings.connectors.cliCancelling')
  } catch (e) {
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[c.connectorId]
  }
}

async function cancelCliInstall(c: ConnectorView) {
  if (busy[c.connectorId]) return
  busy[c.connectorId] = 'cancel'
  message.value = ''
  error.value = ''
  cliAutoConnect.delete(c.connectorId)
  try {
    await connectorCliInstallCancel(c.connectorId)
    message.value = t('settings.connectors.cliCancelling')
  } catch (e) {
    error.value = t('settings.connectors.actionFailed', { error: errText(e) })
  } finally {
    delete busy[c.connectorId]
  }
}

function startCliPoll(id: string, mode: 'install' | 'auth') {
  cancelPoll(id)
  const gen = nextGen(id)
  const deadline = Date.now() + CLI_WAIT_MS
  const tick = async () => {
    try {
      const st = await connectorCliStatus(id)
      if (pollGen.get(id) !== gen) return
      applyCliStatus(id, st)
      if (mode === 'auth') {
        if (st.authState === 'succeeded' || st.status === 'connected') {
          autoOpenAuth.delete(id)
          cliRunning[id] = ''
          authModalId.value = ''
          message.value = t('settings.connectors.cliAuthDone')
          await reloadConnectors()
          // 用户主动连接的串联流程：登录成功后自动启用。
          if (cliAutoConnect.has(id)) {
            cliAutoConnect.delete(id)
            await enableConnectorById(id)
          }
          return
        }
        if (st.authState === 'failed') {
          autoOpenAuth.delete(id)
          cliAutoConnect.delete(id)
          cliRunning[id] = ''
          error.value = t('settings.connectors.cliAuthFailed', {
            detail: st.authError || t('settings.connectors.cliStatusUnknown')
          })
          return
        }
        if (st.authState === 'cancelled') {
          autoOpenAuth.delete(id)
          cliAutoConnect.delete(id)
          cliRunning[id] = ''
          authModalId.value = ''
          message.value = t('settings.connectors.cliAuthCancelled')
          return
        }
      } else {
        const done =
          st.installState === 'succeeded' || st.versionOk === true || st.installed === true
        if (done) {
          cliRunning[id] = ''
          message.value = t('settings.connectors.cliInstallDone')
          await reloadConnectors()
          // 用户主动连接的串联流程：安装完成后自动进入登录。
          if (cliAutoConnect.has(id)) {
            const cur = connectors.value.find(c => c.connectorId === id)
            if (cur) await runCliAuth(cur)
            else cliAutoConnect.delete(id)
          }
          return
        }
        if (st.installState === 'failed') {
          cliAutoConnect.delete(id)
          cliRunning[id] = ''
          error.value = t('settings.connectors.cliInstallFailed', {
            detail: st.installError || t('settings.connectors.cliStatusUnknown')
          })
          return
        }
        if (st.installState === 'cancelled') {
          cliAutoConnect.delete(id)
          cliRunning[id] = ''
          message.value = t('settings.connectors.cliInstallCancelled')
          return
        }
      }
    } catch {
      /* 轮询期间瞬时失败忽略 */
    }
    if (pollGen.get(id) !== gen) return
    if (Date.now() >= deadline) {
      cliAutoConnect.delete(id)
      cliRunning[id] = ''
      error.value = t('settings.connectors.cliPollTimeout')
      return
    }
    schedule(id, gen, tick)
  }
  // 立即查询一次，尽快拿到授权链接 / 输出。
  void tick()
}

function cliStatusText(c: ConnectorView): string {
  const st = cliStatuses[c.connectorId]
  if (cliRunning[c.connectorId] === 'install' || busy[c.connectorId] === 'install') {
    return t('settings.connectors.cliInstallingHint')
  }
  if (cliRunning[c.connectorId] === 'auth' || busy[c.connectorId] === 'auth') {
    return t('settings.connectors.cliAuthing')
  }
  if (!st) return t('settings.connectors.cliStatusUnknown')
  if (st.versionOk === false) return t('settings.connectors.cliVersionOutdated')
  if (st.status === 'connected') return t('settings.connectors.cliStatusConnected')
  if (st.status === 'disconnected') {
    return cliInstalled(c)
      ? t('settings.connectors.cliHintNotLoggedIn')
      : t('settings.connectors.cliHintDisconnected')
  }
  return t('settings.connectors.cliStatusUnknown')
}

function cliStatusClass(c: ConnectorView): string {
  const st = cliStatuses[c.connectorId]
  if (!st) return 'text-muted'
  if (st.versionOk === false) return 'text-amber-600'
  if (st.status === 'connected') return 'text-emerald-600'
  if (st.status === 'disconnected') return 'text-amber-600'
  return 'text-muted'
}

/** 已连接且版本正常时，状态徽标已表达「已连接」，不再重复展示 CLI 状态行。 */
function showCliStatus(c: ConnectorView): boolean {
  if (!isCli(c)) return false
  if (isConnected(c) && cliStatuses[c.connectorId]?.versionOk !== false) return false
  return true
}

// ---- 自定义连接器（本地包导入） ----

function openCustomModal() {
  customModalOpen.value = true
  customTokenConnector.value = null
  localPath.value = ''
  localError.value = ''
  localImporting.value = false
}

function closeCustomModal() {
  if (localImporting.value || tokenSaving.value) return
  customModalOpen.value = false
  customTokenConnector.value = null
  resetTokenForm(null)
}

async function pickLocalDir() {
  if (localImporting.value) return
  localError.value = ''
  try {
    const { open } = await import('@tauri-apps/plugin-dialog')
    const selected = await open({
      directory: true,
      title: t('settings.connectors.pickDirTitle')
    })
    if (typeof selected === 'string' && selected) localPath.value = selected
  } catch (e) {
    localError.value = t('settings.connectors.pickDirFailed', { error: errText(e) })
  }
}

async function submitLocalImport() {
  const path = localPath.value.trim()
  if (!path || localImporting.value) return
  localImporting.value = true
  localError.value = ''
  message.value = ''
  error.value = ''
  try {
    const imported = await importConnectorLocal(path)
    // 本地导入只刷新本地列表，不重新拉取市场目录。
    await refreshLocal()
    // token 连接器导入后原地展示凭证表单，不跳去详情/设置弹窗。
    if (isToken(imported) && (imported.tokenSchema?.fields?.length ?? 0) > 0) {
      customTokenConnector.value = imported
      resetTokenForm(imported)
      return
    }
    customModalOpen.value = false
    message.value = t('settings.connectors.localImportDone', {
      name: imported.name || path
    })
  } catch (e) {
    localError.value = t('settings.connectors.localImportFailed', { error: errText(e) })
  } finally {
    localImporting.value = false
  }
}

async function saveCustomToken() {
  if (!customTokenConnector.value) return
  const ok = await saveConnectorTokenById(customTokenConnector.value)
  if (!ok) return
  customModalOpen.value = false
  customTokenConnector.value = null
}

// ---- 卡片 / 弹窗视图 ----

/** 主列表 = 本地已安装连接器 + 市场未安装连接器（market-only 以 slug 作为 connectorId）。 */
const allConnectors = computed<ConnectorView[]>(() => {
  const localIds = new Set(connectors.value.map(c => c.connectorId))
  const marketOnly = (marketCatalog.value?.connectors ?? [])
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
      // 市场头像：桌面端用已解析的本地缓存路径；Web 端由 connectorMarketAvatarSrc 走本地路由。
      avatar: marketAvatarSlugs.value.has(item.slug)
        ? marketAvatars.value[item.slug] ?? null
        : null
    }))
  return [...connectors.value, ...marketOnly]
})

const statusTabs = computed(() => [
  { id: 'all', label: t('settings.connectors.tabAll'), count: allConnectors.value.length },
  { id: 'connected', label: t('settings.connectors.tabConnected'), count: allConnectors.value.filter(c => isConnected(c)).length },
  { id: 'disconnected', label: t('settings.connectors.tabDisconnected'), count: allConnectors.value.filter(c => !isConnected(c)).length }
])

const filteredConnectors = computed(() => {
  const keyword = q.value.trim().toLowerCase()
  return allConnectors.value.filter(c => {
    if (statusFilter.value === 'connected' && !isConnected(c)) return false
    if (statusFilter.value === 'disconnected' && isConnected(c)) return false
    if (!keyword) return true
    return `${c.name} ${c.description} ${c.connectorId}`.toLowerCase().includes(keyword)
  })
})

/** 实际渲染的卡片：首屏 20 个，避免一次挂载几百张卡片。 */
const displayedConnectors = computed(() => filteredConnectors.value.slice(0, visibleCount.value))
const hasMoreConnectors = computed(() => visibleCount.value < filteredConnectors.value.length)

// 只为当前已渲染的市场卡片解析头像（首屏 20 个；滚动加载更多时再按需拉取）。
watch(
  displayedConnectors,
  items => {
    for (const c of items) {
      if (isMarketOnly(c)) void resolveMarketAvatar(c.connectorId)
    }
  },
  { immediate: true }
)

function loadMoreConnectors() {
  if (!hasMoreConnectors.value) return
  visibleCount.value += PAGE_SIZE
}

// 搜索或切换分类后回到首屏 20 个。
watch([q, statusFilter], () => {
  visibleCount.value = PAGE_SIZE
})

function observeLoadMoreSentinel(el: HTMLElement | null) {
  loadMoreObserver?.disconnect()
  loadMoreObserver = null
  if (!el || typeof IntersectionObserver === 'undefined') return
  loadMoreObserver = new IntersectionObserver(
    entries => {
      if (entries.some(e => e.isIntersecting)) loadMoreConnectors()
    },
    { rootMargin: '200px' }
  )
  loadMoreObserver.observe(el)
}

watch(loadMoreSentinel, observeLoadMoreSentinel)

const detailConnector = computed(() => {
  const base = allConnectors.value.find(c => c.connectorId === detailId.value) ?? null
  if (!base) return null
  if (isMarketOnly(base)) return base
  const loaded = detailView.value
  if (loaded && loaded.connectorId === base.connectorId) {
    return { ...base, skills: loaded.skills, tools: loaded.tools }
  }
  return base
})

const authConnector = computed(
  () => connectors.value.find(c => c.connectorId === authModalId.value) ?? null
)

const showAddCard = computed(() => statusFilter.value === 'all' && !q.value.trim())

function connectorTypeLabel(c: ConnectorView): string {
  if (c.kind === 'builtin-admin') return t('settings.connectors.typeBuiltin')
  return c.kind === 'cli-only'
    ? t('settings.connectors.typeCli')
    : t('settings.connectors.typeMcp')
}

function statusDotClass(c: ConnectorView): string {
  if (isConnected(c)) return 'bg-success'
  if (isConnecting(c)) return 'bg-warning'
  if (hasCredential(c)) return 'bg-warning'
  return 'bg-muted'
}

type CardActionKey = 'connect' | 'connecting' | 'disable' | 'enable'

function cardActionKey(c: ConnectorView): CardActionKey {
  if (isConnecting(c)) return 'connecting'
  if (isConnected(c)) return 'disable'
  if (hasCredential(c)) return 'enable'
  return 'connect'
}

function cardActionLabel(c: ConnectorView): string {
  switch (cardActionKey(c)) {
    case 'connecting':
      return connectingLabel(c)
    case 'disable':
      return t('settings.connectors.disable')
    case 'enable':
      return t('settings.connectors.enable')
    default:
      return t('settings.connectors.connect')
  }
}

function cardActionClass(_c: ConnectorView): string {
  return 'border-border bg-card text-foreground hover:bg-hover cursor-pointer'
}

function onCardAction(c: ConnectorView) {
  switch (cardActionKey(c)) {
    case 'connect':
      void connectConnector(c)
      break
    case 'connecting':
      cancelConnect(c)
      break
    case 'disable':
      void disconnectConnector(c)
      break
    case 'enable':
      void enableConnectorById(c.connectorId)
      break
  }
}

/** 详情里的主操作：未授权时「连接」；启用 / 禁用只在卡片 hover，解绑在详情。 */
function primaryActionLabel(c: ConnectorView): string {
  if (isConnecting(c)) return connectingLabel(c)
  return t('settings.connectors.connect')
}

function onPrimaryAction(c: ConnectorView) {
  if (isConnecting(c)) {
    cancelConnect(c)
    return
  }
  void connectConnector(c)
}

function openDetail(c: ConnectorView) {
  detailId.value = c.connectorId
  detailView.value = null
  resetTokenForm(c)
  // 列表只返回元数据；详情里的技能名 / 工具名按需读取。
  if (!isMarketOnly(c)) {
    const id = c.connectorId
    void getConnector(id)
      .then(full => {
        if (detailId.value === id) detailView.value = full
      })
      .catch(() => {
        /* 详情加载失败时仍展示列表元数据，不阻断弹窗 */
      })
  }
  // CLI 连接器进入详情时静默刷新一次状态，避免展示过期状态。
  if (isCli(c)) void fetchCliStatus(c.connectorId, true)
}

function closeDetail() {
  detailId.value = ''
  detailView.value = null
  resetTokenForm(null)
}

function closeAuthModal() {
  authModalId.value = ''
}
</script>

<template>
  <div class="space-y-5">
    <PanelHeader :title="t('settings.connectors.title')" :subtitle="t('settings.connectors.subtitle')">
      <PanelSearch v-model="q" :placeholder="t('settings.connectors.searchPlaceholder')" />
      <button
        type="button"
        class="inline-flex h-9 shrink-0 items-center gap-1.5 rounded-[10px] border border-accent/20 bg-accent/10 px-3.5 text-[13px] font-medium text-accent hover:bg-accent/15 cursor-pointer transition-colors disabled:opacity-50"
        :disabled="loading"
        :title="t('settings.connectors.customConnector')"
        :aria-label="t('settings.connectors.customConnector')"
        @click="openCustomModal"
      >
        <Plus class="h-4 w-4" aria-hidden="true" />
        {{ t('settings.connectors.customConnector') }}
      </button>
    </PanelHeader>

    <div v-if="message" class="rounded-xl border border-border bg-accent-muted/50 px-3 py-2 text-sm text-foreground">
      {{ message }}
    </div>
    <div v-if="error" class="rounded-xl border border-danger/30 bg-danger/10 px-3 py-2 text-sm text-danger">
      {{ error }}
    </div>

    <PanelTabs v-model="statusFilter" :tabs="statusTabs" />

    <div
      v-if="!isStandalone && marketError"
      class="flex items-center justify-between gap-3 rounded-xl border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
    >
      <span class="min-w-0 truncate">{{ marketError }}</span>
      <button
        type="button"
        class="shrink-0 font-medium underline cursor-pointer"
        @click="loadMarketCatalog"
      >
        {{ t('settings.connectors.marketRetry') }}
      </button>
    </div>
    <div
      v-else-if="!isStandalone && marketLoading && !marketCatalog"
      class="text-xs text-muted"
    >
      {{ t('settings.connectors.marketLoading') }}
    </div>

    <div v-if="loading && !allConnectors.length" class="text-sm text-muted">
      {{ t('settings.connectors.loading') }}
    </div>

    <div
      v-else-if="!allConnectors.length"
      class="rounded-2xl border border-border panel p-5 text-sm text-muted"
    >
      {{ t('settings.connectors.empty') }}
    </div>

    <div v-else class="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
      <div
        v-for="c in displayedConnectors"
        :key="c.connectorId"
        :data-connector-card="c.connectorId"
        role="button"
        tabindex="0"
        class="group flex cursor-pointer flex-col rounded-2xl border border-border bg-card p-[18px] text-left transition-colors hover:bg-hover/40"
        @click="openDetail(c)"
        @keydown.enter.prevent="openDetail(c)"
      >
        <div class="flex items-start justify-between gap-3">
          <div class="flex min-w-0 items-start gap-3">
            <PanelGlyph
              :name="c.name"
              :seed="c.connectorId"
              :src="connectorAvatarFor(c)"
            />
            <div class="min-w-0">
              <div class="flex min-w-0 items-center gap-1.5">
                <span
                  class="h-[7px] w-[7px] shrink-0 rounded-full"
                  :class="statusDotClass(c)"
                  :title="showCliStatus(c) ? cliStatusText(c) : undefined"
                />
                <p class="truncate text-[16px] font-semibold text-foreground">{{ c.name }}</p>
                <span
                  v-if="!isMarketOnly(c)"
                  class="inline-flex h-5 shrink-0 items-center rounded-md bg-accent-muted px-1.5 text-[10.5px] font-semibold text-accent"
                >
                  {{ connectorTypeLabel(c) }}
                </span>
              </div>
              <p class="mt-1 line-clamp-2 min-h-[40px] text-[12.5px] leading-5 text-muted">{{ c.description }}</p>
            </div>
          </div>
          <div class="relative grid shrink-0">
            <span
              v-if="isConnected(c) || hasCredential(c)"
              class="pointer-events-none col-start-1 row-start-1 inline-flex h-7 items-center justify-center rounded-lg border px-3 text-[11.5px] font-semibold transition-opacity group-hover:opacity-0"
              :class="isConnected(c)
                ? 'border-border bg-card text-foreground'
                : 'border-border bg-card text-warning'"
            >
              {{ isConnected(c) ? t('settings.connectors.statusConnected') : t('settings.connectors.statusDisabled') }}
            </span>
            <button
              type="button"
              class="col-start-1 row-start-1 inline-flex h-7 items-center justify-center gap-1.5 rounded-lg border px-3 text-[11.5px] font-semibold transition disabled:opacity-70"
              :class="[
                cardActionClass(c),
                cardActionKey(c) === 'connecting'
                  ? ''
                  : 'pointer-events-none opacity-0 group-hover:pointer-events-auto group-hover:opacity-100 focus-visible:opacity-100'
              ]"
              @click.stop="onCardAction(c)"
            >
              <LoaderCircle
                v-if="cardActionKey(c) === 'connecting'"
                class="h-3 w-3 animate-spin"
                aria-hidden="true"
              />
              {{ cardActionLabel(c) }}
            </button>
          </div>
        </div>
      </div>

      <button
        v-if="showAddCard"
        type="button"
        class="flex min-h-[106px] flex-col items-center justify-center gap-1 rounded-2xl border border-dashed border-border bg-card/60 px-4 py-2 text-center transition-colors hover:bg-hover/40 cursor-pointer"
        :title="t('settings.connectors.customConnector')"
        @click="openCustomModal"
      >
        <span class="mb-1 inline-flex h-9 w-9 items-center justify-center rounded-full border border-border bg-card text-muted">
          <Plus class="h-4 w-4" aria-hidden="true" />
        </span>
        <span class="text-[14px] font-semibold text-foreground">{{ t('settings.connectors.addCustomConnector') }}</span>
        <span class="text-[12px] text-muted">{{ t('settings.connectors.addCustomConnectorHint') }}</span>
      </button>
    </div>

    <div
      v-if="hasMoreConnectors"
      ref="loadMoreSentinel"
      class="flex justify-center"
    >
      <button
        type="button"
        class="rounded-xl border border-border bg-card px-4 py-2 text-[12px] text-muted transition-colors hover:bg-hover hover:text-foreground cursor-pointer"
        @click="loadMoreConnectors"
      >
        {{ t('shell.loadMore') }}
      </button>
    </div>

    <div
      v-if="allConnectors.length && !filteredConnectors.length && statusFilter === 'all' && q.trim()"
      class="py-10 text-center text-sm text-muted"
    >
      {{ t('settings.connectors.noMatch') }}
    </div>

    <!-- 连接器详情弹窗：完整信息与全部操作 -->
    <Teleport to="body">
      <div
        v-if="detailConnector"
        class="pointer-events-auto fixed inset-0 z-[10002] flex items-center justify-center bg-foreground/26 p-4"
        role="presentation"
        @click.self="closeDetail"
      >
        <div
          class="max-h-[88vh] w-[640px] max-w-full overflow-y-auto rounded-2xl border border-border bg-card p-8 shadow-xl"
          role="dialog"
          aria-modal="true"
          :aria-label="t('settings.connectors.detailTitle')"
        >
          <ConnectorDetailSummary
            :connector="detailConnector"
            :src="connectorAvatarFor(detailConnector)"
            :connecting="isConnecting(detailConnector)"
            :status-label="detailStatusLabel(detailConnector)"
            :status-class="detailStatusClass(detailConnector)"
            :status-tone="detailStatusTone(detailConnector)"
            @close="closeDetail"
          />

          <template v-if="isCli(detailConnector)">
            <p
              v-if="showCliStatus(detailConnector)"
              class="mt-3 text-[12px]"
              :class="cliStatusClass(detailConnector)"
            >
              {{ cliStatusText(detailConnector) }}
            </p>
            <div
              v-if="cliStatuses[detailConnector.connectorId]?.authError"
              class="mt-2 rounded-xl border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
            >
              {{ t('settings.connectors.cliAuthFailed', { detail: cliStatuses[detailConnector.connectorId]?.authError }) }}
            </div>
            <div
              v-if="cliStatuses[detailConnector.connectorId]?.installError"
              class="mt-2 rounded-xl border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
            >
              {{ t('settings.connectors.cliInstallFailed', { detail: cliStatuses[detailConnector.connectorId]?.installError }) }}
            </div>
            <pre
              v-if="cliStatuses[detailConnector.connectorId]?.authOutput"
              class="mt-2 max-h-[60vh] overflow-auto rounded-xl border border-border bg-hover px-3 py-2 font-mono text-[9px] leading-[10px] text-foreground whitespace-pre"
            >{{ cliStatuses[detailConnector.connectorId]?.authOutput }}</pre>
            <pre
              v-if="cliStatuses[detailConnector.connectorId]?.installOutput"
              class="mt-2 max-h-40 overflow-auto rounded-xl border border-border bg-hover px-3 py-2 text-[11px] leading-tight text-foreground whitespace-pre"
            >{{ cliStatuses[detailConnector.connectorId]?.installOutput }}</pre>
          </template>

          <ConnectorTokenForm
            v-if="isToken(detailConnector)"
            class="mt-6"
            :connector="detailConnector"
            :show-intro="false"
            :values="tokenValues"
            :saving="tokenSaving"
            :error="tokenError"
            @update-field="onTokenFieldUpdate"
            @save="saveConnectorTokenById(detailConnector)"
            @cancel="closeDetail"
          />

          <div
            v-if="!isToken(detailConnector) || hasCredential(detailConnector)"
            class="mt-5 flex flex-wrap items-center gap-2"
          >
            <button
              v-if="!isToken(detailConnector) && !hasCredential(detailConnector) && (isConnecting(detailConnector) || !isConnected(detailConnector))"
              type="button"
              class="inline-flex h-9 items-center gap-1.5 rounded-lg border px-3.5 text-[13px] font-medium transition-colors cursor-pointer disabled:opacity-50"
              :class="isConnected(detailConnector)
                ? 'border-border bg-card text-foreground hover:bg-hover'
                : 'border-accent/20 bg-accent/10 text-accent hover:bg-accent/15'"
              :disabled="!!busy[detailConnector.connectorId] && !isConnecting(detailConnector)"
              @click="onPrimaryAction(detailConnector)"
            >
              <LoaderCircle
                v-if="isConnecting(detailConnector)"
                class="h-3.5 w-3.5 animate-spin"
                aria-hidden="true"
              />
              {{ primaryActionLabel(detailConnector) }}
            </button>
            <button
              v-if="hasCredential(detailConnector)"
              type="button"
              class="inline-flex h-9 items-center rounded-lg border border-danger/30 px-3.5 text-[13px] font-medium text-danger transition-colors hover:bg-danger/10 cursor-pointer disabled:opacity-50"
              :disabled="!!busy[detailConnector.connectorId]"
              @click="unbindConnectorById(detailConnector)"
            >
              {{ t('settings.connectors.unbind') }}
            </button>
          </div>
        </div>
      </div>
    </Teleport>

    <!-- CLI 设备码授权弹窗 -->
    <Teleport to="body">
      <div
        v-if="authConnector"
        class="pointer-events-auto fixed inset-0 z-[10003] flex items-center justify-center bg-foreground/26 p-4"
        role="presentation"
        @click.self="closeAuthModal"
      >
        <div
          class="max-h-[90vh] w-[680px] max-w-[calc(100vw-32px)] overflow-y-auto rounded-[14px] border border-border bg-card p-6 shadow-xl"
          role="dialog"
          aria-modal="true"
          :aria-label="t('settings.connectors.authTitle', { name: authConnector.name })"
        >
          <div class="flex items-start justify-between gap-3">
            <div class="flex min-w-0 items-center gap-2.5">
              <PanelGlyph
                :name="authConnector.name"
                :seed="authConnector.connectorId"
                size="sm"
                :src="connectorAvatarFor(authConnector)"
              />
              <h3 class="truncate text-[14px] font-semibold text-foreground">
                {{ t('settings.connectors.authTitle', { name: authConnector.name }) }}
              </h3>
            </div>
            <button
              type="button"
              class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-full text-muted hover:bg-hover hover:text-foreground cursor-pointer"
              :aria-label="t('common.close')"
              @click="closeAuthModal"
            >
              <X class="h-4 w-4" aria-hidden="true" />
            </button>
          </div>

          <p class="mt-5 text-center text-[13px] text-muted">
            {{ t('settings.connectors.authScanHint', { name: authConnector.name }) }}
          </p>

          <div class="mx-auto mt-4 w-full max-w-[560px] rounded-xl border border-border bg-white p-3">
            <pre
              v-if="cliStatuses[authConnector.connectorId]?.authOutput"
              class="max-h-[50vh] overflow-auto whitespace-pre font-mono text-[9px] leading-[10px] text-[#1B1B1F]"
            >{{ cliStatuses[authConnector.connectorId]?.authOutput }}</pre>
            <div v-else class="flex h-[160px] items-center justify-center text-center text-[12px] text-muted">
              {{ t('settings.connectors.authNoOutput') }}
            </div>
          </div>

          <div v-if="cliStatuses[authConnector.connectorId]?.authUrl" class="mt-4">
            <p class="mb-1.5 text-center text-[11px] text-muted">{{ t('settings.connectors.cliAuthUrl') }}</p>
            <button
              type="button"
              class="flex h-11 w-full items-center rounded-[10px] border border-border bg-[hsl(var(--code-bg))] px-3 text-left font-mono text-[12px] text-accent cursor-pointer"
              :title="cliStatuses[authConnector.connectorId]?.authUrl ?? ''"
              @click="openCliAuthUrl(authConnector.connectorId)"
            >
              <span class="truncate">{{ cliStatuses[authConnector.connectorId]?.authUrl }}</span>
            </button>
          </div>

          <div
            v-if="cliStatuses[authConnector.connectorId]?.authError"
            class="mt-3 rounded-xl border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
          >
            {{ t('settings.connectors.cliAuthFailed', { detail: cliStatuses[authConnector.connectorId]?.authError }) }}
          </div>

          <div class="mt-4 flex items-center gap-3">
            <button
              type="button"
              class="inline-flex h-[38px] flex-1 items-center justify-center rounded-[10px] border border-border bg-card px-4 text-[13px] font-medium text-foreground hover:bg-hover cursor-pointer transition-colors disabled:opacity-50"
              :disabled="!!busy[authConnector.connectorId]"
              @click="cancelCliAuth(authConnector)"
            >
              {{ t('settings.connectors.cliCancelAuth') }}
            </button>
            <button
              type="button"
              class="inline-flex h-[38px] flex-1 items-center justify-center rounded-[10px] border border-accent/20 bg-accent/10 px-4 text-[13px] font-semibold text-accent hover:bg-accent/15 cursor-pointer transition-colors disabled:opacity-50"
              :disabled="!cliStatuses[authConnector.connectorId]?.authUrl"
              @click="openCliAuthUrl(authConnector.connectorId)"
            >
              {{ t('settings.connectors.authOpenBrowser') }}
            </button>
          </div>

          <p class="mt-4 text-center text-[12px] text-muted">
            {{ t('settings.connectors.authWaiting') }}
          </p>
        </div>
      </div>
    </Teleport>

    <!-- 自定义连接器弹窗：本地包导入（市场连接器已并入主列表） -->
    <Teleport to="body">
      <div
        v-if="customModalOpen"
        class="pointer-events-auto fixed inset-0 z-[10004] flex items-center justify-center bg-foreground/26 p-4"
        role="presentation"
        @click.self="closeCustomModal"
      >
        <div
          class="max-h-[90vh] w-[680px] max-w-[calc(100vw-32px)] overflow-y-auto rounded-[14px] border border-border bg-card p-6 shadow-xl"
          role="dialog"
          aria-modal="true"
          :aria-label="t('settings.connectors.customModalTitle')"
        >
          <div class="flex items-start justify-between gap-3">
            <h3 class="text-[14px] font-semibold text-foreground">
              {{ t('settings.connectors.customModalTitle') }}
            </h3>
            <button
              type="button"
              class="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-full text-muted hover:bg-hover hover:text-foreground cursor-pointer"
              :aria-label="t('common.close')"
              @click="closeCustomModal"
            >
              <X class="h-4 w-4" aria-hidden="true" />
            </button>
          </div>

          <div v-if="customTokenConnector" class="mt-6">
            <ConnectorTokenForm
              :connector="customTokenConnector"
              :values="tokenValues"
              :saving="tokenSaving"
              :error="tokenError"
              @update-field="onTokenFieldUpdate"
              @save="saveCustomToken"
              @cancel="closeCustomModal"
            />
          </div>

          <div v-else class="mt-4 space-y-3">
            <p class="text-[12.5px] text-muted">
              {{ isDesktop ? t('settings.connectors.localHint') : t('settings.connectors.localHintWeb') }}
            </p>

            <div v-if="isDesktop" class="flex items-center gap-2">
              <button
                type="button"
                class="inline-flex h-[36px] shrink-0 items-center justify-center rounded-[10px] border border-border bg-card px-4 text-[13px] font-medium text-foreground hover:bg-hover cursor-pointer transition-colors disabled:opacity-50"
                :disabled="localImporting"
                @click="pickLocalDir"
              >
                {{ t('settings.connectors.pickDir') }}
              </button>
              <span class="min-w-0 flex-1 truncate text-[12px] text-muted" :title="localPath">
                {{ localPath || t('settings.connectors.noDirPicked') }}
              </span>
            </div>
            <input
              v-else
              v-model="localPath"
              type="text"
              class="h-[38px] w-full rounded-[10px] border border-border bg-card px-3 text-[13px] text-foreground outline-none transition-colors focus:border-accent focus:ring-2 focus:ring-accent/15"
              :placeholder="t('settings.connectors.localPathPlaceholder')"
              :disabled="localImporting"
            />

            <div
              v-if="localError"
              class="rounded-xl border border-danger/30 bg-danger/10 px-3 py-2 text-xs text-danger"
            >
              {{ localError }}
            </div>

            <div class="flex items-center justify-end gap-2 pt-1">
              <button
                type="button"
                class="inline-flex h-[38px] items-center justify-center rounded-[10px] border border-border bg-card px-4 text-[13px] font-medium text-foreground hover:bg-hover cursor-pointer transition-colors disabled:opacity-50"
                :disabled="localImporting"
                @click="closeCustomModal"
              >
                {{ t('common.cancel') }}
              </button>
              <button
                type="button"
                class="inline-flex h-[38px] items-center justify-center gap-1.5 rounded-[10px] border border-accent/20 bg-accent/10 px-4 text-[13px] font-semibold text-accent hover:bg-accent/15 cursor-pointer transition-colors disabled:opacity-50"
                :disabled="!localPath.trim() || localImporting"
                @click="submitLocalImport"
              >
                <LoaderCircle v-if="localImporting" class="h-4 w-4 animate-spin" aria-hidden="true" />
                {{ localImporting ? t('settings.connectors.importing') : t('settings.connectors.importLocal') }}
              </button>
            </div>
          </div>
        </div>
      </div>
    </Teleport>
  </div>
</template>
