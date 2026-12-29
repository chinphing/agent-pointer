import type { UnlistenFn } from '@tauri-apps/api/event'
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
  ProjectCreationResult,
  ProjectCursor,
  ProjectPage,
  ConversationSearchHit,
  DebugSessionSettings,
  EffectiveSettingsView,
  ManagedWorktree,
  PlatformSettings,
  SkillDef,
  SkillImportResult,
  StreamEvent,
  ToolDef,
  UserSettings,
  WorktreeInfo
} from '../types/chat'

import * as tauriApi from './tauri'
import * as webApi from './web'
import { isTauriRuntime } from './runtime'

export interface SaveChatAttachmentPayload {
  conversationId: string
  attachmentId: string
  fileName: string
  /** Desktop invoke / legacy: base64 wire. Prefer `file` on web or `sourcePath` on desktop. */
  contentBase64?: string
  /** Web: raw file for multipart/form-data upload. */
  file?: File
  /** Desktop: absolute local path — host copies into sandbox (no base64 IPC). */
  sourcePath?: string
}

export type AttachmentUploadProgress = {
  loaded: number
  total: number
  percent: number
}

export interface LocalFileAttachmentPayload {
  fileName: string
  mimeType: string
  sizeBytes: number
  contentBase64: string
}

/** Options for turn-windowed conversation message loads. */
export type LoadConversationMessagesPageOpts = {
  limitTurns?: number
  beforePosition?: number
  afterPosition?: number
  aroundMessageId?: string
  /** Default false: UI hydrate omits scoped sub-agent rows (stub + expand-on-demand). */
  includeScopedSubMessages?: boolean
}

export type LoadScopedSubMessagesOpts = {
  anchorMessageId: string
  /** Legacy; optional when `agentInstanceId` is set. */
  traceId?: string
  agentInstanceId?: string
}

/** Turn-windowed message page from SQLite (UI hydrate only). */
export type ConversationMessagePage = {
  messages: ChatMessage[]
  /** SQLite `position` of each message in `messages` (parallel array; wire-only). */
  positions?: number[]
  hasMoreOlder: boolean
  hasMoreNewer: boolean
  oldestPosition: number | null
  newestPosition: number | null
  messageCount: number
  /** Scoped rows by SpawnId; only when `includeScopedSubMessages` is true. */
  scoped?: Record<string, ChatMessage[]>
}

/** One row touched by `append_conversation_messages` (wire-only). */
export type AppendedMessageRow = {
  messageId: string
  position: number
  /** `false` when the row was already on disk and only its position is reported. */
  appended?: boolean
}

/** Default user-turn window for first paint / load-more / around. */
export const DEFAULT_MESSAGE_PAGE_TURNS = 8

export interface WorkspaceEntry {
  name: string
  path: string
  kind: 'file' | 'directory' | 'symlink'
  sizeBytes?: number
}

export interface WorkspaceFilePreview {
  path: string
  content?: string
  sizeBytes: number
  truncated: boolean
  binary: boolean
}

export interface GitChange {
  path: string
  status: string
  staged: boolean
  originalPath?: string
}

export interface GitDiff {
  path: string
  /** `unstaged` | `staged` | `untracked` */
  mode: string
  diffLines: Array<{
    type: 'unchanged' | 'del' | 'ins' | 'collapse'
    text: string
    hidden?: string[]
  }>
  diffStats: { adds?: number; dels?: number }
}

export interface TurnFileDiff {
  path: string
  /** Workspace-relative path computed by the backend; absent on older servers. */
  relPath?: string
  baselineMissing: boolean
  created: boolean
  diffLines: Array<{
    type: 'unchanged' | 'del' | 'ins' | 'collapse'
    text: string
    hidden?: string[]
  }>
  diffStats: { adds?: number; dels?: number }
}

export interface TurnFileChangeEntry {
  path: string
  /** Workspace-relative path computed by the backend; absent on legacy rows. */
  relPath?: string
  kind: string
  adds: number
  dels: number
}

export interface TurnFileChangesForTurn {
  turnId: string
  files: TurnFileChangeEntry[]
}

export type GitErrorCode = 'not_repository' | 'git_not_installed' | 'command_failed'

export interface GitErrorInfo {
  code: GitErrorCode
  message: string
}

export interface GitStatusResponse {
  changes: GitChange[]
  error?: GitErrorInfo
  /** Current branch name (absent when detached / not a repository). */
  branch?: string
}

