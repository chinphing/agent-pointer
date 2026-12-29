import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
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
  EffectiveSkillIds,
  ToolDef,
  UserSettings,
  WorktreeInfo
} from '../types/chat'
import type {
  CronJob,
  CreateCronJobInput,
  CronDeliveryTarget,
  UpdateCronJobInput,
  WebhookConfig,
  WebhookTokenReveal
} from '../types/automation'

export const STREAM_EVENT = 'chat://stream'

export interface SendChatPayload {
  conversationId: string
  messages: ChatMessage[]
  agentSkillState?: Record<string, Record<string, 'on' | 'off'>>
  toolRoundsUsed?: number
  workspaceRoot?: string
  leadAgentId?: string
  performanceMode?: PerformanceMode
}

export async function sendChat(payload: SendChatPayload): Promise<string> {
  return await invoke<string>('send_chat', { payload })
}

export async function cancelChat(
  conversationId: string,
  options?: { cancelBackgroundJobs?: boolean }
): Promise<void> {
  await invoke('cancel_chat', {
    conversationId,
    cancelBackgroundJobs: options?.cancelBackgroundJobs ?? true,
  })
}

export async function cancelBackgroundJobs(
  conversationId: string,
  jobIds?: string[]
): Promise<string[]> {
  return await invoke<string[]>('cancel_background_jobs', {
    conversationId,
    jobIds: jobIds?.length ? jobIds : null,
  })
}

export async function listWorkspaceDirectory(
  workspaceRoot: string,
  relativePath?: string,
  conversationId?: string
): Promise<import('./api').WorkspaceEntry[]> {
  return await invoke('list_workspace_directory', {
    conversationId: conversationId ?? null,
    workspaceRoot,
    relativePath: relativePath ?? null
  })
}

export async function searchWorkspaceEntries(
  workspaceRoot: string,
  query: string,
  limit?: number,
  conversationId?: string
): Promise<import('./api').WorkspaceEntry[]> {
  return await invoke('search_workspace_entries', {
    conversationId: conversationId ?? null,
    workspaceRoot,
    query,
    limit: limit ?? null
  })
}

export async function readWorkspaceFile(
  workspaceRoot: string,
  relativePath: string,
  conversationId?: string
): Promise<import('./api').WorkspaceFilePreview> {
  return await invoke('read_workspace_file', {
    conversationId: conversationId ?? null,
    workspaceRoot,
    relativePath
  })
}

export async function deleteWorkspacePath(
  workspaceRoot: string,
  relativePath: string,
  conversationId?: string
): Promise<void> {
  await invoke('delete_workspace_path', {
    conversationId: conversationId ?? null,
    workspaceRoot,
    relativePath
  })
}

export interface SandboxDesktop {
  url: string
  /** websockify 的 WS 地址，面板内 noVNC 用。老镜像没有，为 null。 */
  wsUrl: string | null
  password: string | null
}

export async function getSandboxDesktop(
  workspaceRoot: string,
  conversationId?: string
): Promise<SandboxDesktop | null> {
  return await invoke('get_sandbox_desktop', {
    conversationId: conversationId ?? null,
    workspaceRoot
  })
}

export async function setSandboxDesktopActive(
  conversationId: string,
  active: boolean
): Promise<void> {
  await invoke('set_sandbox_desktop_active', { conversationId, active })
}

/** 改容器桌面分辨率（容器内 `xrandr --fb`，与网页端同一份实现）。 */
export async function setSandboxDesktopSize(
  conversationId: string,
  width: number,
  height: number
): Promise<void> {
  await invoke('set_sandbox_desktop_size', {
    conversationId,
    width: Math.floor(width),
    height: Math.floor(height)
  })
}

/** 读容器剪贴板（UTF-8）。空剪贴板返回空串。 */
export async function getSandboxDesktopClipboard(conversationId: string): Promise<string> {
  return await invoke('get_sandbox_desktop_clipboard', { conversationId })
}

/** 写容器剪贴板（UTF-8）。文本走 stdin，不拼命令行。 */
export async function setSandboxDesktopClipboard(
  conversationId: string,
  text: string
): Promise<void> {
  await invoke('set_sandbox_desktop_clipboard', { conversationId, text })
}

export async function openSandboxDesktop(
  workspaceRoot: string,
  conversationId?: string
): Promise<string | null> {
  return await invoke('open_sandbox_desktop', {
    conversationId: conversationId ?? null,
    workspaceRoot
  })
}

export async function getWorkspaceGitStatus(
  workspaceRoot: string,
  conversationId?: string
): Promise<import('./api').GitStatusResponse> {
  return await invoke('get_workspace_git_status', {
    conversationId: conversationId ?? null,
    workspaceRoot
  })
}

