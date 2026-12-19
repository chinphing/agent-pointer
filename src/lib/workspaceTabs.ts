export type WorkspacePreviewTabKind = 'file' | 'diff' | 'turn-diff'
export type WorkspaceTabCloseAction = 'close' | 'close-others' | 'close-right' | 'close-all'

/** Fixed views pinned to the activity rail (doc tabs live in the tab strip). */
export type WorkspacePrimaryView = 'files' | 'changes' | 'terminal' | 'desktop'

export function isWorkspacePrimaryView(value: string): value is WorkspacePrimaryView {
  return value === 'files' || value === 'changes' || value === 'terminal' || value === 'desktop'
}

/** Rail icon highlighted for the active view; doc tabs map back to their home view. */
export function workspaceRailActiveView(
  activeView: string,
  tabs: readonly { id: string; kind: WorkspacePreviewTabKind }[]
): WorkspacePrimaryView {
  if (isWorkspacePrimaryView(activeView)) return activeView
  const tab = tabs.find(item => item.id === activeView)
  if (tab && tab.kind !== 'file') return 'changes'
  return 'files'
}

/** Lightweight doc-tab descriptor persisted per conversation (content is re-fetched on restore). */
export type PersistedWorkspaceDocTab = {
  id: string
  kind: WorkspacePreviewTabKind
  path: string
  title: string
  conversationId?: string
  turnId?: string
  change?: { path: string; status: string; staged: boolean; originalPath?: string }
}

export type WorkspaceConversationTabsState = {
  activeView: string
  /** View tabs opened in the header tab strip (changes / terminal / desktop); `files` is implicit first. */
  viewTabs?: WorkspacePrimaryView[]
  docTabs: PersistedWorkspaceDocTab[]
}

export const WORKSPACE_TABS_STORAGE_KEY = 'pointer.workspacePanel.tabs.v1'
export const WORKSPACE_TABS_MAX_CONVERSATIONS = 20

function normalizePersistedTab(value: unknown): PersistedWorkspaceDocTab | null {
  if (!value || typeof value !== 'object') return null
  const tab = value as Record<string, unknown>
  if (tab.kind !== 'file' && tab.kind !== 'diff' && tab.kind !== 'turn-diff') return null
  if (typeof tab.id !== 'string' || !tab.id || typeof tab.path !== 'string') return null
  const title = typeof tab.title === 'string' && tab.title
    ? tab.title
    : tab.path.split(/[\\/]/).pop() || tab.path
  const entry: PersistedWorkspaceDocTab = { id: tab.id, kind: tab.kind, path: tab.path, title }
  if (typeof tab.conversationId === 'string') entry.conversationId = tab.conversationId
  if (typeof tab.turnId === 'string') entry.turnId = tab.turnId
  const change = tab.change
  if (change && typeof change === 'object') {
    const row = change as Record<string, unknown>
    if (typeof row.path === 'string' && typeof row.status === 'string') {
      entry.change = {
        path: row.path,
        status: row.status,
        staged: Boolean(row.staged),
        ...(typeof row.originalPath === 'string' ? { originalPath: row.originalPath } : {})
      }
    }
  }
  return entry
}

function normalizeConversationTabsState(value: unknown): WorkspaceConversationTabsState | null {
  if (!value || typeof value !== 'object') return null
  const row = value as Record<string, unknown>
  const activeView = typeof row.activeView === 'string' && row.activeView.trim() ? row.activeView : 'files'
  const rawTabs = Array.isArray(row.docTabs) ? row.docTabs : []
  const docTabs: PersistedWorkspaceDocTab[] = []
  for (const item of rawTabs) {
    const tab = normalizePersistedTab(item)
    if (tab) docTabs.push(tab)
  }
  const viewTabs: WorkspacePrimaryView[] = ['files']
  const rawViewTabs = Array.isArray(row.viewTabs) ? row.viewTabs : []
  for (const item of rawViewTabs) {
    if (typeof item === 'string' && isWorkspacePrimaryView(item) && !viewTabs.includes(item)) {
      viewTabs.push(item)
    }
  }
  return { activeView, viewTabs, docTabs }
}

export function parseWorkspaceTabsStore(raw: string | null): Record<string, WorkspaceConversationTabsState> {
  if (!raw) return {}
  try {
    const parsed = JSON.parse(raw) as unknown
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const out: Record<string, WorkspaceConversationTabsState> = {}
    for (const [conversationId, value] of Object.entries(parsed as Record<string, unknown>)) {
      const state = normalizeConversationTabsState(value)
      if (state) out[conversationId] = state
    }
    return out
  } catch {
    return {}
  }
}

/** Keeps only the newest `maxConversations` entries (object insertion order = recency). */
export function serializeWorkspaceTabsStore(
  store: Record<string, WorkspaceConversationTabsState>,
  maxConversations = WORKSPACE_TABS_MAX_CONVERSATIONS
): string {
  const keys = Object.keys(store)
  const kept = keys.slice(Math.max(0, keys.length - maxConversations))
  const trimmed: Record<string, WorkspaceConversationTabsState> = {}
  for (const key of kept) trimmed[key] = store[key]!
  return JSON.stringify(trimmed)
}

export function workspacePreviewTabId(
  kind: WorkspacePreviewTabKind,
  path: string,
  turnId?: string
): string {
  if (kind === 'turn-diff') return `turn-diff:${turnId ?? ''}:${path}`
  return `${kind}:${path}`
}

export function workspaceTabIdsToClose(
  ids: string[],
  targetId: string,
  action: WorkspaceTabCloseAction
): string[] {
  const targetIndex = ids.indexOf(targetId)
  if (targetIndex < 0) return []
  if (action === 'close') return [targetId]
  if (action === 'close-others') return ids.filter(id => id !== targetId)
  if (action === 'close-all') return [...ids]
  return ids.slice(targetIndex + 1)
}

export function workspaceActiveAfterClose(
  ids: string[],
  activeId: string,
  closingIds: string[],
  targetId: string,
  fallback: string
): string {
  if (!closingIds.includes(activeId)) return activeId
  const remaining = ids.filter(id => !closingIds.includes(id))
  if (!remaining.length) return fallback
  const targetIndex = ids.indexOf(targetId)
  const right = ids.slice(targetIndex + 1).find(id => remaining.includes(id))
  if (right) return right
  const left = [...ids.slice(0, Math.max(0, targetIndex))].reverse().find(id => remaining.includes(id))
  return left ?? remaining[remaining.length - 1]!
}

/** Drop turn-diff tabs that belong to another conversation after a session switch. */
export function filterPreviewTabsForConversation<T extends { kind: string; conversationId?: string }>(
  tabs: readonly T[],
  conversationId: string
): T[] {
  const id = conversationId.trim()
  return tabs.filter(tab => tab.kind !== 'turn-diff' || tab.conversationId === id)
}