export interface SendChatPayload {
  conversationId: string
  messages: ChatMessage[]
  agentSkillState?: Record<string, Record<string, 'on' | 'off'>>
  /** Cumulative single-agent tool rounds before this send. */
  toolRoundsUsed?: number
  /** Per-conversation workspace root for this run. */
  workspaceRoot?: string
  /** Session lead worker for this run (`single` mode). */
  leadAgentId?: string
  /** Per-conversation performance tier override (Composer picker); unset = global default. */
  performanceMode?: PerformanceMode
}

export interface ConsoleSessionInfo {
  id: string
  workspaceRoot: string
  conversationId: string
  cwd: string
  label: string
}

export interface ConsoleSessionCreateInput {
  workspaceRoot: string
  conversationId: string
  cwd?: string
  cols: number
  rows: number
}

export interface RuntimeApi {
  sendChat(payload: SendChatPayload): Promise<string | void>
  cancelChat(
    conversationId: string,
    options?: { cancelBackgroundJobs?: boolean }
  ): Promise<void>
  /** Cancel background jobs by id; omit jobIds = all in conversation. Does not stop the lead turn. */
  cancelBackgroundJobs(conversationId: string, jobIds?: string[]): Promise<string[]>
  listWorkspaceDirectory(
    workspaceRoot: string,
    relativePath?: string,
    conversationId?: string
  ): Promise<WorkspaceEntry[]>
  searchWorkspaceEntries(
    workspaceRoot: string,
    query: string,
    limit?: number,
    conversationId?: string
  ): Promise<WorkspaceEntry[]>
  readWorkspaceFile(
    workspaceRoot: string,
    relativePath: string,
    conversationId?: string
  ): Promise<WorkspaceFilePreview>
  deleteWorkspacePath(
    workspaceRoot: string,
    relativePath: string,
    conversationId?: string
  ): Promise<void>
  getSandboxDesktop(
    workspaceRoot: string,
    conversationId?: string
  ): Promise<{
    url: string
    wsUrl: string | null
    password: string | null
  } | null>
  setSandboxDesktopActive(conversationId: string, active: boolean): Promise<void>
  /**
   * 改容器桌面分辨率（服务端在容器里跑 `xrandr --fb WxH`，x11vnc 广播给 noVNC）。
   * 尺寸由服务端钳制，超出 Xvfb 上限会被夹到 1920×1080。
   */
  setSandboxDesktopSize(
    conversationId: string,
    width: number,
    height: number
  ): Promise<void>
  /** 容器剪贴板（UTF-8）：RFB 只支持 Latin-1，中文必须走这条。 */
  getSandboxDesktopClipboard(conversationId: string): Promise<string>
  setSandboxDesktopClipboard(conversationId: string, text: string): Promise<void>
  openSandboxDesktop(workspaceRoot: string, conversationId?: string): Promise<string | null>
  getWorkspaceGitStatus(workspaceRoot: string, conversationId?: string): Promise<GitStatusResponse>
  getWorkspaceGitDiff(
    workspaceRoot: string,
    relativePath: string,
    status?: string,
    conversationId?: string
  ): Promise<GitDiff>
  getTurnFileDiff(
    conversationId: string,
    turnId: string,
    workspaceRoot: string,
    path: string
  ): Promise<TurnFileDiff>
  listTurnFileChanges(
    conversationId: string,
    turnIds: string[]
  ): Promise<TurnFileChangesForTurn[]>
  saveTurnFileChanges(
    conversationId: string,
    turnId: string,
    files: TurnFileChangeEntry[]
  ): Promise<void>
  /** Stops only the in-flight `terminal` subprocess; the chat turn continues. */
  abortTerminalCommand(conversationId: string, toolCallId?: string): Promise<boolean>
  createConsoleSession(input: ConsoleSessionCreateInput): Promise<ConsoleSessionInfo>
  writeConsoleSession(sessionId: string, data: string): Promise<void>
  resizeConsoleSession(sessionId: string, cols: number, rows: number): Promise<void>
  closeConsoleSession(sessionId: string): Promise<boolean>
  approveToolCall(conversationId: string, toolCallId: string, approved: boolean): Promise<void>
  submitAskUser(
    conversationId: string,
    toolCallId: string,
    selected: string[],
    files?: import('./askUser').AskUserFile[]
  ): Promise<void>
  submitTerminalInput(requestId: string, text: string): Promise<void>
  dismissTerminalInput(requestId: string): Promise<void>
  getSettings(): Promise<EffectiveSettingsView>
  updateDebugSessionSettings(settings: DebugSessionSettings): Promise<DebugSessionSettings>
  updateUserSettings(user: UserSettings): Promise<EffectiveSettingsView>
  updatePlatformSettings(platform: PlatformSettings): Promise<EffectiveSettingsView>
  setApiKey(key: string): Promise<void>
  clearApiKey(): Promise<void>
  testConnection(): Promise<{ ok: boolean; latencyMs: number; message: string }>
  /** 会话级召唤状态（专家插件已落库，技能选择为内存态一次性引用）。 */
  getConversationSummons(conversationId: string): Promise<import('../types/chat').SessionSummons>
  /** 写入会话级召唤；空召唤等价清除。 */
  setConversationSummons(
    conversationId: string,
    summons: import('../types/chat').SessionSummons
  ): Promise<import('../types/chat').SessionSummons>
  listSkills(): Promise<SkillDef[]>
  reloadSkillMeta(): Promise<SkillDef[]>
  /** 企业目录里还没下载的平台技能（设置页「可启用」区）。 */
  listAvailableOrgSkills(): Promise<import('../types/chat').AvailableOrgSkill[]>
  /** 按需查询若干平台技能键是否已落盘（下载轮询用；只读内存注册表，不重扫）。 */
  getOrgSkillInstallStatus(
    keys: string[]
  ): Promise<import('../types/chat').OrgSkillInstallStatus[]>
  /** 刷新企业技能 / 插件目录元数据缓存（只拉元数据，不下载包）。 */
  refreshOrgCatalog(): Promise<void>
  /** 设置页技能详情正文：读 `SKILL.md`（未安装且无缓存时返回空正文）。 */
  getSkillDetailContent(key: string): Promise<import('../types/chat').SkillDetailContent>
  /** 管理端配置的推荐位（技能 / 专家，有序 slug 列表；读本地缓存，不联网）。 */
  getOrgRecommendations(): Promise<import('../types/chat').OrgRecommendations>
  /** 某 agent 的最终技能启用列表（后端解析，UI 与运行时同源）。 */
  getEffectiveSkillIds(agentId: string): Promise<import('../types/chat').EffectiveSkillIds>
  importSkillZip(file: File): Promise<SkillImportResult>
  probeExternalSkills(): Promise<import('../types/chat').ExternalSkillsProbeResult>
  importExternalSkills(sourceIds: string[]): Promise<SkillImportResult>
  dismissExternalSkillsPrompt(): Promise<void>
  listPlugins(): Promise<import('../types/plugin').PluginView[]>
  /** 企业下发的插件目录（含未安装的）。 */
  listOrgPlugins(): Promise<import('../types/plugin').OrgPluginView[]>
  /** 未下载企业插件的详情预览（从包内 manifest / SKILL.md 解析，不安装）。 */
  previewOrgPlugin(slug: string): Promise<import('../types/plugin').OrgPluginPreview>
  /** 按需安装一个企业插件（`optional` 的走这里）。 */
  installOrgPlugin(slug: string): Promise<void>
  enablePlugin(pluginId: string): Promise<import('../types/plugin').PluginView>
  disablePlugin(pluginId: string): Promise<import('../types/plugin').PluginView>
  uninstallPlugin(pluginId: string): Promise<void>
  importPlugin(source: string): Promise<import('../types/plugin').ImportReport[]>
  /** 上传 zip 文件导入插件（web：/api/plugins/import-zip；desktop：读文件字节后调用）。 */
  importPluginZip(file: File): Promise<import('../types/plugin').ImportReport[]>
  discoverPlugins(dir: string): Promise<import('../types/plugin').DiscoveredPlugin[]>
  probeExternalPlugins(): Promise<import('../types/plugin').ExternalPluginsProbeResult>
  importExternalPlugin(sourceId: string): Promise<import('../types/plugin').ImportReport>
  listMcpServers(): Promise<import('../types/mcp').GlobalMcpView>
  saveMcpServers(servers: import('../types/mcp').McpServerDecl[]): Promise<import('../types/mcp').GlobalMcpView>
  reloadMcpServers(): Promise<import('../types/mcp').GlobalMcpView>
  restartMcpServer(): Promise<import('../types/mcp').GlobalMcpView>
  listConnectors(): Promise<import('../types/connector').ConnectorView[]>
  /** 单个连接器详情（技能名 / 工具名按需读取）。 */
  getConnector(connectorId: string): Promise<import('../types/connector').ConnectorView>
  /** 重新扫描连接器包目录，返回扫描到的数量。 */
  rescanConnectors(): Promise<number>
  enableConnector(connectorId: string): Promise<import('../types/connector').ConnectorView>
  disableConnector(connectorId: string): Promise<import('../types/connector').ConnectorView>
  unbindConnector(connectorId: string): Promise<import('../types/connector').ConnectorView>
  authorizeConnector(connectorId: string): Promise<import('../types/connector').ConnectorAuthorizeStart>
  saveConnectorToken(
    connectorId: string,
    values: Record<string, string>
  ): Promise<import('../types/connector').ConnectorView>
  clearConnectorToken(connectorId: string): Promise<import('../types/connector').ConnectorView>
  connectorCliStatus(connectorId: string): Promise<import('../types/connector').ConnectorCliStatusView>
  connectorCliInstall(connectorId: string): Promise<import('../types/connector').ConnectorCliActionStarted>
  connectorCliAuth(connectorId: string): Promise<import('../types/connector').ConnectorCliActionStarted>
  connectorCliAuthCancel(connectorId: string): Promise<import('../types/connector').ConnectorCliActionStarted>
  connectorCliInstallCancel(connectorId: string): Promise<import('../types/connector').ConnectorCliActionStarted>
  connectorCliLogout(connectorId: string): Promise<import('../types/connector').ConnectorCliCommandResult>
  listConnectorMarket(): Promise<import('../types/connector').ConnectorMarketCatalog>
  installConnectorFromMarket(slug: string): Promise<import('../types/connector').ConnectorView>
  /** 市场头像：桌面端返回本地缓存路径（无头像返回 null）；Web 端返回本地头像路由。 */
  connectorMarketAvatarPath(slug: string): Promise<string | null>
  /** 企业技能（未安装项）头像：口径同 connectorMarketAvatarPath。 */
  skillOrgAvatarPath(slug: string): Promise<string | null>
  /** 企业插件（未安装项）头像：口径同 connectorMarketAvatarPath。 */
  orgPluginAvatarPath(slug: string): Promise<string | null>
  importConnectorLocal(path: string): Promise<import('../types/connector').ConnectorView>
  listTools(): Promise<ToolDef[]>
  listAgents(): Promise<AgentDef[]>
  getTaskBoardSnapshot(conversationId: string, taskId?: string): Promise<import('../types/chat').TaskBoardDocument>
  previewComputerAnnotatedScreen(conversationId: string): Promise<ComputerAnnotatedPreview>
  previewComputerRoundScreen(relPath: string): Promise<ComputerAnnotatedPreview>
  previewChatMedia(storageRelPath: string, conversationId?: string | null): Promise<ChatMediaPreview>
  getChatMediaLocalPath?(storageRelPath: string, conversationId?: string | null): Promise<string>
  previewMediaRef(mediaRef: string, conversationId?: string | null): Promise<ChatMediaPreview>
  saveChatAttachment(
    payload: SaveChatAttachmentPayload,
    onProgress?: (p: AttachmentUploadProgress) => void,
    options?: { signal?: AbortSignal; onRetry?: (attempt: number) => void }
  ): Promise<string>
  listComputerMonitors(): Promise<ComputerMonitor[]>
  setComputerCompactChrome(compact: boolean): Promise<void>
  beginComputerCompactWindow(): Promise<void>
  restoreComputerCompactWindowNative(): Promise<void>
  placeComputerCompactWindow(width: number, height: number, margin: number): Promise<void>
  reapplyWindowChrome(): Promise<void>
  setComputerConversationMonitor(conversationId: string, monitorId: string | null): Promise<void>
  confirmComputerMonitorPick(conversationId: string): Promise<void>
  cancelComputerMonitorPick(conversationId: string): Promise<void>
  getMacosComputerPermissions?(): Promise<import('../types/macosPermissions').MacosComputerPermissionsStatus>
  openMacosComputerPermissionSettings?(kind: import('./tauri').MacosPermissionDragKind): Promise<void>
  beginMacosPermissionDragFlow?(kind: import('./tauri').MacosPermissionDragKind): Promise<void>
  dismissMacosPermissionDragGuide?(): Promise<void>