export async function getWorkspaceGitDiff(
  workspaceRoot: string,
  relativePath: string,
  status?: string,
  conversationId?: string
): Promise<import('./api').GitDiff> {
  return await invoke('get_workspace_git_diff', {
    conversationId: conversationId ?? null,
    workspaceRoot,
    relativePath,
    status: status || null
  })
}

export async function getTurnFileDiff(
  conversationId: string,
  turnId: string,
  workspaceRoot: string,
  path: string
): Promise<import('./api').TurnFileDiff> {
  return await invoke('get_turn_file_diff', {
    conversationId,
    turnId,
    workspaceRoot,
    path
  })
}

export async function listTurnFileChanges(
  conversationId: string,
  turnIds: string[]
): Promise<import('./api').TurnFileChangesForTurn[]> {
  return await invoke('list_turn_file_changes', {
    conversationId,
    turnIds
  })
}

export async function saveTurnFileChanges(
  conversationId: string,
  turnId: string,
  files: import('./api').TurnFileChangeEntry[]
): Promise<void> {
  await invoke('save_turn_file_changes', {
    conversationId,
    turnId,
    files
  })
}

export async function createConsoleSession(
  input: import('./api').ConsoleSessionCreateInput
): Promise<import('./api').ConsoleSessionInfo> {
  return await invoke<import('./api').ConsoleSessionInfo>('create_console_session', {
    workspaceRoot: input.workspaceRoot,
    conversationId: input.conversationId,
    cwd: input.cwd,
    cols: input.cols,
    rows: input.rows
  })
}

export async function writeConsoleSession(sessionId: string, data: string): Promise<void> {
  await invoke('write_console_session', { sessionId, data })
}

export async function resizeConsoleSession(sessionId: string, cols: number, rows: number): Promise<void> {
  await invoke('resize_console_session', { sessionId, cols, rows })
}

export async function closeConsoleSession(sessionId: string): Promise<boolean> {
  return await invoke<boolean>('close_console_session', { sessionId })
}

export async function abortTerminalCommand(
  conversationId: string,
  toolCallId?: string
): Promise<boolean> {
  return await invoke<boolean>('abort_terminal_command', {
    conversationId,
    toolCallId: toolCallId ?? null
  })
}

export async function approveToolCall(
  conversationId: string,
  toolCallId: string,
  approved: boolean
): Promise<void> {
  await invoke('approve_tool_call', { conversationId, toolCallId, approved })
}

export async function submitAskUser(
  conversationId: string,
  toolCallId: string,
  selected: string[],
  files: import('./askUser').AskUserFile[] = []
): Promise<void> {
  await invoke('submit_ask_user', { conversationId, toolCallId, selected, files })
}

export async function submitTerminalInput(requestId: string, text: string): Promise<void> {
  await invoke('submit_terminal_input', { requestId, text })
}

export async function dismissTerminalInput(requestId: string): Promise<void> {
  await invoke('dismiss_terminal_input', { requestId })
}

export async function getSettings(): Promise<EffectiveSettingsView> {
  return await invoke<EffectiveSettingsView>('get_settings')
}

export async function updateDebugSessionSettings(
  settings: DebugSessionSettings
): Promise<DebugSessionSettings> {
  return await invoke<DebugSessionSettings>('update_debug_session_settings', { settings })
}

export async function updateUserSettings(user: UserSettings): Promise<EffectiveSettingsView> {
  return await invoke<EffectiveSettingsView>('update_user_settings', { user })
}

export async function updatePlatformSettings(platform: PlatformSettings): Promise<EffectiveSettingsView> {
  return await invoke<EffectiveSettingsView>('update_platform_settings', { platform })
}

export async function setApiKey(key: string): Promise<void> {
  await invoke('set_api_key', { apiKey: key })
}

export async function clearApiKey(): Promise<void> {
  await invoke('clear_api_key')
}

export async function testConnection(): Promise<{ ok: boolean; latencyMs: number; message: string }> {
  try {
    const ms = await invoke<number>('test_connection')
    return { ok: true, latencyMs: Number(ms), message: '连接成功' }
  } catch (e: any) {
    return { ok: false, latencyMs: 0, message: String(e?.message || e) }
  }
}

export async function listSkills(): Promise<SkillDef[]> {
  return await invoke<SkillDef[]>('list_skills')
}

export async function reloadSkillMeta(): Promise<SkillDef[]> {
  return await invoke<SkillDef[]>('reload_skill_meta')
}

/** 某 agent 的最终技能启用列表（后端解析，UI 与运行时同源）。 */
export async function getEffectiveSkillIds(agentId: string): Promise<EffectiveSkillIds> {
  return await invoke<EffectiveSkillIds>('get_effective_skill_ids', { agentId })
}

export async function getConversationSummons(conversationId: string): Promise<SessionSummons> {
  return await invoke<SessionSummons>('get_conversation_summons', { conversationId })
}

