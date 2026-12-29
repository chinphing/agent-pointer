import type { AppendedMessageRow } from './api'
import type { ImportReport, PluginView, DiscoveredPlugin, ExternalPluginsProbeResult } from '../types/plugin'
import type { GlobalMcpView, McpServerDecl } from '../types/mcp'
import type {
  ConnectorView,
  ConnectorAuthorizeStart,
  ConnectorCliStatusView,
  ConnectorCliActionStarted,
  ConnectorCliCommandResult,
  ConnectorMarketCatalog
} from '../types/connector'
import type {
  AgentDef,
  ChatMessage,
  ComputerAnnotatedPreview,
  ChatMediaPreview,
  ComputerMonitor,
  Conversation,
  ConversationCursor,
  ConversationMeta,
  ConversationMetaPage,
  PerformanceMode,
  Project,
  ManagedWorktree,
  ProjectCreationResult,
  ProjectCursor,
  ProjectPage,
  ConversationSearchHit,
  DebugSessionSettings,
  EffectiveSettingsView,
  PlatformSettings,
  SessionSummons,
  SkillDef,
  SkillImportResult,
  ExternalSkillsProbeResult,
  StreamEvent,
  ToolDef,
  UserSettings,
  WorktreeInfo
} from '../types/chat'
import type {
  CronJob,
  CreateCronJobInput,
  CronDeliveryTarget,
  UpdateCronJobInput,
  WebhookConfig
} from '../types/automation'

import type { PlatformMe } from './cloudAgents'

import { WEB_API_BASE } from './runtime'
import { summarizeErrorResponse } from './httpError'
import { withRetries } from './retry'

/** Windows 上连接未监听端口时，fetch 可能长时间挂起；超时后尽快失败以便界面可用。 */
const REQUEST_TIMEOUT_MS = 12_000
/** 大附件上传 / 含附件的发消息体，避免误用短超时。 */
const UPLOAD_TIMEOUT_MS = 120_000
/** Web 附件超过此大小时改走分片续传。 */
const ATTACHMENT_CHUNK_THRESHOLD_BYTES = 8 * 1024 * 1024
const ATTACHMENT_CHUNK_SIZE_BYTES = 4 * 1024 * 1024
const ATTACHMENT_CHUNK_TIMEOUT_MS = 60_000
const ATTACHMENT_CHUNK_MAX_ATTEMPTS = 5

type WebRequestInit = RequestInit & {
  /** Override default 12s abort; use for large body uploads. */
  timeoutMs?: number
  /** Shown on AbortError instead of the generic “server not running” hint. */
  timeoutMessage?: string
}

function defaultTimeoutMessage(timeoutMs: number): string {
  return `请求超时（>${timeoutMs / 1000}s）：${WEB_API_BASE || '同源 /api'} 无响应。请确认已启动 pointer-server（默认 127.0.0.1:8787）；跨源时需设置 VITE_WEB_API_BASE 与 POINTER_SERVER_CORS_ORIGINS。`
}

export interface SendChatPayload {
  conversationId: string
  messages: ChatMessage[]
  agentSkillState?: Record<string, Record<string, 'on' | 'off'>>
  toolRoundsUsed?: number
  workspaceRoot?: string
  performanceMode?: PerformanceMode
}

async function request<T>(path: string, init?: WebRequestInit): Promise<T> {
  const timeoutMs = init?.timeoutMs ?? REQUEST_TIMEOUT_MS
  const timeoutMessage = init?.timeoutMessage ?? defaultTimeoutMessage(timeoutMs)
  const { timeoutMs: _t, timeoutMessage: _m, ...fetchInit } = init ?? {}
  const headers = new Headers(fetchInit.headers)
  if (
    fetchInit.body &&
    !(fetchInit.body instanceof FormData) &&
    !(fetchInit.body instanceof Blob) &&
    !(fetchInit.body instanceof ArrayBuffer)
  ) {
    headers.set('Content-Type', 'application/json')
  }

  const controller = new AbortController()
  const timeoutId = window.setTimeout(() => controller.abort(), timeoutMs)
  let res: Response
  try {
    res = await fetch(`${WEB_API_BASE}${path}`, {
      ...fetchInit,
      headers,
      credentials: 'include',
      signal: fetchInit.signal ?? controller.signal
    })
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') {
      throw new Error(timeoutMessage)
    }
    throw e
  } finally {
    window.clearTimeout(timeoutId)
  }

  if (!res.ok) throw new Error(await summarizeErrorResponse(res))
  if (res.status === 204 || res.status === 202) return undefined as T
  return await res.json()
}

async function requestBlob(path: string, init?: WebRequestInit): Promise<Blob> {
  const timeoutMs = init?.timeoutMs ?? REQUEST_TIMEOUT_MS
  const timeoutMessage = init?.timeoutMessage ?? defaultTimeoutMessage(timeoutMs)
  const { timeoutMs: _t, timeoutMessage: _m, ...fetchInit } = init ?? {}
  const controller = new AbortController()
  const timeoutId = window.setTimeout(() => controller.abort(), timeoutMs)
  let res: Response
  try {
    res = await fetch(`${WEB_API_BASE}${path}`, {
      ...fetchInit,
      credentials: 'include',
      signal: fetchInit.signal ?? controller.signal
    })
  } catch (e) {
    if (e instanceof DOMException && e.name === 'AbortError') {
      throw new Error(timeoutMessage)
    }
    throw e
  } finally {
    window.clearTimeout(timeoutId)
  }

  if (!res.ok) throw new Error(await summarizeErrorResponse(res))
  return await res.blob()
}

/**
 * Start a browser-native download immediately (progress UI + streaming).
 * Prefer this over fetch→blob for large files: cookies are sent on same-site
 * navigation, and the download bar appears before the body finishes.
 */
function triggerNativeDownload(url: string, fileName?: string) {
  const anchor = document.createElement('a')
  anchor.href = url
  const name = fileName?.trim()
  if (name) anchor.download = name
  anchor.rel = 'noopener'
  document.body.appendChild(anchor)
  anchor.click()
  anchor.remove()
}

export async function sendChat(payload: SendChatPayload): Promise<void> {
  await request('/api/chat', {
    method: 'POST',
    body: JSON.stringify(payload),
    // History may still carry large attachment payloads on the wire.
    timeoutMs: UPLOAD_TIMEOUT_MS,
    timeoutMessage: `发送超时（>${UPLOAD_TIMEOUT_MS / 1000}s）。若含大附件请稍后重试或压缩图片；确认 pointer-server 正常后再试。`
  })
}

export async function cancelChat(
  conversationId: string,
  options?: { cancelBackgroundJobs?: boolean }
): Promise<void> {
  await request(`/api/chat/${encodeURIComponent(conversationId)}/cancel`, {
    method: 'POST',
    body: JSON.stringify({
      cancelBackgroundJobs: options?.cancelBackgroundJobs ?? true,
    }),
    timeoutMs: 20_000,
    timeoutMessage: '停止超时。请稍后重试。',
  })
}

export async function cancelBackgroundJobs(
  conversationId: string,
  jobIds?: string[]
): Promise<string[]> {
  const res = await request<{ cancelled: string[] }>(
    `/api/chat/${encodeURIComponent(conversationId)}/cancel-jobs`,
    {
      method: 'POST',
      body: JSON.stringify({ jobIds: jobIds ?? [] }),
    }
  )
  return res.cancelled ?? []
}

function workspaceQuery(
  workspaceRoot: string,
  relativePath?: string,
  extras?: Record<string, string | undefined>
): string {
  const params = new URLSearchParams({ workspaceRoot })
  if (relativePath !== undefined) params.set('relativePath', relativePath)
  if (extras) {
    for (const [key, value] of Object.entries(extras)) {
      if (value !== undefined && value !== '') params.set(key, value)
    }
  }
  return params.toString()
}

export async function listWorkspaceDirectory(
  workspaceRoot: string,
  relativePath?: string,
  conversationId?: string
): Promise<import('./api').WorkspaceEntry[]> {
  return await request(
    `/api/workspace/directory?${workspaceQuery(workspaceRoot, relativePath, { conversationId })}`
  )
}

export async function searchWorkspaceEntries(
  workspaceRoot: string,
  query: string,
  limit?: number,
  conversationId?: string
): Promise<import('./api').WorkspaceEntry[]> {
  const params = new URLSearchParams()
  params.set('workspace_root', workspaceRoot)
  params.set('query', query)
  if (limit != null) params.set('limit', String(limit))
  // 服务端按会话解析执行环境（local 档位走宿主，沙箱档位走该会话的沙箱）。
  if (conversationId) params.set('conversationId', conversationId)
  return await request(`/api/workspace/search?${params.toString()}`)
}