  loadConversations(): Promise<Conversation[]>
  /** Cursor-paginated meta-only list (no messages). Sort: updatedAt DESC, id DESC. */
  loadConversationMetas(cursor: ConversationCursor | null, limit?: number): Promise<ConversationMetaPage>
  /** Single meta by id; null when missing or outside the caller's list scope. */
  loadConversationMeta(conversationId: string): Promise<ConversationMeta | null>
  loadProjects(cursor: ProjectCursor | null, limit?: number): Promise<ProjectPage>
  loadSidebarProjects(): Promise<Project[]>
  loadProject(projectId: string): Promise<Project | null>
  loadProjectConversationMetas(projectId: string, cursor: ConversationCursor | null, limit?: number): Promise<ConversationMetaPage>
  createProject(name: string, workspaceRoot: string): Promise<ProjectCreationResult>
  /** Create a managed worktree for a conversation, based on the source HEAD. */
  createWorktree(conversationId: string, sourceWorkspaceRoot?: string, base?: string): Promise<ManagedWorktree>
  /** Describe the workspace when it is a linked worktree; null for a main checkout. */
  inspectWorktree(workspaceRoot: string, conversationId?: string | null): Promise<WorktreeInfo | null>
  createDirectory(parentPath: string, name: string): Promise<string>
  getWorkspacePolicy(): Promise<import('../types/chat').WorkspacePolicy>
  listWorkspaceChooserDirs(parent?: string, conversationId?: string): Promise<import('../types/chat').WorkspaceListResult>
  createWorkspaceChooserDir(parent: string, name: string, conversationId?: string): Promise<import('../types/chat').WorkspaceChooserEntry>
  selectWorkspacePath(path: string, conversationId?: string): Promise<import('../types/chat').WorkspaceSelectResult>
  updateProject(id: string, patch: Partial<Pick<Project, 'name' | 'workspaceRoot' | 'isPinned' | 'isArchived'>>): Promise<Project>
  deleteProject(id: string): Promise<void>
  searchConversations(query: string, limit?: number): Promise<ConversationSearchHit[]>
  listConversationSearchMatches(
    conversationId: string,
    query: string
  ): Promise<import('../types/chat').ConversationSearchMatch[]>
  listConversationOutline(conversationId: string): Promise<import('../types/chat').ConversationOutlineItem[]>
  setMessageMilestone(conversationId: string, messageId: string, milestone: boolean): Promise<void>
  loadConversationMessages(conversationId: string): Promise<ChatMessage[]>
  /** One transcript row. Null when the id is not on disk yet. */
  loadConversationMessage(conversationId: string, messageId: string): Promise<ChatMessage | null>
  /** Turn-windowed hydrate (tail / before / around). Prefer this over full load for UI. */
  loadConversationMessagesPage(
    conversationId: string,
    opts?: LoadConversationMessagesPageOpts
  ): Promise<ConversationMessagePage>
  loadScopedSubMessagesForTrace(
    conversationId: string,
    opts: LoadScopedSubMessagesOpts
  ): Promise<ChatMessage[]>
  revealInFinder(path: string, conversationId?: string | null, workspaceRoot?: string | null): Promise<void>
  openPathWithDefaultApp(path: string): Promise<void>
  openChatMedia(storageRelPath: string): Promise<void>
  readLocalFileForAttachment(path: string): Promise<LocalFileAttachmentPayload>
  saveConversationMeta(metas: ConversationMeta[]): Promise<void>
  deleteConversation(conversationId: string): Promise<void>
  appendConversationMessages(
    conversationId: string,
    messages: ChatMessage[]
  ): Promise<AppendedMessageRow[]>
  deleteConversationMessages(conversationId: string, messageIds: string[]): Promise<number>
  onStream(
    handler: (e: StreamEvent) => void,
    conversationId?: string,
    onGap?: (reason: string) => void
  ): Promise<UnlistenFn>