export async function setConversationSummons(
  conversationId: string,
  summons: SessionSummons
): Promise<SessionSummons> {
  return await invoke<SessionSummons>('set_conversation_summons', { conversationId, summons })
}

export async function listAvailableOrgSkills(): Promise<
  import('../types/chat').AvailableOrgSkill[]
> {
  return await invoke<import('../types/chat').AvailableOrgSkill[]>('list_available_org_skills')
}

/** 按需查询若干平台技能键是否已落盘（下载轮询用；只读内存注册表，不重扫）。 */
export async function getOrgSkillInstallStatus(
  keys: string[]
): Promise<import('../types/chat').OrgSkillInstallStatus[]> {
  return await invoke<import('../types/chat').OrgSkillInstallStatus[]>(
    'org_skill_install_status',
    { keys }
  )
}

/** 刷新企业技能 / 插件目录元数据缓存（只拉元数据，不下载包）。 */
export async function refreshOrgCatalog(): Promise<void> {
  await invoke('refresh_org_catalog')
}

/** 设置页技能详情正文：读 `SKILL.md`（未安装且无缓存时返回空正文）。 */
export async function getSkillDetailContent(
  key: string
): Promise<import('../types/chat').SkillDetailContent> {
  return await invoke<import('../types/chat').SkillDetailContent>('skill_detail_content', { key })
}

/** 管理端配置的推荐位（技能 / 专家，有序 slug 列表；读本地缓存，不联网）。 */
export async function getOrgRecommendations(): Promise<
  import('../types/chat').OrgRecommendations
> {
  return await invoke<import('../types/chat').OrgRecommendations>('get_org_recommendations')
}

export async function importSkillZip(file: File): Promise<SkillImportResult> {
  const data = Array.from(new Uint8Array(await file.arrayBuffer()))
  return await invoke<SkillImportResult>('import_skill_zip', { zipData: data })
}

export async function probeExternalSkills(): Promise<ExternalSkillsProbeResult> {
  return await invoke<ExternalSkillsProbeResult>('probe_external_skills')
}

export async function importExternalSkills(sourceIds: string[]): Promise<SkillImportResult> {
  return await invoke<SkillImportResult>('import_external_skills', { sourceIds })
}

export async function dismissExternalSkillsPrompt(): Promise<void> {
  await invoke('dismiss_external_skills_prompt')
}

export async function listPlugins(): Promise<PluginView[]> {
  return await invoke<PluginView[]>('list_plugins')
}

export async function enablePlugin(pluginId: string): Promise<PluginView> {
  return await invoke<PluginView>('enable_plugin', { pluginId })
}

export async function disablePlugin(pluginId: string): Promise<PluginView> {
  return await invoke<PluginView>('disable_plugin', { pluginId })
}

export async function uninstallPlugin(pluginId: string): Promise<void> {
  await invoke('uninstall_plugin', { pluginId })
}

export async function importPlugin(source: string): Promise<ImportReport[]> {
  return await invoke<ImportReport[]>('import_plugin', { source })
}

export async function importPluginZip(file: File): Promise<ImportReport[]> {
  // 直接传 Uint8Array（Tauri 反序列化为 Vec<u8>），避免转 number[] 的内存放大。
  const data = new Uint8Array(await file.arrayBuffer())
  return await invoke<ImportReport[]>('import_plugin_zip', { zipData: data })
}

export async function discoverPlugins(dir: string): Promise<DiscoveredPlugin[]> {
  return await invoke<DiscoveredPlugin[]>('discover_plugins', { dir })
}

export async function probeExternalPlugins(): Promise<ExternalPluginsProbeResult> {
  return await invoke<ExternalPluginsProbeResult>('probe_external_plugins')
}

export async function importExternalPlugin(sourceId: string): Promise<ImportReport> {
  return await invoke<ImportReport>('import_external_plugin', { sourceId })
}

export async function listMcpServers(): Promise<GlobalMcpView> {
  return await invoke<GlobalMcpView>('list_mcp_servers')
}

export async function saveMcpServers(servers: McpServerDecl[]): Promise<GlobalMcpView> {
  return await invoke<GlobalMcpView>('save_mcp_servers', { servers })
}

export async function reloadMcpServers(): Promise<GlobalMcpView> {
  return await invoke<GlobalMcpView>('reload_mcp_servers')
}

export async function restartMcpServer(): Promise<GlobalMcpView> {
  return await invoke<GlobalMcpView>('restart_mcp_server')
}

// ---- Connectors ----

export async function listConnectors(): Promise<ConnectorView[]> {
  return await invoke<ConnectorView[]>('list_connectors')
}

/** 单个连接器详情：列表只返回元数据，技能名 / 工具名打开详情时按需读取。 */
export async function getConnector(connectorId: string): Promise<ConnectorView> {
  return await invoke<ConnectorView>('get_connector', { connectorId })
}

