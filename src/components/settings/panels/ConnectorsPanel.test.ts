// @vitest-environment node
//
// 连接器面板的结构约束：设置页必须挂上 connectors 分区，面板必须同时覆盖
// 列表 / 启停 / OAuth 授权 / CLI 四个动作面，并带轮询与卸载清理。
import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'

const panel = readFileSync(new URL('./ConnectorsPanel.vue', import.meta.url), 'utf8')
const tokenForm = readFileSync(new URL('./ConnectorTokenForm.vue', import.meta.url), 'utf8')
const detailSummary = readFileSync(new URL('./ConnectorDetailSummary.vue', import.meta.url), 'utf8')
const dialog = readFileSync(new URL('../SettingsDialog.vue', import.meta.url), 'utf8')

describe('ConnectorsPanel wiring', () => {
  it('SettingsDialog registers the connectors section and renders the panel', () => {
    expect(dialog).toContain("id: 'connectors'")
    expect(dialog).toContain("settings.sections.connectors")
    expect(dialog).toContain("activeSection === 'connectors'")
    expect(dialog).toContain('<ConnectorsPanel')
  })

  it('covers list, enable/disable, OAuth authorize and CLI actions', () => {
    for (const fn of [
      'listConnectors',
      'getConnector',
      'enableConnector',
      'disableConnector',
      'unbindConnector',
      'authorizeConnector',
      'connectorCliStatus',
      'connectorCliInstall',
      'connectorCliAuth',
      'connectorCliAuthCancel',
      'connectorCliInstallCancel'
    ]) {
      expect(panel, `missing ${fn}`).toContain(fn)
    }
    expect(panel).toContain('openExternalUrl')
  })

  it('polls at ~2s, caps OAuth wait at 180s, and clears timers on unmount', () => {
    expect(panel).toContain('POLL_INTERVAL_MS = 2000')
    expect(panel).toContain('OAUTH_WAIT_MS = 180_000')
    expect(panel).toContain('onUnmounted')
    expect(panel).toContain('cancelAllPolls')
  })

  it('treats server-side connectors as OAuth-connectable', () => {
    expect(panel).toContain("c.authMode === 'oauth' || c.kind === 'mcp-server-side'")
  })

  it('renders the built-in pointer-admin connector labels', () => {
    expect(panel).toContain("'builtin-admin': t('settings.connectors.kindBuiltinAdmin')")
    expect(panel).toContain("platform: t('settings.connectors.authModePlatform')")
    expect(panel).toContain("if (c.kind === 'builtin-admin') return t('settings.connectors.typeBuiltin')")
    const zh = JSON.parse(readFileSync(new URL('../../../locales/zh-CN.json', import.meta.url), 'utf8'))
    const en = JSON.parse(readFileSync(new URL('../../../locales/en.json', import.meta.url), 'utf8'))
    for (const locale of [zh, en]) {
      const connectors = locale.settings.connectors
      expect(connectors.kindBuiltinAdmin).toBeTruthy()
      expect(connectors.authModePlatform).toBeTruthy()
      expect(connectors.typeBuiltin).toBeTruthy()
    }
  })

  it('renders the token-schema credential form and saves via the token API', () => {
    for (const needle of [
      'saveConnectorToken',
      'clearConnectorToken',
      'saveConnectorTokenById',
      'tokenSchema',
      'tokenValues',
      'tokenFieldPlaceholder',
      "c.authMode === 'token' || c.kind === 'mcp-token'"
    ]) {
      expect(panel + tokenForm, `missing ${needle}`).toContain(needle)
    }
    const zh = JSON.parse(readFileSync(new URL('../../../locales/zh-CN.json', import.meta.url), 'utf8'))
    const en = JSON.parse(readFileSync(new URL('../../../locales/en.json', import.meta.url), 'utf8'))
    for (const locale of [zh, en]) {
      const connectors = locale.settings.connectors
      expect(connectors.authModeToken).toBeTruthy()
      expect(connectors.kindMcpToken).toBeTruthy()
      expect(connectors.tokenSaveAndConnect).toBeTruthy()
    }
  })

  it('reuses the token form inside the custom connector modal after importing a token connector', () => {
    expect(panel).not.toContain('bg-[#1677FF]')
    expect(panel).not.toContain('text-[#1677FF]')
    expect(tokenForm).not.toContain('bg-[#1677FF]')
    const importIdx = panel.indexOf('async function submitLocalImport')
    const importBody = panel.slice(importIdx, panel.indexOf('\n}\n', importIdx))
    expect(importBody).toContain('customTokenConnector.value = imported')
    expect(importBody).not.toContain('openDetail(imported)')
    expect(panel).toContain('<ConnectorTokenForm')
    expect(panel).toContain('v-if="customTokenConnector"')
    expect(tokenForm).toContain('bg-accent')
    expect(tokenForm).toContain('text-accent-foreground')
    expect(tokenForm).toContain('w-full')
    expect(tokenForm).toContain('justify-center gap-3 border-t border-border pt-7')
    expect(tokenForm).toContain('w-[88px]')
    expect(tokenForm).toContain('w-[132px]')
    expect(tokenForm).toContain('h-12 w-full rounded-xl')
    expect(tokenForm).toContain('px-4 text-[14px]')
    expect(tokenForm).toContain('showIntro?: boolean')
    expect(panel).toContain(':show-intro="false"')
  })

  it('opens the custom connector modal from the header button and dashed card', () => {
    expect(panel).not.toContain('defineEmits')
    expect(panel).not.toContain("emit('navigate'")
    expect(dialog).not.toContain('@navigate=')
    const customIdx = panel.indexOf("t('settings.connectors.customConnector')")
    expect(customIdx).toBeGreaterThan(-1)
    const buttonStart = panel.lastIndexOf('<button', customIdx)
    const button = panel.slice(buttonStart, panel.indexOf('</button>', buttonStart))
    expect(button).toContain('@click="openCustomModal"')
    expect(button).toContain(':title="t(\'settings.connectors.customConnector\')"')
    expect(button).toContain(':aria-label="t(\'settings.connectors.customConnector\')"')
    expect(button).not.toContain('@click="refresh"')

    const addIdx = panel.indexOf("t('settings.connectors.addCustomConnector')")
    expect(addIdx).toBeGreaterThan(-1)
    const addStart = panel.lastIndexOf('<button', addIdx)
    const addCard = panel.slice(addStart, panel.indexOf('</button>', addStart))
    expect(addCard).toContain('@click="openCustomModal"')
    expect(addCard).not.toContain('@click="refresh"')
  })

  it('implements the custom connector modal as local-package import only', () => {
    for (const fn of [
      'openCustomModal',
      'closeCustomModal',
      'pickLocalDir',
      'submitLocalImport',
      'loadMarketCatalog',
      'listConnectorMarket',
      'installConnectorFromMarket',
      'importConnectorLocal'
    ]) {
      expect(panel, `missing ${fn}`).toContain(fn)
    }
    expect(panel).toContain('role="dialog"')
    expect(panel).toContain('aria-modal="true"')
    expect(panel).toContain('@tauri-apps/plugin-dialog')
    expect(panel).toContain('localImportFailed')
    expect(panel).toContain('marketLoadFailed')
    expect(panel).toContain('max-h-[90vh]')
    // 市场连接器已并入主列表：弹窗里不再有市场 tab / 独立下载按钮。
    for (const removed of [
      'customTab',
      'switchCustomTab',
      'submitMarketInstall',
      'installingSlug',
      'marketInstallLabel',
      'marketDownloadEnable',
      'tabLocalPackage',
      'tabMarket',
      'marketInstalled',
      'marketInstalling'
    ]) {
      expect(panel, `should not contain ${removed}`).not.toContain(removed)
    }
    // 本地导入只刷新本地列表，不重新拉取市场目录。
    const start = panel.indexOf('async function submitLocalImport')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('// ---- 卡片 / 弹窗视图 ----', start))
    expect(body).toContain('await refreshLocal()')
    expect(body).not.toContain('await refresh()')
  })

  it('rescans connector packages before refreshing the local list', () => {
    expect(panel).toContain('rescanConnectors')
    const start = panel.indexOf('async function refreshLocal(')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('async function loadMarketCatalog', start))
    const rescanIdx = body.indexOf('await rescanConnectors()')
    const listIdx = body.indexOf('await listConnectors()')
    expect(rescanIdx, 'refreshLocal 应先调用 rescanConnectors()').toBeGreaterThanOrEqual(0)
    expect(listIdx, '重扫后应继续拉取连接器列表').toBeGreaterThan(rescanIdx)
    expect(panel).toContain('settings.connectors.rescanFailed')
  })

  it('loads local connectors and the market catalog in parallel on mount', () => {
    const start = panel.indexOf('async function refresh()')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('onMounted', start))
    expect(body).toContain('refreshLocal({ rescanFirst: false })')
    expect(body).toContain('loadMarketCatalog()')
    expect(body).toContain('Promise.all([local, market])')
    // 首屏只读缓存；导入/安装/手动刷新才触发重扫。
    expect(body).not.toContain('rescanConnectors()')
    expect(body).not.toContain('rescanLocalInBackground')

    const mount = panel.slice(panel.indexOf('onMounted('), panel.indexOf('function applyCliStatus'))
    expect(mount).toContain('void refresh()')
  })

  it('skips the connector market in standalone and hides its banners', () => {
    const start = panel.indexOf('async function loadMarketCatalog')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('async function refresh()', start))
    const guard = body.indexOf('if (isStandalone.value)')
    const request = body.indexOf('listConnectorMarket()')
    expect(guard).toBeGreaterThanOrEqual(0)
    expect(request).toBeGreaterThan(guard)
    expect(panel).toContain('const isStandalone = computed(() => platformAuth.isStandalone)')
    expect(panel).toContain('!isStandalone && marketError')
    expect(panel).toContain('!isStandalone && marketLoading && !marketCatalog')
  })

  it('only fetches CLI status for enabled connectors on initial load', () => {
    const start = panel.indexOf('function fetchEnabledCliStatuses')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('async function refreshLocal', start))
    expect(body).toContain('if (!isCli(c) || !c.enabled) continue')
    expect(body).toContain('fetchCliStatus(c.connectorId, true)')
    // 未启用的 CLI 连接器在打开详情或点击连接时按需查询，不在首屏批量起进程。
    expect(panel).toContain("if (isCli(c)) void fetchCliStatus(c.connectorId, true)")
  })

  it('removes the header refresh button', () => {
    expect(panel).not.toContain('RefreshCw')
    expect(panel).not.toContain('rescanTitle')
    const headerStart = panel.indexOf('<PanelHeader')
    const header = panel.slice(headerStart, panel.indexOf('</PanelHeader>', headerStart))
    expect(header).not.toContain('@click="refresh"')
    expect(header).toContain('@click="openCustomModal"')
  })

  it('renders connector cards in pages of 20 and loads more on scroll or click', () => {
    expect(panel).toContain('const PAGE_SIZE = 20')
    expect(panel).toContain('v-for="c in displayedConnectors"')
    expect(panel).toContain('filteredConnectors.value.slice(0, visibleCount.value)')
    expect(panel).toContain('visibleCount.value += PAGE_SIZE')
    expect(panel).toContain('watch([q, statusFilter]')
    expect(panel).toContain('ref="loadMoreSentinel"')
    expect(panel).toContain('@click="loadMoreConnectors"')
    expect(panel).toContain('t(\'shell.loadMore\')')
  })

  it('merges not-yet-installed market connectors into the main list', () => {
    const start = panel.indexOf('const allConnectors = computed<ConnectorView[]>')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('const statusTabs', start))
    expect(body).toContain('marketCatalog.value?.connectors')
    expect(body).toContain('item => !item.installed && !localIds.has(item.slug)')
    expect(body).toContain("kind: 'market'")
    expect(body).toContain('[...connectors.value, ...marketOnly]')
    expect(panel).toContain('function isMarketOnly')
    expect(panel).toContain("return c.kind === 'market'")
    expect(panel).toContain('allConnectors.value.filter')
    expect(panel).toContain('allConnectors.value.find')
  })

  it('auto-installs a market connector when the user connects it', () => {
    const connectStart = panel.indexOf('async function connectConnector')
    expect(connectStart).toBeGreaterThanOrEqual(0)
    const connectBody = panel.slice(connectStart, panel.indexOf('async function installAndConnect', connectStart))
    expect(connectBody).toContain('if (isMarketOnly(c))')
    expect(connectBody).toContain('await installAndConnect(c)')

    const installStart = panel.indexOf('async function installAndConnect')
    const installBody = panel.slice(installStart, panel.indexOf('function markMarketInstalled', installStart))
    expect(installBody).toContain('await installConnectorFromMarket(id)')
    expect(installBody).toContain('replaceConnector(installed)')
    expect(installBody).toContain('markMarketInstalled(id)')
    expect(installBody).toContain('if (installed.enabled)')
    expect(installBody).toContain('await connectConnector(installed)')

    // 市场连接器不展示本地连接器类型 / 能力标签。
    expect(panel).toContain('v-if="!isMarketOnly(c)"')
    expect(panel).toContain('<ConnectorDetailSummary')
    expect(detailSummary).toContain('v-if="!isMarketOnly"')
  })

  it('surfaces loading, empty, load failure and version-not-ok states', () => {
    expect(panel).toContain('settings.connectors.loading')
    expect(panel).toContain('settings.connectors.empty')
    expect(panel).toContain('settings.connectors.loadFailed')
    expect(panel).toContain("st.versionOk === false")
  })

  it('shows streaming CLI auth URL/output, cancel and install state', () => {
    expect(panel).toContain('CLI_WAIT_MS = 300_000')
    expect(panel).toContain("st.authState === 'succeeded'")
    expect(panel).toContain("st.authState === 'failed'")
    expect(panel).toContain("st.authState === 'cancelled'")
    expect(panel).toContain("st.installState === 'succeeded'")
    expect(panel).toContain("st.installState === 'failed'")
    expect(panel).toContain('st.authUrl')
    expect(panel).toContain('authOutput')
    expect(panel).toContain('st.authError')
    expect(panel).toContain('installOutput')
    expect(panel).toContain('st.installError')
    expect(panel).toContain('cliInstalled')
    expect(panel).toContain('settings.connectors.cliCancelAuth')
    expect(panel).toContain('settings.connectors.cliAuthUrl')
    expect(panel).toContain('settings.connectors.cliAuthFailed')
    expect(panel).toContain('settings.connectors.cliInstallFailed')
    expect(panel).toContain('openCliAuthUrl')
    expect(panel).toContain('openedAuthUrl')
    // 授权输出用可滚动的 <pre> 展示（ASCII 二维码 / 长输出）。
    expect(panel).toContain('<pre')
    expect(panel).toContain('overflow-auto')
  })

  it('sizes the CLI auth modal and QR area to fit an 85-column ASCII QR', () => {
    // 弹窗宽度 ≥680px，窄屏下收缩并允许纵向滚动。
    expect(panel).toContain('w-[680px] max-w-[calc(100vw-32px)] overflow-y-auto')
    expect(panel).toContain('max-h-[90vh]')
    // 二维码容器 ≥560px，不再把 85 列的 ASCII 二维码裁掉。
    expect(panel).toContain('w-full max-w-[560px]')
    expect(panel).not.toContain('w-[240px]')
    expect(panel).toContain('max-h-[50vh] overflow-auto whitespace-pre font-mono text-[9px] leading-[10px]')
  })

  it('cancels running CLI auth and clears its auto-open flag', () => {
    const start = panel.indexOf('async function cancelCliAuth')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('async function cancelCliInstall', start))
    expect(body).toContain('autoOpenAuth.delete(c.connectorId)')
    expect(body).toContain('cliAutoConnect.delete(c.connectorId)')
  })

  it('only auto-opens the CLI auth URL after an explicit user-initiated login', () => {
    // applyCliStatus 的 openExternalUrl 必须受 autoOpenAuth 显式标记保护。
    const applyStart = panel.indexOf('function applyCliStatus')
    expect(applyStart).toBeGreaterThanOrEqual(0)
    const applyBody = panel.slice(applyStart, panel.indexOf('async function fetchCliStatus', applyStart))
    const gateIdx = applyBody.indexOf('autoOpenAuth.has(id)')
    expect(gateIdx, 'applyCliStatus 应检查 autoOpenAuth').toBeGreaterThanOrEqual(0)
    expect(gateIdx).toBeLessThan(applyBody.indexOf('openExternalUrl'))

    // 挂载 / 刷新 / 状态查询 / 轮询恢复路径都不设置自动打开标记。
    const refreshStart = panel.indexOf('async function refresh()')
    const refreshBody = panel.slice(refreshStart, panel.indexOf('onMounted', refreshStart))
    expect(refreshBody).not.toContain('autoOpenAuth')

    const fetchStart = panel.indexOf('async function fetchCliStatus')
    const fetchBody = panel.slice(fetchStart, panel.indexOf('function cliInstalled', fetchStart))
    expect(fetchBody).not.toContain('autoOpenAuth')

    // 用户主动点击登录成功后才加标记。
    const runStart = panel.indexOf('async function runCliAuth')
    expect(runStart).toBeGreaterThanOrEqual(0)
    const runBody = panel.slice(runStart, panel.indexOf('async function cancelCliAuth', runStart))
    const authIdx = runBody.indexOf('await connectorCliAuth(c.connectorId)')
    expect(authIdx).toBeGreaterThanOrEqual(0)
    expect(runBody.indexOf('autoOpenAuth.add(c.connectorId)')).toBeGreaterThan(authIdx)

    // 取消登录时清理标记。
    const cancelStart = panel.indexOf('async function cancelCliAuth')
    const cancelBody = panel.slice(cancelStart, panel.indexOf('async function cancelCliInstall', cancelStart))
    expect(cancelBody).toContain('autoOpenAuth.delete(c.connectorId)')
  })

  it('exposes connect / enable / disable on cards and unbind in detail', () => {
    // 卡片 hover 入口：连接 / 连接中… / 禁用 / 启用。
    expect(panel).toContain("type CardActionKey = 'connect' | 'connecting' | 'disable' | 'enable'")
    const cardKeyStart = panel.indexOf('function cardActionKey')
    const cardKeyBody = panel.slice(cardKeyStart, panel.indexOf('function cardActionLabel', cardKeyStart))
    expect(cardKeyBody).toContain('isConnected(c)')
    expect(cardKeyBody).toContain('isConnecting(c)')
    expect(cardKeyBody).toContain('hasCredential(c)')
    expect(cardKeyBody).not.toContain('oauth-authorize')
    expect(cardKeyBody).not.toContain('cli-install')
    expect(cardKeyBody).not.toContain('cli-auth')

    // 文案：连接 / 连接中… / 禁用 / 启用 / 已连接 / 已禁用 / 未连接 / 解绑。
    for (const key of [
      'connect',
      'connecting',
      'disable',
      'enable',
      'statusConnected',
      'statusDisabled',
      'statusNotConnected',
      'unbind',
      'unbindConfirm',
      'unbindSuccess'
    ]) {
      expect(panel, `missing locale key ${key}`).toContain(`settings.connectors.${key}`)
    }
    for (const fn of [
      'connectConnector',
      'cancelConnect',
      'disconnectConnector',
      'enableConnectorById',
      'unbindConnectorById',
      'primaryActionLabel',
      'onPrimaryAction'
    ]) {
      expect(panel, `missing ${fn}`).toContain(fn)
    }

    // 卡片 hover 切换状态徽标 / 操作按钮；解绑只在详情弹窗出现。
    expect(panel).toContain('group-hover:opacity-0')
    expect(panel).toContain('group-hover:opacity-100')
    expect(panel).toContain('v-if="hasCredential(detailConnector)"')
    expect(panel).toContain('@click="unbindConnectorById(detailConnector)"')
    expect(panel).toContain('unbindConnector(c.connectorId)')
    // 详情里不再提供启用 / 禁用，已授权时只显示解绑；token 连接器用表单保存。
    expect(panel).toContain(
      'v-if="!isToken(detailConnector) && !hasCredential(detailConnector) && (isConnecting(detailConnector) || !isConnected(detailConnector))"'
    )
    const primaryStart = panel.indexOf('function primaryActionLabel')
    const primaryBody = panel.slice(primaryStart, panel.indexOf('function onPrimaryAction', primaryStart))
    expect(primaryBody).not.toContain('settings.connectors.enable')
    expect(primaryBody).not.toContain('settings.connectors.disable')

    // 不再出现独立的授权 / 安装 / 登录 / 退出登录文案。
    for (const key of [
      'authorize',
      'authorized',
      'cliStatus',
      'cliInstall',
      'cliAuth',
      'cliLogout',
      'cliInstalled',
      'oauthWaiting'
    ]) {
      expect(panel, `should not reference settings.connectors.${key}`).not.toContain(
        `t('settings.connectors.${key}')`
      )
    }
  })

  it('shows connected / connecting / not connected in the detail badge and tabs', () => {
    expect(panel).toContain('detailStatusLabel')
    expect(panel).toContain('detailStatusClass')
    expect(panel).toContain('tabConnected')
    expect(panel).toContain('tabDisconnected')
    expect(panel).not.toContain('tabEnabled')
    expect(panel).not.toContain('tabNeedsAuth')
    expect(panel).not.toContain("statusFilter.value === 'needs-auth'")
    expect(panel).toContain("statusFilter.value === 'connected'")
    expect(panel).toContain("statusFilter.value === 'disconnected'")
    const badgeStart = panel.indexOf('function detailStatusLabel')
    const badgeBody = panel.slice(badgeStart, panel.indexOf('function errText', badgeStart))
    expect(badgeBody).toContain('statusConnected')
    expect(badgeBody).toContain('statusDisabled')
    expect(badgeBody).toContain('statusNotConnected')
    expect(badgeBody).toContain('connecting')
    expect(badgeBody).not.toContain('border-success')
    expect(panel).not.toContain('border-success/30 bg-success/10 text-success')
  })

  it('hides the duplicated CLI status line when connected with a valid CLI version', () => {
    const start = panel.indexOf('function showCliStatus')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('function openCustomModal', start))
    // 非 CLI 不展示；已连接且版本正常时不重复「已连接」；版本过旧仍需展示。
    expect(body).toContain('if (!isCli(c)) return false')
    expect(body).toContain(
      "if (isConnected(c) && cliStatuses[c.connectorId]?.versionOk !== false) return false"
    )
    expect(body).toContain('return true')
    // 卡片不再有独立状态行：状态文案只挂在状态点的 title 上；详情弹窗保留状态行。
    expect(panel).toContain(':title="showCliStatus(c) ? cliStatusText(c) : undefined"')
    expect(panel).toContain('v-if="showCliStatus(detailConnector)"')
    expect(panel).not.toContain('<p v-if="showCliStatus(c)"')
    expect(panel).not.toContain('<p v-if="isCli(c)"')
    // 卡片高度一致：类型标签挪到标题行名称右侧，描述固定两行最小高度。
    expect(panel).toContain('class="mt-1 line-clamp-2 min-h-[40px] text-[12.5px] leading-5 text-muted"')
    const cardStart = panel.indexOf(':data-connector-card="c.connectorId"')
    expect(cardStart).toBeGreaterThanOrEqual(0)
    const cardBody = panel.slice(cardStart, panel.indexOf('v-if="showAddCard"', cardStart))
    const titleRowStart = cardBody.indexOf('statusDotClass(c)')
    const descStart = cardBody.indexOf('line-clamp-2')
    const typeLabelIdx = cardBody.indexOf('connectorTypeLabel(c)')
    expect(typeLabelIdx).toBeGreaterThan(titleRowStart)
    expect(typeLabelIdx).toBeLessThan(descStart)
    expect(cardBody).not.toContain('cliStatusClass(c)')
    // 版本过旧文案保留在 cliStatusText 中。
    expect(panel).toContain("if (st.versionOk === false) return t('settings.connectors.cliVersionOutdated')")
  })

  it('derives connected / connecting state from enabled + credentials + CLI status', () => {
    const connStart = panel.indexOf('function isConnected')
    expect(connStart).toBeGreaterThanOrEqual(0)
    const connBody = panel.slice(connStart, panel.indexOf('function detailStatusLabel', connStart))
    expect(connBody).toContain("cliStatuses[c.connectorId]?.status === 'connected'")
    expect(connBody).toContain("c.status === 'authorized' || c.status === 'enabled'")
    expect(connBody).toContain('c.enabled &&')

    const connStart2 = panel.indexOf('function isConnecting')
    expect(connStart2).toBeGreaterThanOrEqual(0)
    const connBody2 = panel.slice(connStart2, panel.indexOf('function detailStatusLabel', connStart2))
    expect(connBody2).toContain('oauthWaiting[c.connectorId]')
    expect(connBody2).toContain('cliRunning[c.connectorId]')
    expect(connBody2).toContain("busy[c.connectorId] === 'connect'")
  })

  it('enables the connector after OAuth authorization succeeds', () => {
    // 已有 token（authorized 但未启用）：直接启用，不再重新授权。
    const oauthStart = panel.indexOf('async function connectOAuth')
    expect(oauthStart).toBeGreaterThanOrEqual(0)
    const oauthBody = panel.slice(oauthStart, panel.indexOf('function cancelOAuthWait', oauthStart))
    expect(oauthBody).toContain("c.status === 'authorized' || c.status === 'enabled'")
    expect(oauthBody).toContain('enableConnectorById')
    expect(oauthBody).toContain('authorizeConnector')

    // 轮询到 authorized/enabled 后若仍未启用，补一次启用。
    const pollStart = panel.indexOf('function startOAuthPoll')
    expect(pollStart).toBeGreaterThanOrEqual(0)
    const pollBody = panel.slice(pollStart, panel.indexOf('// ---- CLI ----', pollStart))
    expect(pollBody).toContain("cur.status === 'authorized' || cur.status === 'enabled'")
    expect(pollBody).toContain('if (cur.enabled)')
    expect(pollBody).toContain('enableConnectorById(id)')
    expect(pollBody).toContain('connectSuccess')
  })

  it('chains CLI install -> auth -> enable from a single connect click', () => {
    const autoIdx = panel.indexOf('const cliAutoConnect = new Set<string>()')
    expect(autoIdx).toBeGreaterThanOrEqual(0)

    const connectStart = panel.indexOf('async function connectCli')
    expect(connectStart).toBeGreaterThanOrEqual(0)
    const connectBody = panel.slice(connectStart, panel.indexOf('async function runCliInstall', connectStart))
    expect(connectBody).toContain('cliAutoConnect.add(id)')
    expect(connectBody).toContain('fetchCliStatus(id, true)')
    expect(connectBody).toContain("st.status === 'connected'")
    expect(connectBody).toContain('enableConnectorById(id)')
    expect(connectBody).toContain('runCliAuth(c)')
    expect(connectBody).toContain('runCliInstall(c)')

    const pollStart = panel.indexOf('function startCliPoll')
    const pollBody = panel.slice(pollStart, panel.indexOf('function cliStatusText', pollStart))
    // 登录成功后自动启用。
    const authDone = pollBody.indexOf("st.authState === 'succeeded'")
    expect(authDone).toBeGreaterThanOrEqual(0)
    const authDoneBody = pollBody.slice(authDone, pollBody.indexOf("st.authState === 'failed'", authDone))
    expect(authDoneBody).toContain('cliAutoConnect.has(id)')
    expect(authDoneBody).toContain('enableConnectorById(id)')
    // 安装完成后自动登录。
    const installDone = pollBody.indexOf('const done =')
    expect(installDone).toBeGreaterThanOrEqual(0)
    const installDoneBody = pollBody.slice(installDone, pollBody.indexOf("st.installState === 'failed'", installDone))
    expect(installDoneBody).toContain('cliAutoConnect.has(id)')
    expect(installDoneBody).toContain('runCliAuth(cur)')
    // 失败 / 取消 / 超时清理串联标记。
    expect(pollBody).toContain('cliAutoConnect.delete(id)')
  })

  it('disconnects by disabling the connector and refreshes the view', () => {
    const start = panel.indexOf('async function disconnectConnector')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('async function unbindConnectorById', start))
    expect(body).toContain('disableConnector(c.connectorId)')
    expect(body).toContain('replaceConnector(updated)')
    expect(body).toContain('cliAutoConnect.delete(c.connectorId)')
  })

  it('unbinds from detail after confirmation and clears the connector view', () => {
    const start = panel.indexOf('async function unbindConnectorById')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('async function connectConnector', start))
    expect(body).toContain('window.confirm')
    expect(body).toContain('unbindConnector(c.connectorId)')
    expect(body).toContain('replaceConnector(updated)')
    expect(body).toContain('unbindSuccess')
  })

  it('silently refreshes CLI status when opening the detail dialog', () => {
    const start = panel.indexOf('function openDetail')
    expect(start).toBeGreaterThanOrEqual(0)
    const body = panel.slice(start, panel.indexOf('function closeDetail', start))
    expect(body).toContain('if (isCli(c)) void fetchCliStatus(c.connectorId, true)')
  })

  it('loads connector skills and tools on demand when opening detail', () => {
    const start = panel.indexOf('function openDetail')
    const body = panel.slice(start, panel.indexOf('function closeDetail', start))
    expect(body).toContain('void getConnector(id)')
    expect(panel).toContain('const detailView = ref<ConnectorView | null>(null)')
    expect(panel).toContain('skills: loaded.skills, tools: loaded.tools')
  })

  it('renders connector avatars in list, detail and auth modal through connectorAvatarFor', () => {
    expect(panel).toContain(
      "import { connectorAvatarSrc, connectorMarketAvatarSrc } from '../../../lib/summonAvatars'"
    )
    expect(panel).toContain(':src="connectorAvatarFor(c)"')
    expect(panel).toContain(':src="connectorAvatarFor(detailConnector)"')
    expect(panel).toContain(':src="connectorAvatarFor(authConnector)"')
    expect(panel).toContain('connectorAvatarSrc(c.connectorId, c.avatar)')
    expect(panel).toContain('connectorMarketAvatarSrc(c.connectorId, c.avatar)')
  })

  it('uses market avatars for not-yet-installed market connectors', () => {
    // 市场头像只在目录条目带 avatarUrl 时才请求；没有头像的条目回退首字占位。
    expect(panel).toContain('const marketAvatarSlugs = computed<Set<string>>')
    expect(panel).toContain("if ((item.avatarUrl ?? '').trim()) out.add(item.slug)")
    expect(panel).toContain('connectorMarketAvatarPath(slug)')
    expect(panel).toContain('marketAvatars.value = { ...marketAvatars.value, [slug]: path }')
    expect(panel).toContain('void resolveMarketAvatar(c.connectorId)')
    // 市场未安装项不再固定 avatar: null。
    expect(panel).not.toContain('avatar: null')
  })

  it('reveals the connect button only on card hover / keyboard focus', () => {
    // 卡片需带 group，按钮才能用 group-hover 在悬停时显现。
    const cardStart = panel.indexOf(':data-connector-card="c.connectorId"')
    expect(cardStart).toBeGreaterThanOrEqual(0)
    const cardTagStart = panel.lastIndexOf('<div', cardStart)
    const cardTag = panel.slice(cardTagStart, panel.indexOf('>', cardStart))
    expect(cardTag).toContain('group')

    // 非连接中状态默认透明，hover / focus-visible 时显示；连接中保持可见。
    const actionStart = panel.indexOf('cardActionClass(c)')
    expect(actionStart).toBeGreaterThanOrEqual(0)
    const actionButton = panel.slice(panel.lastIndexOf('<button', actionStart), actionStart + 500)
    expect(actionButton).toContain("cardActionKey(c) === 'connecting'")
    expect(actionButton).toContain('opacity-0')
    expect(actionButton).toContain('group-hover:opacity-100')
    expect(actionButton).toContain('focus-visible:opacity-100')
    // 状态徽标在 hover 时让位给操作按钮。
    expect(panel).toContain('group-hover:opacity-0')
  })

  it('ships an avatar image inside the built-in pointer-admin connector package', () => {
    const avatar = readFileSync(
      new URL('../../../../system-connectors/pointer-admin/avatars/pointer-admin.png', import.meta.url)
    )
    expect(avatar.length).toBeGreaterThan(0)
    // PNG magic number
    expect(avatar.subarray(0, 4).toString('hex')).toBe('89504e47')
  })

  it('describes the add-custom-connector card as local package import only', () => {
    const zh = JSON.parse(readFileSync(new URL('../../../locales/zh-CN.json', import.meta.url), 'utf8'))
    const en = JSON.parse(readFileSync(new URL('../../../locales/en.json', import.meta.url), 'utf8'))
    expect(zh.settings.connectors.addCustomConnectorHint).toBe('从本地包导入')
    expect(en.settings.connectors.addCustomConnectorHint).toBe('Import from a local package')
    for (const locale of [zh, en]) {
      expect(locale.settings.connectors.addCustomConnectorHint).not.toMatch(/marketplace|市场/)
    }
  })
})