  // ---- Phase 5/6: automation (cron jobs + webhook token) ----
  listCronJobs(): Promise<import('../types/automation').CronJob[]>
  listCronDeliveryTargets(): Promise<import('../types/automation').CronDeliveryTarget[]>
  createCronJob(input: import('../types/automation').CreateCronJobInput): Promise<import('../types/automation').CronJob>
  updateCronJob(jobId: string, input: import('../types/automation').UpdateCronJobInput): Promise<import('../types/automation').CronJob>
  deleteCronJob(jobId: string): Promise<boolean>
  getWebhookConfig(): Promise<import('../types/automation').WebhookConfig>
  setWebhookSourceToken(
    src: string,
    token: string,
    authHeaderName?: string | null,
    sessionMode?: import('../types/automation').WebhookSessionMode
  ): Promise<import('../types/automation').WebhookConfig>
  patchWebhookSource(
    src: string,
    patch: { sessionMode?: import('../types/automation').WebhookSessionMode }
  ): Promise<import('../types/automation').WebhookConfig>
  clearWebhookSourceToken(src: string): Promise<boolean>
  clearWebhookLegacyToken(): Promise<boolean>
  revealWebhookSourceToken(src: string): Promise<import('../types/automation').WebhookTokenReveal>
  getDispatcherQueueSnapshot(): Promise<import('../types/automation').RunQueueSnapshot>
}