/** 重新扫描连接器包目录：运行中新导入的包重扫后才会出现在列表里。返回扫描到的数量。 */
export async function rescanConnectors(): Promise<number> {
  return await invoke<number>('rescan_connectors')
}

export async function enableConnector(connectorId: string): Promise<ConnectorView> {
  return await invoke<ConnectorView>('enable_connector', { connectorId })
}

export async function disableConnector(connectorId: string): Promise<ConnectorView> {
  return await invoke<ConnectorView>('disable_connector', { connectorId })
}

/** 解绑连接器：撤销远端授权并清除本地凭据。 */
export async function unbindConnector(connectorId: string): Promise<ConnectorView> {
  return await invoke<ConnectorView>('unbind_connector', { connectorId })
}

export async function authorizeConnector(connectorId: string): Promise<ConnectorAuthorizeStart> {
  return await invoke<ConnectorAuthorizeStart>('authorize_connector', { connectorId })
}

/** token 连接器：保存 token-schema 字段并自动启用。 */
export async function saveConnectorToken(
  connectorId: string,
  values: Record<string, string>
): Promise<ConnectorView> {
  return await invoke<ConnectorView>('save_connector_token', { connectorId, values })
}

/** token 连接器：清除本机凭据并禁用。 */
export async function clearConnectorToken(connectorId: string): Promise<ConnectorView> {
  return await invoke<ConnectorView>('clear_connector_token', { connectorId })
}

export async function connectorCliStatus(connectorId: string): Promise<ConnectorCliStatusView> {
  return await invoke<ConnectorCliStatusView>('connector_cli_status', { connectorId })
}

export async function connectorCliInstall(connectorId: string): Promise<ConnectorCliActionStarted> {
  return await invoke<ConnectorCliActionStarted>('connector_cli_install', { connectorId })
}

export async function connectorCliAuth(connectorId: string): Promise<ConnectorCliActionStarted> {
  return await invoke<ConnectorCliActionStarted>('connector_cli_auth', { connectorId })
}

export async function connectorCliAuthCancel(
  connectorId: string
): Promise<ConnectorCliActionStarted> {
  return await invoke<ConnectorCliActionStarted>('connector_cli_auth_cancel', { connectorId })
}

export async function connectorCliInstallCancel(
  connectorId: string
): Promise<ConnectorCliActionStarted> {
  return await invoke<ConnectorCliActionStarted>('connector_cli_install_cancel', { connectorId })
}

export async function connectorCliLogout(connectorId: string): Promise<ConnectorCliCommandResult> {
  return await invoke<ConnectorCliCommandResult>('connector_cli_logout', { connectorId })
}

export async function listConnectorMarket(): Promise<ConnectorMarketCatalog> {
  return await invoke<ConnectorMarketCatalog>('connector_market_catalog')
}

export async function installConnectorFromMarket(slug: string): Promise<ConnectorView> {
  return await invoke<ConnectorView>('connector_market_install', { slug })
}

export async function connectorMarketAvatarPath(slug: string): Promise<string | null> {
  return await invoke<string | null>('connector_market_avatar', { slug })
}

export async function skillOrgAvatarPath(slug: string): Promise<string | null> {
  return await invoke<string | null>('skill_org_avatar', { slug })
}

export async function orgPluginAvatarPath(slug: string): Promise<string | null> {
  return await invoke<string | null>('org_plugin_avatar', { slug })
}

export async function importConnectorLocal(path: string): Promise<ConnectorView> {
  return await invoke<ConnectorView>('connector_import_local', { path })
}

export async function listTools(): Promise<ToolDef[]> {

  return await invoke<ToolDef[]>('list_tools')
}

export async function listAgents(): Promise<AgentDef[]> {
  return await invoke<AgentDef[]>('list_agents')
}

export async function getTaskBoardSnapshot(
  conversationId: string,
  taskId?: string
): Promise<import('../types/chat').TaskBoardDocument> {
  return await invoke('get_task_board_snapshot', { conversationId, taskId: taskId ?? null })
}

export async function previewComputerAnnotatedScreen(conversationId: string): Promise<ComputerAnnotatedPreview> {
  return await invoke<ComputerAnnotatedPreview>('preview_computer_annotated_screen', { conversationId })
}

export async function previewComputerRoundScreen(relPath: string): Promise<ComputerAnnotatedPreview> {
  return await invoke<ComputerAnnotatedPreview>('preview_computer_round_screen', { relPath })
}

export async function previewChatMedia(
  storageRelPath: string,
  conversationId?: string | null
): Promise<ChatMediaPreview> {
  return await invoke<ChatMediaPreview>('preview_chat_media', {
    storageRelPath,
    conversationId: conversationId?.trim() || null
  })
}

export async function getChatMediaLocalPath(
  storageRelPath: string,
  conversationId?: string | null
): Promise<string> {
  return await invoke<string>('get_chat_media_local_path', {
    storageRelPath,
    conversationId: conversationId?.trim() || null
  })
}