export async function readWorkspaceFile(
  workspaceRoot: string,
  relativePath: string,
  conversationId?: string
): Promise<import('./api').WorkspaceFilePreview> {
  return await request(
    `/api/workspace/file?${workspaceQuery(workspaceRoot, relativePath, { conversationId })}`
  )
}

/**
 * Inline image/PDF preview for workspace files (object URL; revoke when the preview unmounts).
 * `/api/workspace/file` only returns JSON metadata for binaries — use this for raw bytes.
 */
export async function workspaceFileMediaObjectUrl(
  workspaceRoot: string,
  relativePath: string,
  conversationId?: string
): Promise<string> {
  const blob = await requestBlob(
    `/api/workspace/file-media?${workspaceQuery(workspaceRoot, relativePath, { conversationId })}`,
    {
      timeoutMs: UPLOAD_TIMEOUT_MS,
      timeoutMessage: `加载工作区预览超时（>${UPLOAD_TIMEOUT_MS / 1000}s）`
    }
  )
  return URL.createObjectURL(blob)
}

export async function deleteWorkspacePath(
  workspaceRoot: string,
  relativePath: string,
  conversationId?: string
): Promise<void> {
  await request(
    `/api/workspace/path?${workspaceQuery(workspaceRoot, relativePath, { conversationId })}`,
    {
      method: 'DELETE'
    }
  )
}

/**
 * 把服务端给的代理路径转成浏览器可连的**绝对** ws(s) 地址。
 *
 * 同源部署（`WEB_API_BASE` 为空）时也不能返回相对路径：Firefox 的
 * `new WebSocket("/api/…")` 会直接抛 `SyntaxError`（Chrome 会按文档基址补全），
 * noVNC 建连随之失败，面板就只剩「连接失败」。所以同源时用当前页面的 origin 补全，
 * 跨源开发（`VITE_WEB_API_BASE`）时拼上 API 源，最后把 http(s) 换成 ws(s)。
 */