export const api: RuntimeApi = isTauriRuntime() ? tauriApi : webApi

export const sendChat = api.sendChat
export const cancelChat = api.cancelChat
export const cancelBackgroundJobs = api.cancelBackgroundJobs
export const listWorkspaceDirectory = api.listWorkspaceDirectory
export const searchWorkspaceEntries = api.searchWorkspaceEntries
export const readWorkspaceFile = api.readWorkspaceFile
export const deleteWorkspacePath = api.deleteWorkspacePath
export const getSandboxDesktop = api.getSandboxDesktop
export const setSandboxDesktopActive = api.setSandboxDesktopActive
export const setSandboxDesktopSize = api.setSandboxDesktopSize
export const getSandboxDesktopClipboard = api.getSandboxDesktopClipboard
export const setSandboxDesktopClipboard = api.setSandboxDesktopClipboard
export const openSandboxDesktop = api.openSandboxDesktop
export const getWorkspaceGitStatus = api.getWorkspaceGitStatus
export const getWorkspaceGitDiff = api.getWorkspaceGitDiff
export const getTurnFileDiff = api.getTurnFileDiff
export const listTurnFileChanges = api.listTurnFileChanges
export const saveTurnFileChanges = api.saveTurnFileChanges
export const abortTerminalCommand = api.abortTerminalCommand
export const createConsoleSession = api.createConsoleSession
export const writeConsoleSession = api.writeConsoleSession
export const resizeConsoleSession = api.resizeConsoleSession
export const closeConsoleSession = api.closeConsoleSession
export const approveToolCall = api.approveToolCall
export const submitAskUser = api.submitAskUser
export const submitTerminalInput = api.submitTerminalInput
export const dismissTerminalInput = api.dismissTerminalInput
export const getSettings = api.getSettings
export const updateDebugSessionSettings = api.updateDebugSessionSettings
export const updateUserSettings = api.updateUserSettings
export const updatePlatformSettings = api.updatePlatformSettings
export const setApiKey = api.setApiKey
export const clearApiKey = api.clearApiKey
export const testConnection = api.testConnection
export const getConversationSummons = api.getConversationSummons
export const setConversationSummons = api.setConversationSummons
export const listSkills = api.listSkills
export const reloadSkillMeta = api.reloadSkillMeta
export const listAvailableOrgSkills = api.listAvailableOrgSkills
export const getOrgSkillInstallStatus = api.getOrgSkillInstallStatus
export const refreshOrgCatalog = api.refreshOrgCatalog
export const getSkillDetailContent = api.getSkillDetailContent
export const getOrgRecommendations = api.getOrgRecommendations
export const getEffectiveSkillIds = api.getEffectiveSkillIds
export const importSkillZip = api.importSkillZip
export const probeExternalSkills = api.probeExternalSkills
export const importExternalSkills = api.importExternalSkills
export const dismissExternalSkillsPrompt = api.dismissExternalSkillsPrompt
export const listPlugins = api.listPlugins
export const listOrgPlugins = api.listOrgPlugins
export const previewOrgPlugin = api.previewOrgPlugin
export const installOrgPlugin = api.installOrgPlugin
export const enablePlugin = api.enablePlugin
export const disablePlugin = api.disablePlugin
export const uninstallPlugin = api.uninstallPlugin
export const importPlugin = api.importPlugin
export const importPluginZip = api.importPluginZip
export const discoverPlugins = api.discoverPlugins
export const probeExternalPlugins = api.probeExternalPlugins
export const importExternalPlugin = api.importExternalPlugin
export const listMcpServers = api.listMcpServers
export const saveMcpServers = api.saveMcpServers
export const reloadMcpServers = api.reloadMcpServers
export const restartMcpServer = api.restartMcpServer
export const listConnectors = api.listConnectors
export const getConnector = api.getConnector
export const rescanConnectors = api.rescanConnectors
export const enableConnector = api.enableConnector
export const disableConnector = api.disableConnector
export const unbindConnector = api.unbindConnector
export const authorizeConnector = api.authorizeConnector
export const saveConnectorToken = api.saveConnectorToken
export const clearConnectorToken = api.clearConnectorToken
export const connectorCliStatus = api.connectorCliStatus
export const connectorCliInstall = api.connectorCliInstall
export const connectorCliAuth = api.connectorCliAuth
export const connectorCliAuthCancel = api.connectorCliAuthCancel
export const connectorCliInstallCancel = api.connectorCliInstallCancel
export const connectorCliLogout = api.connectorCliLogout
export const listConnectorMarket = api.listConnectorMarket
export const installConnectorFromMarket = api.installConnectorFromMarket
export const connectorMarketAvatarPath = api.connectorMarketAvatarPath
export const skillOrgAvatarPath = api.skillOrgAvatarPath
export const orgPluginAvatarPath = api.orgPluginAvatarPath
export const importConnectorLocal = api.importConnectorLocal
export const listTools = api.listTools
export const listAgents = api.listAgents
export const getTaskBoardSnapshot = api.getTaskBoardSnapshot
export const previewComputerAnnotatedScreen = api.previewComputerAnnotatedScreen
export const previewComputerRoundScreen = api.previewComputerRoundScreen
export const previewChatMedia = api.previewChatMedia
export const getChatMediaLocalPath = api.getChatMediaLocalPath
export const previewMediaRef = api.previewMediaRef
export const saveChatAttachment = api.saveChatAttachment
export const revealInFinder = api.revealInFinder
export const openPathWithDefaultApp = api.openPathWithDefaultApp
export const openChatMedia = api.openChatMedia
export const downloadChatMedia = isTauriRuntime()
  ? async (_path: string, _fileName?: string, _conversationId?: string | null) => {
      throw new Error('downloadChatMedia is not supported in desktop runtime')
    }
  : webApi.downloadChatMedia