export async function previewMediaRef(
  mediaRef: string,
  conversationId?: string | null
): Promise<ChatMediaPreview> {
  return await invoke<ChatMediaPreview>('preview_media_ref', {
    mediaRef,
    conversationId: conversationId?.trim() || null
  })
}

export async function saveChatAttachment(
  payload: import('./api').SaveChatAttachmentPayload,
  onProgress?: (p: import('./api').AttachmentUploadProgress) => void,
  options?: { signal?: AbortSignal; onRetry?: (attempt: number) => void }
): Promise<string> {
  if (options?.signal?.aborted) {
    throw new Error('上传已取消')
  }
  const sourcePath = payload.sourcePath?.trim()
  if (sourcePath) {
    onProgress?.({ loaded: 0, total: 1, percent: 0 })
    const rel = await invoke<string>('save_chat_attachment_from_path', {
      conversationId: payload.conversationId,
      path: sourcePath,
      fileName: payload.fileName?.trim() || null
    })
    if (options?.signal?.aborted) {
      throw new Error('上传已取消')
    }
    onProgress?.({ loaded: 1, total: 1, percent: 100 })
    return rel
  }
  const b64 = payload.contentBase64?.trim()
  if (!b64) {
    throw new Error('desktop saveChatAttachment requires contentBase64 or sourcePath')
  }
  onProgress?.({ loaded: 0, total: 1, percent: 0 })
  const rel = await invoke<string>('save_chat_attachment', {
    conversationId: payload.conversationId,
    attachmentId: payload.attachmentId,
    contentBase64: b64,
    fileName: payload.fileName
  })
  if (options?.signal?.aborted) {
    throw new Error('上传已取消')
  }
  onProgress?.({ loaded: 1, total: 1, percent: 100 })
  return rel
}

export async function listComputerMonitors(): Promise<ComputerMonitor[]> {
  return await invoke<ComputerMonitor[]>('list_computer_monitors')
}

export async function setComputerCompactChrome(compact: boolean): Promise<void> {
  await invoke('set_computer_compact_chrome', { compact })
}

export async function beginComputerCompactWindow(): Promise<void> {
  await invoke('begin_computer_compact_window')
}

export async function restoreComputerCompactWindowNative(): Promise<void> {
  await invoke('restore_computer_compact_window')
}

export async function placeComputerCompactWindow(
  width: number,
  height: number,
  margin: number
): Promise<void> {
  await invoke('place_computer_compact_window', { width, height, margin })
}

export async function reapplyWindowChrome(): Promise<void> {
  await invoke('reapply_window_chrome')
}

export async function setComputerConversationMonitor(conversationId: string, monitorId: string | null): Promise<void> {
  await invoke('set_computer_conversation_monitor', {
    conversationId,
    monitorId: monitorId === '' ? null : monitorId
  })
}

export async function confirmComputerMonitorPick(conversationId: string): Promise<void> {
  await invoke('confirm_computer_monitor_pick', { conversationId })
}

export async function cancelComputerMonitorPick(conversationId: string): Promise<void> {
  await invoke('cancel_computer_monitor_pick', { conversationId })
}

export type { MacosComputerPermissionsStatus } from '../types/macosPermissions'

export async function getMacosComputerPermissions(): Promise<import('../types/macosPermissions').MacosComputerPermissionsStatus> {
  return await invoke('get_macos_computer_permissions')
}

/** Register current process in Screen Recording settings (call when permission wizard opens). */
export async function registerMacosScreenRecordingAccess(): Promise<void> {
  await invoke('register_macos_screen_recording_access')
}

export type MacosPermissionDragKind = 'screenRecording' | 'accessibility'

export async function openMacosComputerPermissionSettings(kind: MacosPermissionDragKind): Promise<void> {
  await invoke('open_macos_computer_permission_settings', { kind })
}

export async function beginMacosPermissionDragFlow(kind: MacosPermissionDragKind): Promise<void> {
  await invoke('begin_macos_permission_drag_flow', { kind })
}

export async function dismissMacosPermissionDragGuide(): Promise<void> {
  await invoke('dismiss_macos_permission_drag_guide')
}

export async function loadConversations(): Promise<Conversation[]> {
  return await invoke<Conversation[]>('load_conversations')
}

/** Cursor-paginated meta-only list (no messages). Sort: pinned DESC, updatedAt DESC, id DESC. */
export async function loadConversationMetas(
  cursor: ConversationCursor | null,
  limit = 50
): Promise<ConversationMetaPage> {
  const items = await invoke<ConversationMeta[]>('load_conversation_metas', {
    cursorUpdatedAt: cursor?.updatedAt ?? null,
    cursorId: cursor?.id ?? null,
    limit
  })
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
  return await invoke<ConversationMeta | null>('load_conversation_meta', { conversationId })
}