function sandboxDesktopWsUrl(path: string): string {
  const base = WEB_API_BASE
    ? WEB_API_BASE.endsWith('/')
      ? WEB_API_BASE
      : `${WEB_API_BASE}/`
    : `${window.location.origin}/`
  const url = new URL(path.replace(/^\//, ''), base)
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:'
  return url.toString()
}

/**
 * 容器桌面端点。容器端口只发布在宿主 `127.0.0.1`，浏览器连不上，所以网页端拿到的
 * `wsUrl` 是服务端代理路径（同源、按 cookie 会话鉴权），`url` 留空（没有系统屏幕共享退路）。
 * 没有容器 / 非 desktop 档位 / 镜像没有 websockify → `null`（不出「桌面」标签）。
 */
export async function getSandboxDesktop(
  _workspaceRoot: string,
  conversationId?: string
): Promise<{
  url: string
  wsUrl: string | null
  password: string | null
} | null> {
  const id = conversationId?.trim()
  if (!id) return null
  const res = await request<{
    url: string
    wsUrl: string | null
    password: string | null
  } | null>(`/api/sandbox/desktop?conversationId=${encodeURIComponent(id)}`)
  if (!res) return null
  return {
    url: res.url ?? '',
    wsUrl: res.wsUrl ? sandboxDesktopWsUrl(res.wsUrl) : null,
    password: res.password ?? null
  }
}

/** 接管页打开/关闭时 pin 住容器，避免 30 分钟空闲回收在用户看着画面时把容器收掉。 */
export async function setSandboxDesktopActive(
  conversationId: string,
  active: boolean
): Promise<void> {
  const id = conversationId.trim()
  if (!id) return
  await request('/api/sandbox/desktop/active', {
    method: 'POST',
    body: JSON.stringify({ conversationId: id, active })
  })
}

/**
 * 改容器桌面分辨率：服务端在容器里跑 `xrandr --fb WxH`，x11vnc（`-xrandr`）把新尺寸
 * 广播给 noVNC，画面 1:1 铺满面板。
 *
 * 客户端发 SetDesktopSize 在 Xvfb 上走不通（只有一个 1920×1080 模式，x11vnc 直接回
 * `resize prohibited`），所以改尺寸只能由服务端做。钳制与幂等都在服务端。
 */
export async function setSandboxDesktopSize(
  conversationId: string,
  width: number,
  height: number
): Promise<void> {
  const id = conversationId.trim()
  if (!id || width <= 0 || height <= 0) return
  await request('/api/sandbox/desktop/size', {
    method: 'POST',
    body: JSON.stringify({ conversationId: id, width: Math.floor(width), height: Math.floor(height) })
  })
}

/**
 * 读容器剪贴板（UTF-8）。
 *
 * noVNC 的 `clipboardPasteFrom` 只支持 Latin-1（中文变 `?`），所以中文一律走这条：
 * 服务端在容器里跑 `xclip -o`，拿到的就是客户机上的原文。
 */
export async function getSandboxDesktopClipboard(conversationId: string): Promise<string> {
  const id = conversationId.trim()
  if (!id) return ''
  const res = await request<{ text: string } | null>(
    `/api/sandbox/desktop/clipboard?conversationId=${encodeURIComponent(id)}`
  )
  return res?.text ?? ''
}

/** 写容器剪贴板（UTF-8）。文本走请求体，服务端再用 stdin 喂给 `xclip`。 */
export async function setSandboxDesktopClipboard(
  conversationId: string,
  text: string
): Promise<void> {
  const id = conversationId.trim()
  if (!id || !text) return
  await request('/api/sandbox/desktop/clipboard', {
    method: 'POST',
    body: JSON.stringify({ conversationId: id, text })
  })
}

export async function openSandboxDesktop(
  _workspaceRoot: string,
  _conversationId?: string
): Promise<string | null> {
  // 浏览器端没有「系统屏幕共享」这条退路（那需要直连宿主端口）。
  return null
}

export async function getWorkspaceGitStatus(
  workspaceRoot: string,
  conversationId?: string
): Promise<import('./api').GitStatusResponse> {
  return await request(
    `/api/workspace/git/status?${workspaceQuery(workspaceRoot, undefined, { conversationId })}`
  )
}

export async function getWorkspaceGitDiff(
  workspaceRoot: string,
  relativePath: string,
  status?: string,
  conversationId?: string
): Promise<import('./api').GitDiff> {
  return await request(
    `/api/workspace/git/diff?${workspaceQuery(workspaceRoot, relativePath, { status, conversationId })}`
  )
}

export async function getTurnFileDiff(
  conversationId: string,
  turnId: string,
  workspaceRoot: string,
  path: string
): Promise<import('./api').TurnFileDiff> {
  const params = new URLSearchParams({
    conversationId,
    turnId,
    workspaceRoot,
    path
  })
  return await request(`/api/workspace/turn-file-diff?${params}`)
}

export async function listTurnFileChanges(
  conversationId: string,
  turnIds: string[]
): Promise<import('./api').TurnFileChangesForTurn[]> {
  const params = new URLSearchParams({
    conversationId,
    turnIds: turnIds.join(',')
  })
  return await request(`/api/workspace/turn-file-changes?${params}`)
}

export async function saveTurnFileChanges(
  conversationId: string,
  turnId: string,
  files: import('./api').TurnFileChangeEntry[]
): Promise<void> {
  await request('/api/workspace/turn-file-changes', {
    method: 'POST',
    body: JSON.stringify({ conversationId, turnId, files })
  })
}

export async function createConsoleSession(
  input: import('./api').ConsoleSessionCreateInput
): Promise<import('./api').ConsoleSessionInfo> {
  return await request('/api/console/sessions', {
    method: 'POST',
    body: JSON.stringify(input)
  })
}

export async function writeConsoleSession(sessionId: string, data: string): Promise<void> {
  await request(`/api/console/sessions/${encodeURIComponent(sessionId)}/input`, {
    method: 'POST',
    body: JSON.stringify({ data })
  })
}

export async function resizeConsoleSession(sessionId: string, cols: number, rows: number): Promise<void> {
  await request(`/api/console/sessions/${encodeURIComponent(sessionId)}/resize`, {
    method: 'POST',
    body: JSON.stringify({ cols, rows })
  })
}

export async function closeConsoleSession(sessionId: string): Promise<boolean> {
  const result = await request<{ closed: boolean }>(`/api/console/sessions/${encodeURIComponent(sessionId)}`, {
    method: 'DELETE'
  })
  return result.closed
}

export async function abortTerminalCommand(
  conversationId: string,
  toolCallId?: string
): Promise<boolean> {
  const j = await request<{ aborted: boolean }>(
    `/api/chat/${encodeURIComponent(conversationId)}/abort-terminal`,
    {
      method: 'POST',
      body: JSON.stringify({ toolCallId: toolCallId ?? null })
    }
  )
  return Boolean(j?.aborted)
}

export async function approveToolCall(
  conversationId: string,
  toolCallId: string,
  approved: boolean
): Promise<void> {
  await request(`/api/tools/${encodeURIComponent(toolCallId)}/approve`, {
    method: 'POST',
    body: JSON.stringify({ conversationId, approved })
  })
}

export async function submitAskUser(
  conversationId: string,
  toolCallId: string,
  selected: string[],
  files: import('./askUser').AskUserFile[] = []
): Promise<void> {
  await request(`/api/tools/${encodeURIComponent(toolCallId)}/ask-user`, {
    method: 'POST',
    body: JSON.stringify({ conversationId, selected, files })
  })
}

export async function submitTerminalInput(requestId: string, text: string): Promise<void> {
  await request(`/api/terminal-input/${encodeURIComponent(requestId)}/submit`, {
    method: 'POST',
    body: JSON.stringify({ text })
  })
}

export async function dismissTerminalInput(requestId: string): Promise<void> {
  await request(`/api/terminal-input/${encodeURIComponent(requestId)}/dismiss`, {
    method: 'POST'
  })
}

export async function getSettings(): Promise<EffectiveSettingsView> {
  return await request<EffectiveSettingsView>('/api/settings')
}

export async function updateDebugSessionSettings(
  settings: DebugSessionSettings
): Promise<DebugSessionSettings> {
  return await request<DebugSessionSettings>('/api/debug-session-settings', {
    method: 'PUT',
    body: JSON.stringify(settings)
  })
}

export async function updateUserSettings(user: UserSettings): Promise<EffectiveSettingsView> {
  return await request<EffectiveSettingsView>('/api/user-settings', { method: 'PUT', body: JSON.stringify(user) })
}

export async function updatePlatformSettings(_platform: PlatformSettings): Promise<EffectiveSettingsView> {
  throw new Error('web runtime: platform settings are read-only')
}

export async function setApiKey(key: string): Promise<void> {
  await request('/api/key', { method: 'POST', body: JSON.stringify({ api_key: key }) })
}

export async function clearApiKey(): Promise<void> {
  await request('/api/key', { method: 'DELETE' })
}

export async function testConnection(): Promise<{ ok: boolean; latencyMs: number; message: string }> {
  try {
    const ms = await request<number>('/api/test-connection', { method: 'POST' })
    return { ok: true, latencyMs: Number(ms), message: '连接成功' }
  } catch (e: any) {
    return { ok: false, latencyMs: 0, message: String(e?.message || e) }
  }
}

export async function listSkills(): Promise<SkillDef[]> {
  return await request<SkillDef[]>('/api/skills')
}

export async function reloadSkillMeta(): Promise<SkillDef[]> {
  return await request<SkillDef[]>('/api/skills/reload-meta', { method: 'POST' })
}

export async function listAvailableOrgSkills(): Promise<
  import('../types/chat').AvailableOrgSkill[]
> {
  return await request<import('../types/chat').AvailableOrgSkill[]>('/api/skills/available')
}

/** 按需查询若干平台技能键是否已落盘（下载轮询用；只读内存注册表，不重扫）。 */
export async function getOrgSkillInstallStatus(
  keys: string[]
): Promise<import('../types/chat').OrgSkillInstallStatus[]> {
  return await request<import('../types/chat').OrgSkillInstallStatus[]>(
    '/api/skills/install-status',
    { method: 'POST', body: JSON.stringify({ keys }) }
  )
}

/** 刷新企业技能 / 插件目录元数据缓存（只拉元数据，不下载包）。 */
export async function refreshOrgCatalog(): Promise<void> {
  // 204 No Content → request() 返回 undefined。
  await request<void>('/api/org/refresh', { method: 'POST' })
}

/** 设置页技能详情正文：读 `SKILL.md`（未安装且无缓存时返回空正文）。 */
export async function getSkillDetailContent(
  key: string
): Promise<import('../types/chat').SkillDetailContent> {
  return await request<import('../types/chat').SkillDetailContent>('/api/skills/detail', {
    method: 'POST',
    body: JSON.stringify({ key })
  })
}

/** 管理端配置的推荐位（技能 / 专家，有序 slug 列表；读本地缓存，不联网）。 */
export async function getOrgRecommendations(): Promise<
  import('../types/chat').OrgRecommendations
> {
  return await request<import('../types/chat').OrgRecommendations>('/api/org/recommendations')
}

/** 某 agent 的最终技能启用列表（后端解析，UI 与运行时同源）。 */
export async function getEffectiveSkillIds(
  agentId: string
): Promise<import('../types/chat').EffectiveSkillIds> {
  return await request<import('../types/chat').EffectiveSkillIds>(
    `/api/skills/effective?agentId=${encodeURIComponent(agentId)}`
  )
}

export async function getConversationSummons(conversationId: string): Promise<SessionSummons> {
  return await request<SessionSummons>(
    `/api/conversations/${encodeURIComponent(conversationId)}/summons`
  )
}

export async function setConversationSummons(
  conversationId: string,
  summons: SessionSummons
): Promise<SessionSummons> {
  return await request<SessionSummons>(
    `/api/conversations/${encodeURIComponent(conversationId)}/summons`,
    {
      method: 'PUT',
      body: JSON.stringify(summons)
    }
  )
}

export async function importSkillZip(file: File): Promise<SkillImportResult> {
  return await request<SkillImportResult>('/api/skills', {
    method: 'POST',
    body: await file.arrayBuffer()
  })
}

export async function probeExternalSkills(): Promise<ExternalSkillsProbeResult> {
  return await request<ExternalSkillsProbeResult>('/api/skills/external-probe')
}

export async function importExternalSkills(sourceIds: string[]): Promise<SkillImportResult> {
  return await request<SkillImportResult>('/api/skills/import-external', {
    method: 'POST',
    body: JSON.stringify({ sourceIds })
  })
}

export async function dismissExternalSkillsPrompt(): Promise<void> {
  await request('/api/skills/external-probe/dismiss', { method: 'POST' })
}

export async function listPlugins(): Promise<PluginView[]> {
  return await request<PluginView[]>('/api/plugins')
}

export async function enablePlugin(pluginId: string): Promise<PluginView> {
  return await request<PluginView>(`/api/plugins/${encodeURIComponent(pluginId)}/enable`, {
    method: 'POST'
  })
}

export async function disablePlugin(pluginId: string): Promise<PluginView> {
  return await request<PluginView>(`/api/plugins/${encodeURIComponent(pluginId)}/disable`, {
    method: 'POST'
  })
}

export async function uninstallPlugin(pluginId: string): Promise<void> {
  await request(`/api/plugins/${encodeURIComponent(pluginId)}/uninstall`, { method: 'POST' })
}

export async function importPlugin(source: string): Promise<ImportReport[]> {
  return await request<ImportReport[]>('/api/plugins', {
    method: 'POST',
    body: JSON.stringify({ source })
  })
}

export async function importPluginZip(file: File): Promise<ImportReport[]> {
  const data = await file.arrayBuffer()
  return await request<ImportReport[]>('/api/plugins/import-zip', {
    method: 'POST',
    body: new Uint8Array(data),
    headers: { 'Content-Type': 'application/zip' }
  })
}

export async function discoverPlugins(dir: string): Promise<DiscoveredPlugin[]> {
  return await request<DiscoveredPlugin[]>('/api/plugins/discover', {
    method: 'POST',
    body: JSON.stringify({ dir })
  })
}

export async function probeExternalPlugins(): Promise<ExternalPluginsProbeResult> {
  return await request<ExternalPluginsProbeResult>('/api/plugins/external-probe')
}

export async function importExternalPlugin(sourceId: string): Promise<ImportReport> {
  return await request<ImportReport>('/api/plugins/import-external', {
    method: 'POST',
    body: JSON.stringify({ sourceId })
  })
}

export async function listMcpServers(): Promise<GlobalMcpView> {
  return await request<GlobalMcpView>('/api/mcp')
}

export async function saveMcpServers(servers: McpServerDecl[]): Promise<GlobalMcpView> {
  return await request<GlobalMcpView>('/api/mcp', {
    method: 'PUT',
    body: JSON.stringify(servers)
  })
}

export async function reloadMcpServers(): Promise<GlobalMcpView> {
  return await request<GlobalMcpView>('/api/mcp/reload', { method: 'POST' })
}

export async function restartMcpServer(): Promise<GlobalMcpView> {
  return await request<GlobalMcpView>('/api/mcp/restart', { method: 'POST' })
}

// ---- Connectors ----

function connectorPath(connectorId: string, suffix = ''): string {
  return `/api/connectors/${encodeURIComponent(connectorId)}${suffix}`
}

export async function listConnectors(): Promise<ConnectorView[]> {
  return await request<ConnectorView[]>('/api/connectors')
}

/** 单个连接器详情：列表只返回元数据，技能名 / 工具名打开详情时按需读取。 */
export async function getConnector(connectorId: string): Promise<ConnectorView> {
  return await request<ConnectorView>(connectorPath(connectorId))
}

/** 重新扫描连接器包目录：运行中新导入的包重扫后才会出现在列表里。返回扫描到的数量。 */
export async function rescanConnectors(): Promise<number> {
  return await request<number>('/api/connectors/rescan', { method: 'POST' })
}

export async function enableConnector(connectorId: string): Promise<ConnectorView> {
  return await request<ConnectorView>(connectorPath(connectorId, '/enable'), { method: 'POST' })
}

export async function disableConnector(connectorId: string): Promise<ConnectorView> {
  return await request<ConnectorView>(connectorPath(connectorId, '/disable'), { method: 'POST' })
}

/** 解绑连接器：撤销远端授权并清除本地凭据。 */
export async function unbindConnector(connectorId: string): Promise<ConnectorView> {
  return await request<ConnectorView>(connectorPath(connectorId, '/unbind'), {
    method: 'POST',
    timeoutMs: 60_000
  })
}

export async function authorizeConnector(connectorId: string): Promise<ConnectorAuthorizeStart> {
  return await request<ConnectorAuthorizeStart>(connectorPath(connectorId, '/authorize'), {
    method: 'POST',
    timeoutMs: 60_000
  })
}

/** token 连接器：保存 token-schema 字段并自动启用。 */
export async function saveConnectorToken(
  connectorId: string,
  values: Record<string, string>
): Promise<ConnectorView> {
  return await request<ConnectorView>(connectorPath(connectorId, '/token'), {
    method: 'POST',
    body: JSON.stringify(values),
    timeoutMs: 30_000
  })
}

/** token 连接器：清除本机凭据并禁用。 */
export async function clearConnectorToken(connectorId: string): Promise<ConnectorView> {
  return await request<ConnectorView>(connectorPath(connectorId, '/token'), {
    method: 'DELETE',
    timeoutMs: 30_000
  })
}

export async function connectorCliStatus(connectorId: string): Promise<ConnectorCliStatusView> {
  return await request<ConnectorCliStatusView>(connectorPath(connectorId, '/cli/status'), {
    method: 'POST',
    timeoutMs: 30_000
  })
}

export async function connectorCliInstall(connectorId: string): Promise<ConnectorCliActionStarted> {
  return await request<ConnectorCliActionStarted>(connectorPath(connectorId, '/cli/install'), {
    method: 'POST'
  })
}

export async function connectorCliAuth(connectorId: string): Promise<ConnectorCliActionStarted> {
  return await request<ConnectorCliActionStarted>(connectorPath(connectorId, '/cli/auth'), {
    method: 'POST'
  })
}

export async function connectorCliAuthCancel(
  connectorId: string
): Promise<ConnectorCliActionStarted> {
  return await request<ConnectorCliActionStarted>(connectorPath(connectorId, '/cli/auth/cancel'), {
    method: 'POST'
  })
}

export async function connectorCliInstallCancel(
  connectorId: string
): Promise<ConnectorCliActionStarted> {
  return await request<ConnectorCliActionStarted>(
    connectorPath(connectorId, '/cli/install/cancel'),
    { method: 'POST' }
  )
}

export async function connectorCliLogout(connectorId: string): Promise<ConnectorCliCommandResult> {
  return await request<ConnectorCliCommandResult>(connectorPath(connectorId, '/cli/logout'), {
    method: 'POST',
    timeoutMs: 60_000
  })
}

export async function listConnectorMarket(): Promise<ConnectorMarketCatalog> {
  return await request<ConnectorMarketCatalog>('/api/connectors/market')
}

export async function installConnectorFromMarket(slug: string): Promise<ConnectorView> {
  return await request<ConnectorView>(
    `/api/connectors/market/${encodeURIComponent(slug)}/install`,
    { method: 'POST', timeoutMs: 120_000 }
  )
}

export async function connectorMarketAvatarPath(slug: string): Promise<string | null> {
  return `/api/connectors/market/${encodeURIComponent(slug)}/avatar`
}

export async function skillOrgAvatarPath(slug: string): Promise<string | null> {
  return `/api/skills/available/${encodeURIComponent(slug)}/avatar`
}

export async function orgPluginAvatarPath(slug: string): Promise<string | null> {
  return `/api/plugins/org/${encodeURIComponent(slug)}/avatar`
}

export async function importConnectorLocal(path: string): Promise<ConnectorView> {
  return await request<ConnectorView>('/api/connectors/import-local', {
    method: 'POST',
    body: JSON.stringify({ path }),
    timeoutMs: 120_000
  })
}

export async function listTools(): Promise<ToolDef[]> {

  return await request<ToolDef[]>('/api/tools')
}

export async function listAgents(): Promise<AgentDef[]> {
  return await request<AgentDef[]>('/api/agents')
}

export async function getTaskBoardSnapshot(
  conversationId: string,
  taskId?: string
): Promise<import('../types/chat').TaskBoardDocument> {
  const q = new URLSearchParams({ conversationId })
  if (taskId?.trim()) q.set('taskId', taskId.trim())
  return await request(`/api/task-board/snapshot?${q}`)
}

export async function previewComputerAnnotatedScreen(conversationId: string): Promise<ComputerAnnotatedPreview> {
  return await request<ComputerAnnotatedPreview>(`/api/computer/annotated-preview?conversationId=${encodeURIComponent(conversationId)}`)
}

export async function previewComputerRoundScreen(relPath: string): Promise<ComputerAnnotatedPreview> {
  const q = new URLSearchParams({ relPath })
  return await request<ComputerAnnotatedPreview>(`/api/computer/round-screen-preview?${q}`)
}

export async function previewChatMedia(
  storageRelPath: string,
  conversationId?: string | null
): Promise<ChatMediaPreview> {
  const q = new URLSearchParams({ storageRelPath })
  const conv = conversationId?.trim()
  if (conv) q.set('conversationId', conv)
  return await request<ChatMediaPreview>(`/api/chat/media-preview?${q}`)
}

export async function previewMediaRef(
  mediaRef: string,
  conversationId?: string | null
): Promise<ChatMediaPreview> {
  const q = new URLSearchParams({ mediaRef })
  // 沙箱档位下 mediaRef 是环境内路径，服务端要按会话取环境才读得到。
  const conv = conversationId?.trim()
  if (conv) q.set('conversationId', conv)
  return await request<ChatMediaPreview>(`/api/chat/media-ref-preview?${q}`)
}

type SaveChatAttachmentResponse = {
  storageRelPath?: string
  nextOffset?: number
}

async function uploadChatAttachmentInChunks(
  payload: import('./api').SaveChatAttachmentPayload,
  file: File,
  fileName: string,
  onProgress?: (p: import('./api').AttachmentUploadProgress) => void,
  options?: { signal?: AbortSignal; onRetry?: (attempt: number) => void }
): Promise<string> {
  const totalSize = file.size
  let offset = 0
  const { postMultipartJson, mapUploadTransferPercent } = await import('./multipartUpload')
  while (offset < totalSize) {
    const chunkStart = offset
    const chunkEnd = Math.min(chunkStart + ATTACHMENT_CHUNK_SIZE_BYTES, totalSize)
    const chunk = file.slice(chunkStart, chunkEnd)
    const isLast = chunkEnd >= totalSize
    const response = await withRetries(
      async () => {
        const form = new FormData()
        form.append('conversationId', payload.conversationId)
        form.append('attachmentId', payload.attachmentId)
        form.append('fileName', fileName)
        form.append('offset', String(chunkStart))
        form.append('totalSize', String(totalSize))
        form.append('isLast', isLast ? 'true' : 'false')
        form.append('file', chunk, fileName)
        return await postMultipartJson<SaveChatAttachmentResponse>(
          '/api/chat/save-attachment',
          form,
          {
            timeoutMs: ATTACHMENT_CHUNK_TIMEOUT_MS,
            onProgress: p => {
              if (!onProgress) return
              const loaded = chunkStart + p.loaded
              onProgress({
                loaded,
                total: totalSize,
                percent: mapUploadTransferPercent(loaded, totalSize)
              })
            },
            signal: options?.signal
          }
        )
      },
      {
        maxAttempts: ATTACHMENT_CHUNK_MAX_ATTEMPTS,
        baseDelayMs: 1000,
        jitterRatio: 0.25,
        onRetry: (_err, nextAttempt) => {
          if (options?.signal?.aborted) return
          options?.onRetry?.(nextAttempt)
        }
      }
    )
    if (response.storageRelPath) {
      onProgress?.({
        loaded: totalSize,
        total: totalSize,
        percent: mapUploadTransferPercent(totalSize, totalSize)
      })
      return response.storageRelPath
    }
    const nextOffset = response.nextOffset
    if (
      typeof nextOffset !== 'number' ||
      !Number.isFinite(nextOffset) ||
      nextOffset <= chunkStart ||
      nextOffset > totalSize
    ) {
      throw new Error('save-attachment chunk response missing nextOffset')
    }
    offset = nextOffset
    onProgress?.({
      loaded: offset,
      total: totalSize,
      percent: mapUploadTransferPercent(offset, totalSize)
    })
  }
  throw new Error('save-attachment chunk upload did not finalize')
}

export async function saveChatAttachment(
  payload: import('./api').SaveChatAttachmentPayload,
  onProgress?: (p: import('./api').AttachmentUploadProgress) => void,
  options?: { signal?: AbortSignal; onRetry?: (attempt: number) => void }
): Promise<string> {
  const file = payload.file
  if (!file) {
    throw new Error('web saveChatAttachment requires File (multipart)')
  }
  const fileName = payload.fileName || file.name
  if (file.size > ATTACHMENT_CHUNK_THRESHOLD_BYTES) {
    return await uploadChatAttachmentInChunks(payload, file, fileName, onProgress, options)
  }
  const form = new FormData()
  form.append('conversationId', payload.conversationId)
  form.append('attachmentId', payload.attachmentId)
  form.append('fileName', fileName)
  form.append('file', file, fileName)

  const { postMultipartJson } = await import('./multipartUpload')
  const res = await postMultipartJson<SaveChatAttachmentResponse>(
    '/api/chat/save-attachment',
    form,
    {
      timeoutMs: UPLOAD_TIMEOUT_MS,
      onProgress,
      signal: options?.signal
    }
  )
  if (!res.storageRelPath) {
    throw new Error('save-attachment response missing storageRelPath')
  }
  return res.storageRelPath
}

export async function revealInFinder(
  _path: string,
  _conversationId?: string | null,
  _workspaceRoot?: string | null
): Promise<void> {
  // Web 端没有「显示文件位置」：本机路径只在桌面端存在。
  throw new Error('revealInFinder is not supported in web runtime')
}

export async function openPathWithDefaultApp(_path: string): Promise<void> {
  throw new Error('openPathWithDefaultApp is not supported in web runtime')
}

export async function openChatMedia(storageRelPath: string, fileName?: string): Promise<void> {
  await downloadChatMedia(storageRelPath, fileName)
}

/**
 * Authenticated chat media download via browser navigation (session cookie).
 * Do not use fetch→blob here: large files would only show a download after the
 * entire body was buffered (and the 12s request timeout would abort them).
 */
export async function downloadChatMedia(
  storageRelPath: string,
  fileName?: string,
  conversationId?: string | null
): Promise<void> {
  const params = new URLSearchParams({ storageRelPath: storageRelPath.trim() })
  const name = fileName?.trim()
  if (name) params.set('fileName', name)
  const conv = conversationId?.trim()
  if (conv) params.set('conversationId', conv)
  triggerNativeDownload(
    `${WEB_API_BASE}/api/chat/media-download?${params}`,
    name || 'attachment'
  )
}

export async function downloadChatMediaRef(
  mediaRef: string,
  fileName?: string,
  conversationId?: string | null
): Promise<void> {
  const params = new URLSearchParams({ mediaRef: mediaRef.trim() })
  const name = fileName?.trim()
  if (name) params.set('fileName', name)
  const conv = conversationId?.trim()
  if (conv) params.set('conversationId', conv)
  triggerNativeDownload(
    `${WEB_API_BASE}/api/chat/media-ref-download?${params}`,
    name || 'attachment'
  )
}

/** Inline video preview URL with auth (object URL; revoke when the element unmounts). */
export async function chatMediaStreamObjectUrl(
  storageRelPath: string,
  conversationId?: string | null
): Promise<string> {
  const q = new URLSearchParams({ storageRelPath: storageRelPath.trim() })
  const conv = conversationId?.trim()
  if (conv) q.set('conversationId', conv)
  const blob = await requestBlob(`/api/chat/media-stream?${q}`)
  return URL.createObjectURL(blob)
}

export function chatMediaDownloadUrl(storageRelPath: string, fileName?: string): string {
  const params = new URLSearchParams({ storageRelPath: storageRelPath.trim() })
  const name = fileName?.trim()
  if (name) params.set('fileName', name)
  return `${WEB_API_BASE}/api/chat/media-download?${params}`
}

export function chatMediaStreamUrl(storageRelPath: string): string {
  const q = encodeURIComponent(storageRelPath.trim())
  return `${WEB_API_BASE}/api/chat/media-stream?storageRelPath=${q}`
}

export function chatMediaRefDownloadUrl(
  mediaRef: string,
  fileName?: string,
  conversationId?: string | null
): string {
  const params = new URLSearchParams({ mediaRef: mediaRef.trim() })
  const name = fileName?.trim()
  if (name) params.set('fileName', name)
  const conv = conversationId?.trim()
  if (conv) params.set('conversationId', conv)
  return `${WEB_API_BASE}/api/chat/media-ref-download?${params}`
}

export async function readLocalFileForAttachment(_path: string): Promise<import('./api').LocalFileAttachmentPayload> {
  throw new Error('readLocalFileForAttachment is not supported in web runtime')
}

export async function listComputerMonitors(): Promise<ComputerMonitor[]> {
  return await request<ComputerMonitor[]>('/api/computer/monitors')
}

export async function setComputerCompactChrome(_compact: boolean): Promise<void> {
  /* Web: no OS window chrome */
}

export async function beginComputerCompactWindow(): Promise<void> {
  /* Web: no OS window chrome */
}

export async function restoreComputerCompactWindowNative(): Promise<void> {
  /* Web: no OS window chrome */
}

export async function placeComputerCompactWindow(
  _width: number,
  _height: number,
  _margin: number
): Promise<void> {
  /* Web: no OS window placement */
}

export async function reapplyWindowChrome(): Promise<void> {
  /* Web: no OS window chrome */
}

export async function setComputerConversationMonitor(conversationId: string, monitorId: string | null): Promise<void> {
  await request('/api/computer/monitor', {
    method: 'POST',
    body: JSON.stringify({ conversationId, monitorId })
  })
}

export async function confirmComputerMonitorPick(conversationId: string): Promise<void> {
  await request(`/api/computer/monitor-pick/${encodeURIComponent(conversationId)}/confirm`, {
    method: 'POST'
  })
}

export async function cancelComputerMonitorPick(conversationId: string): Promise<void> {
  await request(`/api/computer/monitor-pick/${encodeURIComponent(conversationId)}/cancel`, {
    method: 'POST'
  })
}

export async function loadConversationMessage(
  conversationId: string,
  messageId: string
): Promise<ChatMessage | null> {
  const id = messageId.trim()
  if (!conversationId.trim() || !id) {
    console.warn('[web] loadConversationMessage skipped: empty id', conversationId, messageId)
    return null
  }
  return await request<ChatMessage | null>(
    `/api/conversations/${encodeURIComponent(conversationId)}/messages/${encodeURIComponent(id)}`
  )
}

export async function loadConversationMessages(
  conversationId: string
): Promise<ChatMessage[]> {
  // Use the dedicated per-conversation route; the legacy pattern of
  // re-fetching all conversations and filtering client-side was a major waste
  // on web (it pulled every message of every conversation on every hydrate).
  return await request<ChatMessage[]>(
    `/api/conversations/${encodeURIComponent(conversationId)}/messages`
  )
}

export async function loadConversationMessagesPage(
  conversationId: string,
  opts?: import('./api').LoadConversationMessagesPageOpts
): Promise<import('./api').ConversationMessagePage> {
  const params = new URLSearchParams()
  if (opts?.limitTurns != null) params.set('limitTurns', String(opts.limitTurns))
  if (opts?.beforePosition != null) params.set('beforePosition', String(opts.beforePosition))
  if (opts?.afterPosition != null) params.set('afterPosition', String(opts.afterPosition))
  if (opts?.aroundMessageId?.trim()) params.set('aroundMessageId', opts.aroundMessageId.trim())
  if (opts?.includeScopedSubMessages === true) params.set('includeScopedSubMessages', 'true')
  // Always send at least limitTurns so the server returns MessagePage (not legacy Vec).
  if (
    !params.has('limitTurns')
    && !params.has('beforePosition')
    && !params.has('afterPosition')
    && !params.has('aroundMessageId')
  ) {
    params.set('limitTurns', '8')
  }
  const q = params.toString()
  return await request(
    `/api/conversations/${encodeURIComponent(conversationId)}/messages?${q}`
  )
}

export async function loadScopedSubMessagesForTrace(
  conversationId: string,
  opts: import('./api').LoadScopedSubMessagesOpts
): Promise<import('../types/chat').ChatMessage[]> {
  const params = new URLSearchParams()
  params.set('anchorMessageId', opts.anchorMessageId.trim())
  if (opts.traceId?.trim()) params.set('traceId', opts.traceId.trim())
  if (opts.agentInstanceId?.trim()) params.set('agentInstanceId', opts.agentInstanceId.trim())
  return await request(
    `/api/conversations/${encodeURIComponent(conversationId)}/scoped-messages?${params}`
  )
}

export async function loadConversations(): Promise<Conversation[]> {
  return await request<Conversation[]>('/api/conversations')
}

/** Cursor-paginated meta-only list (no messages). Sort: pinned DESC, updatedAt DESC, id DESC. */
export async function loadConversationMetas(
  cursor: ConversationCursor | null,
  limit = 50
): Promise<ConversationMetaPage> {
  const params = new URLSearchParams()
  params.set('limit', String(limit))
  if (cursor) {
    params.set('cursor_updated_at', String(cursor.updatedAt))
    params.set('cursor_id', cursor.id)
  }
  const items = await request<ConversationMeta[]>(`/api/conversations/meta?${params.toString()}`)
  const nextCursor =
    items.length === limit && items.length > 0
      ? { updatedAt: items[items.length - 1]!.updatedAt, id: items[items.length - 1]!.id }
      : null
  return { items, nextCursor }
}

/** Single conversation meta by id (null when missing or out of list scope). */
export async function loadConversationMeta(
  conversationId: string
): Promise<ConversationMeta | null> {
  return await request<ConversationMeta | null>(
    `/api/conversations/${encodeURIComponent(conversationId)}/meta`
  )
}

export async function loadProjects(cursor: ProjectCursor | null, limit = 20): Promise<ProjectPage> {
  const params = new URLSearchParams({ limit: String(limit) })
  if (cursor) {
    params.set('cursor_last_activity_at', String(cursor.lastActivityAt))
    params.set('cursor_id', cursor.id)
  }
  return await request<ProjectPage>(`/api/projects?${params}`)
}

export async function loadSidebarProjects(): Promise<Project[]> {
  return await request<Project[]>('/api/projects/sidebar')
}

export async function loadProject(projectId: string): Promise<Project | null> {
  return await request<Project | null>(`/api/projects/${encodeURIComponent(projectId)}`)
}

export async function loadProjectConversationMetas(
  projectId: string, cursor: ConversationCursor | null, limit = 20
): Promise<ConversationMetaPage> {
  const params = new URLSearchParams({ limit: String(limit) })
  if (cursor) {
    params.set('cursor_updated_at', String(cursor.updatedAt))
    params.set('cursor_id', cursor.id)
  }
  const items = await request<ConversationMeta[]>(
    `/api/projects/${encodeURIComponent(projectId)}/conversations?${params}`
  )
  return {
    items,
    nextCursor: items.length === limit && items.length
      ? { updatedAt: items[items.length - 1]!.updatedAt, id: items[items.length - 1]!.id }
      : null
  }
}

export async function createProject(name: string, workspaceRoot: string): Promise<ProjectCreationResult> {
  return await request<ProjectCreationResult>('/api/projects', {
    method: 'POST', body: JSON.stringify({ name, workspace_root: workspaceRoot })
  })
}

/** Create a managed git worktree for a conversation (base defaults to HEAD). */
export async function createWorktree(
  conversationId: string,
  sourceWorkspaceRoot?: string,
  base?: string
): Promise<ManagedWorktree> {
  return await request<ManagedWorktree>('/api/worktrees', {
    method: 'POST',
    body: JSON.stringify({
      conversation_id: conversationId,
      source_workspace_root: sourceWorkspaceRoot?.trim() || null,
      base: base ?? null
    })
  })
}

/** Describe a workspace when it is a linked worktree; null for a main checkout. */
export async function inspectWorktree(
  workspaceRoot: string,
  conversationId?: string | null
): Promise<WorktreeInfo | null> {
  const params = new URLSearchParams({ workspaceRoot })
  const id = conversationId?.trim()
  if (id) params.set('conversationId', id)
  return await request<WorktreeInfo | null>(`/api/worktrees/inspect?${params.toString()}`)
}

export async function createDirectory(parentPath: string, name: string): Promise<string> {
  const entry = await createWorkspaceChooserDir(parentPath, name)
  return entry.path
}

export async function getWorkspacePolicy(): Promise<import('../types/chat').WorkspacePolicy> {
  return await request('/api/workspace/policy')
}

export async function listWorkspaceChooserDirs(
  parent?: string,
  conversationId?: string
): Promise<import('../types/chat').WorkspaceListResult> {
  const params = new URLSearchParams()
  if (parent) params.set('parent', parent)
  if (conversationId) params.set('conversation_id', conversationId)
  const q = params.toString()
  return await request(`/api/workspace/dirs${q ? `?${q}` : ''}`)
}

export async function createWorkspaceChooserDir(
  parent: string,
  name: string,
  conversationId?: string
): Promise<import('../types/chat').WorkspaceChooserEntry> {
  return await request('/api/workspace/dirs', {
    method: 'POST',
    body: JSON.stringify({
      parent,
      name,
      conversation_id: conversationId ?? null
    })
  })
}

export async function selectWorkspacePath(
  path: string,
  conversationId?: string
): Promise<import('../types/chat').WorkspaceSelectResult> {
  return await request('/api/workspace/select', {
    method: 'POST',
    body: JSON.stringify({
      path,
      conversation_id: conversationId ?? null
    })
  })
}

export async function updateProject(
  id: string, patch: Partial<Pick<Project, 'name' | 'workspaceRoot' | 'isPinned' | 'isArchived'>>
): Promise<Project> {
  return await request<Project>(`/api/projects/${encodeURIComponent(id)}`, {
    method: 'PATCH',
    body: JSON.stringify({
      name: patch.name, workspace_root: patch.workspaceRoot,
      is_pinned: patch.isPinned, is_archived: patch.isArchived
    })
  })
}

export async function deleteProject(id: string): Promise<void> {
  await request(`/api/projects/${encodeURIComponent(id)}`, { method: 'DELETE' })
}

export async function searchConversations(
  query: string,
  limit = 50
): Promise<ConversationSearchHit[]> {
  const params = new URLSearchParams()
  params.set('q', query)
  params.set('limit', String(limit))
  return await request<ConversationSearchHit[]>(`/api/conversations/search?${params.toString()}`)
}

export async function listConversationSearchMatches(
  conversationId: string,
  query: string
): Promise<import('../types/chat').ConversationSearchMatch[]> {
  const params = new URLSearchParams()
  params.set('q', query)
  return await request(
    `/api/conversations/${encodeURIComponent(conversationId)}/search-matches?${params.toString()}`
  )
}

export async function listConversationOutline(
  conversationId: string
): Promise<import('../types/chat').ConversationOutlineItem[]> {
  return await request(
    `/api/conversations/${encodeURIComponent(conversationId)}/outline`
  )
}

export async function setMessageMilestone(
  conversationId: string,
  messageId: string,
  milestone: boolean
): Promise<void> {
  await request(
    `/api/conversations/${encodeURIComponent(conversationId)}/messages/${encodeURIComponent(messageId)}/milestone`,
    { method: 'POST', body: JSON.stringify({ milestone }) }
  )
}

export async function saveConversationMeta(metas: import('../types/chat').ConversationMeta[]): Promise<void> {
  await request('/api/conversations/meta', { method: 'PUT', body: JSON.stringify(metas) })
}

export async function deleteConversation(conversationId: string): Promise<void> {
  await request(`/api/conversations/${encodeURIComponent(conversationId)}`, { method: 'DELETE' })
}

export async function appendConversationMessages(
  conversationId: string,
  messages: import('../types/chat').ChatMessage[]
): Promise<AppendedMessageRow[]> {
  const appended = await request<AppendedMessageRow[]>(
    `/api/conversations/${encodeURIComponent(conversationId)}/messages/append`,
    { method: 'POST', body: JSON.stringify(messages) }
  )
  return appended ?? []
}

export async function deleteConversationMessages(
  conversationId: string,
  messageIds: string[]
): Promise<number> {
  const deleted = await request<number>(
    `/api/conversations/${encodeURIComponent(conversationId)}/messages/delete`,
    { method: 'POST', body: JSON.stringify(messageIds) }
  )
  return deleted ?? 0
}

export interface PlatformSessionView {
  logged_in: boolean
  expires_at?: number | null
  user_nickname?: string | null
  /** Stable platform / local / SSO user id for per-user client prefs. */
  userId?: string | null
  isPlatformAdmin?: boolean
  includedTokens?: number
  consumedTokens?: number
  tokenQuotaExhausted?: boolean
}

export type AuthMode = 'platform' | 'standalone'

export async function getAuthMode(): Promise<AuthMode> {
  try {
    const res = await request<{ mode: string }>('/api/auth/mode')
    return res.mode === 'standalone' ? 'standalone' : 'platform'
  } catch (e) {
    console.warn('getAuthMode failed; defaulting to platform', e)
    return 'platform'
  }
}

export type AuthProviderKind =
  | 'platform'
  | 'local_password'
  | 'token_lookup'
  | 'oauth2_userinfo'
  | 'oidc'

export interface AuthProvider {
  id: string
  display_name: string
  kind: AuthProviderKind
  /** Icon name from the server (`building` / `key` / `ticket` / `user` / `shield`). */
  icon?: string
  /** Server-selected primary entry (solid button, first row) of the login page. */
  primary?: boolean
}

/** Enabled login methods for this deployment (web only). */
export async function listAuthProviders(): Promise<AuthProvider[]> {
  const res = await request<{ providers?: AuthProvider[] }>('/api/auth/providers')
  return Array.isArray(res.providers) ? res.providers : []
}

/** Start a redirect login; the caller navigates to `authorize_url`. */
export async function startProviderLogin(
  providerId: string
): Promise<{ authorize_url: string }> {
  return await request<{ authorize_url: string }>(
    `/api/auth/login/start?provider=${encodeURIComponent(providerId)}`,
    { method: 'POST' }
  )
}

export interface LocalPasswordChallenge {
  captchaId: string
  imageSvg: string
}

/** `login/start` for `local_password`: issues the captcha challenge only. */
export async function requestLocalPasswordChallenge(
  providerId = 'local_password'
): Promise<LocalPasswordChallenge> {
  const res = await request<{
    captcha?: { captchaId?: string; imageSvg?: string }
  }>(`/api/auth/login/start?provider=${encodeURIComponent(providerId)}`, {
    method: 'POST'
  })
  const captcha = res.captcha
  if (!captcha?.captchaId || !captcha.imageSvg) {
    throw new Error('local_password_challenge_missing')
  }
  return { captchaId: captcha.captchaId, imageSvg: captcha.imageSvg }
}

/** `login/finish` for `local_password`: credentials in, session out. */
export async function localPasswordLogin(
  body: { username: string; password: string; captchaId: string; captcha: string },
  providerId = 'local_password'
): Promise<PlatformSessionView> {
  return await request<PlatformSessionView>(
    `/api/auth/login/finish?provider=${encodeURIComponent(providerId)}`,
    { method: 'POST', body: JSON.stringify(body) }
  )
}

export async function getPlatformSession(): Promise<PlatformSessionView> {
  return await request<PlatformSessionView>('/api/platform/session')
}

/** 当前平台账户信息（余额条）：服务端用浏览器会话凭据代调控制面 `/auth/me`。 */
export async function getPlatformMe(): Promise<PlatformMe> {
  return await request<PlatformMe>('/api/platform/me')
}

export async function openPlatformLogin(): Promise<void> {
  const res = await request<{ authorize_url: string }>('/api/auth/login/start', { method: 'POST' })
  // Redirect the browser away to the platform OAuth page; code after this
  // never runs. The SPA is reloaded by the server's callback redirect.
  window.location.href = res.authorize_url
}

export async function cancelPlatformLogin(): Promise<void> {
  // Web login is a browser redirect flow; there is no in-process loopback
  // listener to cancel. Users close the OAuth browser tab to abort.
}

export async function refreshPlatformSession(): Promise<PlatformSessionView> {
  return await request<PlatformSessionView>('/api/auth/refresh', { method: 'POST' })
}

export async function logoutPlatform(): Promise<void> {
  await request('/api/auth/logout', { method: 'POST' })
}

export async function loadPlatformSessionFromKeyring(): Promise<boolean> {
  // pointer-server: login is per-browser (HttpOnly cookie), not global auth.dat.
  const s = await refreshPlatformSession()
  return s.logged_in
}

export type TokenUsageListItem = import('./tauri').TokenUsageListItem
export type TokenUsageListResult = import('./tauri').TokenUsageListResult

export async function listTokenUsage(
  from?: string,
  to?: string
): Promise<TokenUsageListResult> {
  const params = new URLSearchParams()
  if (from) params.set('from', from)
  if (to) params.set('to', to)
  const qs = params.toString()
  return await request<TokenUsageListResult>(`/api/token-usage${qs ? `?${qs}` : ''}`)
}

type StreamHandler = (e: StreamEvent) => void
type StreamGapHandler = (reason: string) => void

type SharedStream = {
  handlers: Set<StreamHandler>
  gapHandlers: Set<StreamGapHandler>
  abort: AbortController | null
  connectGeneration: number
  stopped: boolean
}

/** One live SSE per conversation id — chat + console share `global`. */
const sharedStreams = new Map<string, SharedStream>()

/**
 * Subscribe to chat SSE. `onGap(reason)` fires when the browser must catch up
 * (broadcast lag, reconnect after drop, 502/504) — missed frames are not replayed.
 *
 * Multiple subscribers for the same `conversationId` share one fetch (workspace
 * console used to open a second `/api/chat/global/stream`, reset the ready flag,
 * and wait up to 15s behind a buffering Vite proxy).
 *
 * Resolves after the first successful SSE open (or timeout) so callers do not
 * POST /api/chat while the broadcast still has zero receivers.
 */
export async function onStream(
  handler: StreamHandler,
  conversationId = 'global',
  onGap?: StreamGapHandler
): Promise<() => void> {
  let shared = sharedStreams.get(conversationId)
  if (!shared) {
    shared = {
      handlers: new Set(),
      gapHandlers: new Set(),
      abort: null,
      connectGeneration: 0,
      stopped: false
    }
    sharedStreams.set(conversationId, shared)
    startSharedStream(conversationId, shared)
  }

  shared.handlers.add(handler)
  if (onGap) shared.gapHandlers.add(onGap)

  await waitForChatStreamReady(15_000)

  return () => {
    shared!.handlers.delete(handler)
    if (onGap) shared!.gapHandlers.delete(onGap)
    if (shared!.handlers.size > 0) return
    // Last subscriber left — tear down the shared connection.
    shared!.stopped = true
    sharedStreams.delete(conversationId)
    if (conversationId === 'global' || sharedStreams.size === 0) {
      setChatStreamReady(false)
    }
    shared!.abort?.abort()
  }
}

function startSharedStream(conversationId: string, shared: SharedStream) {
  const notifyGap = (reason: string) => {
    console.warn('[stream] SSE gap — client should resync', { reason, conversationId })
    for (const gap of [...shared.gapHandlers]) {
      try {
        gap(reason)
      } catch (err) {
        console.error('[stream] onGap handler failed', err)
      }
    }
  }

  const dispatchEvent = (event: StreamEvent) => {
    for (const h of [...shared.handlers]) {
      try {
        h(event)
      } catch (err) {
        console.error('[stream] handler failed', err)
      }
    }
  }

  const parseSseChunk = (chunk: string) => {
    let eventName = 'message'
    const dataLines: string[] = []
    for (const line of chunk.split('\n')) {
      if (line.startsWith('event:')) {
        eventName = line.slice(6).trim()
      } else if (line.startsWith('data:')) {
        dataLines.push(line.slice(5).trimStart())
      }
    }
    if (eventName === 'resync') {
      notifyGap('server_lagged')
      return
    }
    if (eventName === 'keep-alive' || eventName === 'ping') return
    if (eventName !== 'message' || dataLines.length === 0) return
    const payload = dataLines.join('\n')
    if (!payload) return
    dispatchEvent(JSON.parse(payload) as StreamEvent)
  }

  const connect = async () => {
    if (shared.stopped) return
    const gen = ++shared.connectGeneration
    shared.abort = new AbortController()
    // Reconnect only: never clear ready on the first open — a second subscriber
    // (console) joins the shared stream and must not bounce the ready latch.
    if (gen > 1) setChatStreamReady(false)
    try {
      const res = await fetch(
        `${WEB_API_BASE}/api/chat/${encodeURIComponent(conversationId)}/stream`,
        {
          credentials: 'include',
          signal: shared.abort.signal,
          headers: { Accept: 'text/event-stream' }
        }
      )
      if (!res.ok || !res.body) {
        // 502/504 from nginx while the long-poll is open — always resync;
        // chat may already be `generating` even if no SSE frame arrived yet.
        throw new Error(`stream ${res.status}`)
      }
      console.info('[stream] SSE connected', { conversationId, generation: gen })
      setChatStreamReady(true)
      const reader = res.body.getReader()
      const decoder = new TextDecoder()
      let buffer = ''
      let receivedFrames = false
      while (!shared.stopped) {
        const { done, value } = await reader.read()
        if (done) break
        buffer += decoder.decode(value, { stream: true })
        const parts = buffer.split('\n\n')
        buffer = parts.pop() ?? ''
        for (const part of parts) {
          if (!part.trim()) continue
          receivedFrames = true
          parseSseChunk(part)
        }
      }
      setChatStreamReady(false)
      if (!shared.stopped && gen === shared.connectGeneration) {
        // Proxy idle timeout / upstream close — catch up even if only keep-alives
        // were seen (Done may have been lost while the body stayed open).
        notifyGap(receivedFrames ? 'stream_ended' : 'stream_ended_idle')
        await new Promise(resolve => window.setTimeout(resolve, 1000))
        if (!shared.stopped) void connect()
      }
    } catch (e) {
      setChatStreamReady(false)
      if (shared.stopped || (e instanceof DOMException && e.name === 'AbortError')) return
      const msg = e instanceof Error ? e.message : String(e)
      console.warn('[stream] SSE error, reconnecting', msg)
      // Always resync: generating can be set via POST /api/chat before any SSE frame.
      notifyGap(/stream 50[234]/.test(msg) ? 'stream_gateway_error' : 'stream_error')
      await new Promise(resolve => window.setTimeout(resolve, 1500))
      if (!shared.stopped) void connect()
    }
  }

  void connect()
}

/** True once the web SSE body is open (receivers exist for stream broadcast). */
let chatStreamReady = false
const chatStreamReadyWaiters: Array<() => void> = []

function setChatStreamReady(ready: boolean) {
  chatStreamReady = ready
  if (!ready) return
  const waiters = chatStreamReadyWaiters.splice(0, chatStreamReadyWaiters.length)
  for (const resolve of waiters) resolve()
}

/**
 * Wait until the global chat SSE is connected (or timeout).
 * New chats can POST /api/chat before the first SSE open; with zero receivers
 * the server drops frames and the reply only appears after refresh.
 */
export function waitForChatStreamReady(timeoutMs = 12_000): Promise<void> {
  if (chatStreamReady) return Promise.resolve()
  return new Promise(resolve => {
    const timer = window.setTimeout(() => {
      const idx = chatStreamReadyWaiters.indexOf(onReady)
      if (idx >= 0) chatStreamReadyWaiters.splice(idx, 1)
      console.warn('[stream] waitForChatStreamReady timed out', { timeoutMs })
      resolve()
    }, timeoutMs)
    const onReady = () => {
      window.clearTimeout(timer)
      resolve()
    }
    chatStreamReadyWaiters.push(onReady)
  })
}

// ---- Phase 5/6: automation (cron jobs + webhook token) ----

export async function getDispatcherQueueSnapshot(): Promise<
  import('../types/automation').RunQueueSnapshot
> {
  return await request('/api/dispatcher/queue')
}

export async function listCronJobs(): Promise<CronJob[]> {
  return await request<CronJob[]>('/api/cron-jobs')
}

export async function listCronDeliveryTargets(): Promise<CronDeliveryTarget[]> {
  return await request<CronDeliveryTarget[]>('/api/cron-jobs/delivery-targets')
}

export async function createCronJob(input: CreateCronJobInput): Promise<CronJob> {
  return await request<CronJob>('/api/cron-jobs', {
    method: 'POST',
    body: JSON.stringify(input)
  })
}

export async function updateCronJob(
  jobId: string,
  input: UpdateCronJobInput
): Promise<CronJob> {
  return await request<CronJob>(
    `/api/cron-jobs/${encodeURIComponent(jobId)}`,
    { method: 'PATCH', body: JSON.stringify(input) }
  )
}

export async function deleteCronJob(jobId: string): Promise<boolean> {
  // 204 → undefined; treat as success.
  await request<void>(`/api/cron-jobs/${encodeURIComponent(jobId)}`, {
    method: 'DELETE'
  })
  return true
}

export async function getWebhookConfig(): Promise<WebhookConfig> {
  return await request<WebhookConfig>('/api/webhooks/config')
}

export async function setWebhookSourceToken(
  src: string,
  token: string,
  authHeaderName?: string | null,
  sessionMode?: import('../types/automation').WebhookSessionMode
): Promise<WebhookConfig> {
  return await request<WebhookConfig>('/api/webhooks/config', {
    method: 'POST',
    body: JSON.stringify({ src, token, authHeaderName, sessionMode })
  })
}

export async function patchWebhookSource(
  src: string,
  patch: { sessionMode?: import('../types/automation').WebhookSessionMode }
): Promise<WebhookConfig> {
  return await request<WebhookConfig>(`/api/webhooks/config/${encodeURIComponent(src)}`, {
    method: 'PATCH',
    body: JSON.stringify(patch)
  })
}

export async function clearWebhookSourceToken(src: string): Promise<boolean> {
  await request<void>(`/api/webhooks/config/${encodeURIComponent(src)}`, { method: 'DELETE' })
  return true
}

export async function clearWebhookLegacyToken(): Promise<boolean> {
  await request<void>('/api/webhooks/config/legacy', { method: 'DELETE' })
  return true
}

export async function revealWebhookSourceToken(
  src: string
): Promise<import('../types/automation').WebhookTokenReveal> {
  return await request<import('../types/automation').WebhookTokenReveal>(
    `/api/webhooks/config/${encodeURIComponent(src)}/token`
  )
}

/** 企业下发插件目录（含未安装项）：读本地目录缓存，不联网。 */
export async function listOrgPlugins(): Promise<import('../types/plugin').OrgPluginView[]> {
  return await request<import('../types/plugin').OrgPluginView[]>('/api/plugins/org')
}

/** 未下载企业插件的详情预览（后端解析 zip，不安装；下载包可能较慢）。 */
export async function previewOrgPlugin(
  slug: string
): Promise<import('../types/plugin').OrgPluginPreview> {
  return await request<import('../types/plugin').OrgPluginPreview>(
    `/api/plugins/org/${encodeURIComponent(slug)}/preview`,
    { timeoutMs: 60_000 }
  )
}

/** 按需安装一个企业插件（下载并落盘，安装后后端会重扫插件目录）。 */
export async function installOrgPlugin(slug: string): Promise<void> {
  await request<void>(`/api/plugins/org/${encodeURIComponent(slug)}/install`, {
    method: 'POST',
    timeoutMs: 120_000
  })
}