export const downloadChatMediaRef = isTauriRuntime()
  ? async (_ref: string, _fileName?: string, _conversationId?: string | null) => {
      throw new Error('downloadChatMediaRef is not supported in desktop runtime')
    }
  : webApi.downloadChatMediaRef
export const chatMediaDownloadUrl = isTauriRuntime()
  ? (_path: string) => {
      throw new Error('chatMediaDownloadUrl is not supported in desktop runtime')
    }
  : webApi.chatMediaDownloadUrl
export const chatMediaRefDownloadUrl = isTauriRuntime()
  ? (_ref: string, _fileName?: string, _conversationId?: string | null) => {
      throw new Error('chatMediaRefDownloadUrl is not supported in desktop runtime')
    }
  : webApi.chatMediaRefDownloadUrl
export const readLocalFileForAttachment = api.readLocalFileForAttachment
export const listComputerMonitors = api.listComputerMonitors
export const setComputerCompactChrome = api.setComputerCompactChrome
export const beginComputerCompactWindow = api.beginComputerCompactWindow
export const restoreComputerCompactWindowNative = api.restoreComputerCompactWindowNative
export const placeComputerCompactWindow = api.placeComputerCompactWindow
export const reapplyWindowChrome = api.reapplyWindowChrome
export const setComputerConversationMonitor = api.setComputerConversationMonitor
export const confirmComputerMonitorPick = api.confirmComputerMonitorPick
export const cancelComputerMonitorPick = api.cancelComputerMonitorPick