export async function loadProjects(cursor: ProjectCursor | null, limit = 20): Promise<ProjectPage> {
  return await invoke<ProjectPage>('load_projects', {
    cursorLastActivityAt: cursor?.lastActivityAt ?? null, cursorId: cursor?.id ?? null, limit
  })
}

export async function loadSidebarProjects(): Promise<Project[]> {
  return await invoke<Project[]>('load_sidebar_projects')
}

export async function loadProject(projectId: string): Promise<Project | null> {
  return await invoke<Project | null>('load_project', { projectId })
}

export async function loadProjectConversationMetas(
  projectId: string, cursor: ConversationCursor | null, limit = 20
): Promise<ConversationMetaPage> {
  const items = await invoke<ConversationMeta[]>('load_project_conversation_metas', {
    projectId, cursorUpdatedAt: cursor?.updatedAt ?? null, cursorId: cursor?.id ?? null, limit
  })
  return {
    items,
    nextCursor: items.length === limit && items.length
      ? { updatedAt: items[items.length - 1]!.updatedAt, id: items[items.length - 1]!.id }
      : null
  }
}

export async function createProject(name: string, workspaceRoot: string): Promise<ProjectCreationResult> {
  return await invoke<ProjectCreationResult>('create_project', { name, workspaceRoot })
}

/** Create a managed git worktree for a conversation (base defaults to HEAD). */
export async function createWorktree(
  conversationId: string,
  sourceWorkspaceRoot?: string,
  base?: string
): Promise<ManagedWorktree> {
  return await invoke<ManagedWorktree>('worktree_create', {
    conversationId,
    sourceWorkspaceRoot: sourceWorkspaceRoot?.trim() || null,
    base: base ?? null
  })
}

/** Describe a workspace when it is a linked worktree; null for a main checkout. */
export async function inspectWorktree(
  workspaceRoot: string,
  conversationId?: string | null
): Promise<WorktreeInfo | null> {
  return await invoke<WorktreeInfo | null>('worktree_inspect', {
    workspaceRoot,
    conversationId: conversationId?.trim() || null
  })
}

export async function getWorkspacePolicy(): Promise<import('../types/chat').WorkspacePolicy> {
  return await invoke('workspace_policy')
}

export async function listWorkspaceChooserDirs(
  parent?: string,
  conversationId?: string
): Promise<import('../types/chat').WorkspaceListResult> {
  return await invoke('workspace_list_dirs', { parent: parent ?? null, conversationId: conversationId ?? null })
}

export async function createWorkspaceChooserDir(
  parent: string,
  name: string,
  conversationId?: string
): Promise<import('../types/chat').WorkspaceChooserEntry> {
  return await invoke('workspace_create_dir', {
    parent,
    name,
    conversationId: conversationId ?? null
  })
}

export async function selectWorkspacePath(
  path: string,
  conversationId?: string
): Promise<import('../types/chat').WorkspaceSelectResult> {
  return await invoke('workspace_select', { path, conversationId: conversationId ?? null })
}

export async function createDirectory(parentPath: string, name: string): Promise<string> {
  return await invoke<string>('create_directory', { parentPath, name })
}

export async function updateProject(
  id: string, patch: Partial<Pick<Project, 'name' | 'workspaceRoot' | 'isPinned' | 'isArchived'>>
): Promise<Project> {
  return await invoke<Project>('update_project', {
    id, name: patch.name, workspaceRoot: patch.workspaceRoot,
    isPinned: patch.isPinned, isArchived: patch.isArchived
  })
}

export async function deleteProject(id: string): Promise<void> {
  await invoke('delete_project', { id })
}

export async function searchConversations(
  query: string,
  limit = 50
): Promise<ConversationSearchHit[]> {
  return await invoke<ConversationSearchHit[]>('search_conversations', { query, limit })
}

export async function listConversationSearchMatches(
  conversationId: string,
  query: string
): Promise<import('../types/chat').ConversationSearchMatch[]> {
  return await invoke('list_conversation_search_matches', { conversationId, query })
}

export async function listConversationOutline(
  conversationId: string
): Promise<import('../types/chat').ConversationOutlineItem[]> {
  return await invoke('list_conversation_outline', { conversationId })
}

export async function setMessageMilestone(
  conversationId: string,
  messageId: string,
  milestone: boolean
): Promise<void> {
  await invoke('set_message_milestone', { conversationId, messageId, milestone })
}

export async function loadConversationMessages(conversationId: string): Promise<ChatMessage[]> {
  return await invoke<ChatMessage[]>('load_conversation_messages', { conversationId })
}