const macosPermsOk = (): import('../types/macosPermissions').MacosComputerPermissionsStatus => ({
  screenRecording: true,
  screenRecordingPreflight: true,
  accessibility: true,
  appBundlePath: '',
  executablePath: '',
  bundleId: '',
  runningFromAppBundle: false
})

export const getMacosComputerPermissions = isTauriRuntime()
  ? tauriApi.getMacosComputerPermissions
  : async () => macosPermsOk()

export const registerMacosScreenRecordingAccess = isTauriRuntime()
  ? tauriApi.registerMacosScreenRecordingAccess
  : async () => {}

export const openMacosComputerPermissionSettings = isTauriRuntime()
  ? tauriApi.openMacosComputerPermissionSettings
  : async () => {}

export const beginMacosPermissionDragFlow = isTauriRuntime()
  ? tauriApi.beginMacosPermissionDragFlow
  : async () => {}

export const dismissMacosPermissionDragGuide = isTauriRuntime()
  ? tauriApi.dismissMacosPermissionDragGuide
  : async () => {}

export const loadConversations = api.loadConversations
export const loadConversationMetas = api.loadConversationMetas
export const loadConversationMeta = api.loadConversationMeta
export const loadProjects = api.loadProjects
export const loadSidebarProjects = api.loadSidebarProjects
export const loadProject = api.loadProject
export const loadProjectConversationMetas = api.loadProjectConversationMetas
export const createProject = api.createProject
export const createWorktree = api.createWorktree
export const inspectWorktree = api.inspectWorktree
export const createDirectory = api.createDirectory
export const getWorkspacePolicy = api.getWorkspacePolicy
export const listWorkspaceChooserDirs = api.listWorkspaceChooserDirs
export const createWorkspaceChooserDir = api.createWorkspaceChooserDir
export const selectWorkspacePath = api.selectWorkspacePath
export const updateProject = api.updateProject
export const deleteProject = api.deleteProject
export const searchConversations = api.searchConversations
export const listConversationSearchMatches = api.listConversationSearchMatches
export const listConversationOutline = api.listConversationOutline
export const setMessageMilestone = api.setMessageMilestone
export const loadConversationMessages = api.loadConversationMessages
export const loadConversationMessagesPage = api.loadConversationMessagesPage
export const loadConversationMessage = api.loadConversationMessage
export const loadScopedSubMessagesForTrace = api.loadScopedSubMessagesForTrace
export const saveConversationMeta = api.saveConversationMeta
export const deleteConversation = api.deleteConversation
export const appendConversationMessages = api.appendConversationMessages
export const deleteConversationMessages = api.deleteConversationMessages
export const onStream = api.onStream
export const waitForChatStreamReady = isTauriRuntime()
  ? tauriApi.waitForChatStreamReady
  : webApi.waitForChatStreamReady