export async function loadConversationMessage(
  conversationId: string,
  messageId: string
): Promise<ChatMessage | null> {
  const id = messageId.trim()
  if (!conversationId.trim() || !id) {
    console.warn('[tauri] loadConversationMessage skipped: empty id', conversationId, messageId)
    return null
  }
  return await invoke<ChatMessage | null>('load_conversation_message', {
    conversationId,
    messageId: id
  })
}

export async function loadConversationMessagesPage(
  conversationId: string,
  opts?: import('./api').LoadConversationMessagesPageOpts
): Promise<import('./api').ConversationMessagePage> {
  return await invoke('load_conversation_messages_page', {
    conversationId,
    opts: {
      limitTurns: opts?.limitTurns ?? 8,
      beforePosition: opts?.beforePosition,
      afterPosition: opts?.afterPosition,
      aroundMessageId: opts?.aroundMessageId,
      includeScopedSubMessages: opts?.includeScopedSubMessages ?? false
    }
  })
}

export async function loadScopedSubMessagesForTrace(
  conversationId: string,
  opts: import('./api').LoadScopedSubMessagesOpts
): Promise<import('../types/chat').ChatMessage[]> {
  return await invoke('load_scoped_sub_messages_for_trace', {
    conversationId,
    args: {
      anchorMessageId: opts.anchorMessageId,
      traceId: opts.traceId ?? '',
      agentInstanceId: opts.agentInstanceId
    }
  })
}

/** One finished turn from the legacy localStorage blob. */
export interface TurnElapsedBackfillEntry {
  conversationId: string
  messageId: string
  elapsedMs: number
}

/** Counts only — the backend never echoes message ids. */
export interface TurnElapsedBackfillReport {
  received: number
  updated: number
  skipped: number
  alreadyDone: boolean
  durationMs: number
}

/**
 * One-shot migration of `pointer.chat.turn-elapsed.v1` into the
 * `messages.turn_elapsed_ms` column. Idempotent on the backend.
 */
export async function backfillTurnElapsed(
  entries: TurnElapsedBackfillEntry[]
): Promise<TurnElapsedBackfillReport> {
  return await invoke<TurnElapsedBackfillReport>('backfill_turn_elapsed', { entries })
}

export async function saveConversationMeta(metas: ConversationMeta[]): Promise<void> {
  await invoke('save_conversation_meta', { metas })
}

export async function deleteConversation(conversationId: string): Promise<void> {
  await invoke('delete_conversation', { conversationId })
}

export async function appendConversationMessages(
  conversationId: string,
  messages: ChatMessage[]
): Promise<AppendedMessageRow[]> {
  return await invoke<AppendedMessageRow[]>('append_conversation_messages', { conversationId, messages })
}

export async function deleteConversationMessages(
  conversationId: string,
  messageIds: string[]
): Promise<number> {
  return await invoke<number>('delete_conversation_messages', { conversationId, messageIds })
}

export async function onStream(
  handler: (e: StreamEvent) => void,
  _conversationId?: string,
  _onGap?: (reason: string) => void
): Promise<UnlistenFn> {
  // Desktop emits every event over the Tauri channel (no SSE lag / replay gap).
  return await listen<StreamEvent>(STREAM_EVENT, ev => handler(ev.payload))
}

/** Desktop has no SSE connect race — always ready. */
export async function waitForChatStreamReady(_timeoutMs?: number): Promise<void> {}

export async function revealInFinder(
  path: string,
  conversationId?: string | null,
  workspaceRoot?: string | null
): Promise<void> {
  // 命令线程没有会话绑定：带上会话 id / 工作区根，后端按面板同一口径重放环境。
  await invoke('reveal_in_finder', {
    path,
    conversationId: conversationId?.trim() || null,
    workspaceRoot: workspaceRoot?.trim() || null
  })
}

export async function openPathWithDefaultApp(path: string): Promise<void> {
  await invoke('open_path_with_default_app', { path })
}

export async function openChatMedia(storageRelPath: string): Promise<void> {
  await invoke('open_chat_media', { storageRelPath })
}

export async function getLocalFileSize(path: string): Promise<number> {
  return await invoke<number>('get_local_file_size', { path })
}

/**
 * 附件是原位引用，文件可能已经不在了。批量问一次，别一个附件一次往返。
 * 返回**不存在**的那些路径（后端按 `is_file()` 判）。
 */
export async function missingLocalPaths(paths: string[]): Promise<string[]> {
  if (!paths.length) return []
  return await invoke<string[]>('missing_local_paths', { paths })
}

export async function readLocalFileForAttachment(
  path: string
): Promise<import('./api').LocalFileAttachmentPayload> {
  const raw = await invoke<{
    file_name: string
    mime_type: string
    size_bytes: number
    content_base64: string
  }>('read_local_file_for_attachment', { path })
  return {
    fileName: raw.file_name,
    mimeType: raw.mime_type,
    sizeBytes: raw.size_bytes,
    contentBase64: raw.content_base64
  }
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

export async function getPlatformSession(): Promise<PlatformSessionView> {
  return await invoke<PlatformSessionView>('get_platform_session')
}

/** Mirror of the web server's `/api/auth/mode`. */
export async function getAuthMode(): Promise<'platform' | 'standalone'> {
  return await invoke<'platform' | 'standalone'>('get_auth_mode')
}

export async function openPlatformLogin(): Promise<PlatformSessionView> {
  return await invoke<PlatformSessionView>('open_platform_login')
}

export async function cancelPlatformLogin(): Promise<void> {
  await invoke('cancel_platform_login')
}

export async function refreshPlatformSession(): Promise<PlatformSessionView> {
  return await invoke<PlatformSessionView>('refresh_platform_session')
}

export async function logoutPlatform(): Promise<void> {
  await invoke('logout_platform')
}

export async function loadPlatformSessionPersisted(): Promise<boolean> {
  return await invoke<boolean>('load_platform_session_persisted')
}

export async function loadPlatformSessionFromKeyring(): Promise<boolean> {
  return await invoke<boolean>('load_platform_session_from_keyring')
}

export interface TokenUsageListItem {
  runId: string
  conversationId: string
  agentInstanceId: string
  agentRoleId?: string | null
  modelName: string
  promptTokens: number
  completionTokens: number
  thinkingTokens: number
  cachedTokens: number
  totalTokens: number
  llmRounds: number
  billingMode: string
  unitCount: number
  source: string
  reportStatus: string
  createdAt: string
  updatedAt: string
}

export interface TokenUsageListResult {
  items: TokenUsageListItem[]
  totalTokens: number
  totalPromptTokens: number
  totalCompletionTokens: number
}

export async function listTokenUsage(
  from?: string,
  to?: string
): Promise<TokenUsageListResult> {
  return await invoke<TokenUsageListResult>('list_token_usage', {
    from: from ?? null,
    to: to ?? null
  })
}

// ---- Phase 5/6: automation (cron jobs + webhook token) ----

export async function getDispatcherQueueSnapshot(): Promise<
  import('../types/automation').RunQueueSnapshot
> {
  return await invoke('get_dispatcher_queue_snapshot')
}

export async function listCronJobs(): Promise<CronJob[]> {
  return await invoke<CronJob[]>('list_cron_jobs')
}

export async function listCronDeliveryTargets(): Promise<CronDeliveryTarget[]> {
  return await invoke<CronDeliveryTarget[]>('list_cron_delivery_targets')
}

export async function createCronJob(input: CreateCronJobInput): Promise<CronJob> {
  // Tauri command args are received as a camelCase struct on the Rust side
  // (`CreateCronJobArgs`); invoke passes the object through unchanged.
  return await invoke<CronJob>('create_cron_job', { args: input })
}

export async function updateCronJob(
  jobId: string,
  input: UpdateCronJobInput
): Promise<CronJob> {
  return await invoke<CronJob>('update_cron_job', { jobId, args: input })
}

export async function deleteCronJob(jobId: string): Promise<boolean> {
  return await invoke<boolean>('delete_cron_job', { jobId })
}

export async function getWebhookConfig(): Promise<WebhookConfig> {
  return await invoke<WebhookConfig>('get_webhook_config')
}

export async function setWebhookSourceToken(
  src: string,
  token: string,
  authHeaderName?: string | null,
  sessionMode?: import('../types/automation').WebhookSessionMode
): Promise<WebhookConfig> {
  return await invoke<WebhookConfig>('set_webhook_source_token', {
    src,
    token,
    authHeaderName,
    sessionMode
  })
}

export async function patchWebhookSource(
  src: string,
  patch: { sessionMode?: import('../types/automation').WebhookSessionMode }
): Promise<WebhookConfig> {
  return await invoke<WebhookConfig>('patch_webhook_source', {
    src,
    sessionMode: patch.sessionMode
  })
}

export async function clearWebhookSourceToken(src: string): Promise<boolean> {
  return await invoke<boolean>('clear_webhook_source_token', { src })
}

export async function clearWebhookLegacyToken(): Promise<boolean> {
  return await invoke<boolean>('clear_webhook_legacy_token')
}

export async function revealWebhookSourceToken(
  src: string
): Promise<WebhookTokenReveal> {
  return await invoke<WebhookTokenReveal>('reveal_webhook_source_token', { src })
}

export async function listOrgPlugins(): Promise<import('../types/plugin').OrgPluginView[]> {
  return await invoke<import('../types/plugin').OrgPluginView[]>('list_org_plugins')
}

export async function previewOrgPlugin(
  slug: string
): Promise<import('../types/plugin').OrgPluginPreview> {
  return await invoke<import('../types/plugin').OrgPluginPreview>('preview_org_plugin', { slug })
}

export async function installOrgPlugin(slug: string): Promise<void> {
  await invoke('install_org_plugin', { slug })
}