export type PlatformSessionView = import('./tauri').PlatformSessionView
export type AuthMode = import('./web').AuthMode
export type AuthProvider = import('./web').AuthProvider
export type AuthProviderKind = import('./web').AuthProviderKind
export type LocalPasswordChallenge = import('./web').LocalPasswordChallenge

export const getAuthMode = isTauriRuntime() ? tauriApi.getAuthMode : webApi.getAuthMode

/**
 * Login methods come from the web server's provider registry. The desktop keeps
 * its Tauri commands (`openPlatformLogin`), so nothing here changes for it.
 */
export const listAuthProviders = isTauriRuntime()
  ? (async (): Promise<AuthProvider[]> => [])
  : webApi.listAuthProviders
export const startProviderLogin = isTauriRuntime()
  ? (async (_providerId: string): Promise<{ authorize_url: string }> => {
      throw new Error('provider login is only available on pointer-server web')
    })
  : webApi.startProviderLogin
export const requestLocalPasswordChallenge = isTauriRuntime()
  ? (async (_providerId?: string): Promise<LocalPasswordChallenge> => {
      throw new Error('local password login is only available on pointer-server web')
    })
  : webApi.requestLocalPasswordChallenge
export const localPasswordLogin = isTauriRuntime()
  ? (async (
      _body: { username: string; password: string; captchaId: string; captcha: string },
      _providerId?: string
    ): Promise<PlatformSessionView> => {
      throw new Error('local password login is only available on pointer-server web')
    })
  : webApi.localPasswordLogin

export const getPlatformSession = isTauriRuntime()
  ? tauriApi.getPlatformSession
  : webApi.getPlatformSession
export const openPlatformLogin = isTauriRuntime()
  ? tauriApi.openPlatformLogin
  : webApi.openPlatformLogin
export const cancelPlatformLogin = isTauriRuntime()
  ? tauriApi.cancelPlatformLogin
  : webApi.cancelPlatformLogin
export const refreshPlatformSession = isTauriRuntime()
  ? tauriApi.refreshPlatformSession
  : webApi.refreshPlatformSession
export const logoutPlatform = isTauriRuntime()
  ? tauriApi.logoutPlatform
  : webApi.logoutPlatform
export const loadPlatformSessionPersisted = isTauriRuntime()
  ? tauriApi.loadPlatformSessionPersisted
  : webApi.loadPlatformSessionFromKeyring
export const loadPlatformSessionFromKeyring = isTauriRuntime()
  ? tauriApi.loadPlatformSessionFromKeyring
  : webApi.loadPlatformSessionFromKeyring

export type TokenUsageListItem = import('./tauri').TokenUsageListItem
export type TokenUsageListResult = import('./tauri').TokenUsageListResult
export const listTokenUsage = isTauriRuntime()
  ? tauriApi.listTokenUsage
  : webApi.listTokenUsage

// ---- Phase 5/6: automation (cron jobs + webhook token) ----
export const listCronJobs = api.listCronJobs
export const listCronDeliveryTargets = api.listCronDeliveryTargets
export const createCronJob = api.createCronJob
export const updateCronJob = api.updateCronJob
export const deleteCronJob = api.deleteCronJob
export const getWebhookConfig = api.getWebhookConfig
export const setWebhookSourceToken = api.setWebhookSourceToken
export const patchWebhookSource = api.patchWebhookSource
export const clearWebhookSourceToken = api.clearWebhookSourceToken
export const clearWebhookLegacyToken = api.clearWebhookLegacyToken
export const revealWebhookSourceToken = api.revealWebhookSourceToken
export const getDispatcherQueueSnapshot = api.getDispatcherQueueSnapshot
