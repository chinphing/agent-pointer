import { defineStore } from 'pinia'
import { ref } from 'vue'
import {
  parseWorkspaceTabsStore,
  serializeWorkspaceTabsStore,
  WORKSPACE_TABS_MAX_CONVERSATIONS,
  WORKSPACE_TABS_STORAGE_KEY,
  type WorkspaceConversationTabsState
} from '../lib/workspaceTabs'

export type WorkspaceTurnDiffRequest = {
  conversationId: string
  turnId: string
  path: string
}

export type WorkspaceTurnChangesRequest = {
  conversationId: string
}

/** 从聊天区打开某个工作区文件（`pointer-file://` 链接）。 */
export type WorkspaceFileRequest = {
  conversationId: string
  path: string
  /** 1-based 起始行（链接里的 `#L42`），缺省表示只打开文件不定位。 */
  line?: number
  /** 1-based 结束行（`#L42-L50`）。 */
  endLine?: number
}

const OPEN_STORAGE_KEY = 'pointer.workspacePanel.open'

function readStoredOpen(): boolean {
  return typeof localStorage !== 'undefined' && localStorage.getItem(OPEN_STORAGE_KEY) === 'true'
}

function readStoredTabs(): Record<string, WorkspaceConversationTabsState> {
  if (typeof localStorage === 'undefined') return {}
  return parseWorkspaceTabsStore(localStorage.getItem(WORKSPACE_TABS_STORAGE_KEY))
}

export const useWorkspacePanelStore = defineStore('workspacePanel', () => {
  const open = ref(readStoredOpen())
  const pendingTurnDiff = ref<WorkspaceTurnDiffRequest | null>(null)
  const pendingTurnChanges = ref<WorkspaceTurnChangesRequest | null>(null)
  const pendingWorkspaceFile = ref<WorkspaceFileRequest | null>(null)
  /** Per-conversation active view + open doc tabs (newest last). */
  const conversationTabs = ref<Record<string, WorkspaceConversationTabsState>>(readStoredTabs())
  /** 当前分支缓存（key = workspaceRoot + conversationId，worktree 会话按会话解析目录）；由常驻的 WorkspacePanel 写入。 */
  const gitBranches = ref<Record<string, string>>({})

  function branchScopeKey(workspaceRoot: string, conversationId: string): string {
    return `${workspaceRoot}\u0000${conversationId}`
  }

  function setGitBranch(workspaceRoot: string, conversationId: string, branch: string) {
    if (!workspaceRoot) return
    const key = branchScopeKey(workspaceRoot, conversationId)
    const nextBranch = branch.trim()
    if ((gitBranches.value[key] ?? '') === nextBranch) return
    const next = { ...gitBranches.value }
    if (nextBranch) next[key] = nextBranch
    else delete next[key]
    gitBranches.value = next
  }

  function gitBranchFor(workspaceRoot: string, conversationId: string): string {
    if (!workspaceRoot) return ''
    return gitBranches.value[branchScopeKey(workspaceRoot, conversationId)] ?? ''
  }

  function setOpen(next: boolean) {
    open.value = next
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(OPEN_STORAGE_KEY, String(next))
    }
  }

  function toggleOpen() {
    setOpen(!open.value)
  }

  function readConversationTabs(conversationId: string): WorkspaceConversationTabsState | null {
    const key = conversationId.trim()
    if (!key) return null
    return conversationTabs.value[key] ?? null
  }

  function saveConversationTabs(conversationId: string, state: WorkspaceConversationTabsState | null) {
    const key = conversationId.trim()
    if (!key) return
    const next = { ...conversationTabs.value }
    delete next[key]
    if (state) next[key] = state
    const keys = Object.keys(next)
    while (keys.length > WORKSPACE_TABS_MAX_CONVERSATIONS) delete next[keys.shift()!]
    conversationTabs.value = next
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(WORKSPACE_TABS_STORAGE_KEY, serializeWorkspaceTabsStore(next))
    }
  }

  function openTurnDiff(request: WorkspaceTurnDiffRequest) {
    pendingTurnDiff.value = request
    setOpen(true)
  }

  function consumePendingTurnDiff(): WorkspaceTurnDiffRequest | null {
    const next = pendingTurnDiff.value
    pendingTurnDiff.value = null
    return next
  }

  /** 打开工作区「变更文件」视图并落在「本轮改动」段。 */
  function openTurnChanges(request: WorkspaceTurnChangesRequest) {
    pendingTurnChanges.value = request
    setOpen(true)
  }

  function consumePendingTurnChanges(): WorkspaceTurnChangesRequest | null {
    const next = pendingTurnChanges.value
    pendingTurnChanges.value = null
    return next
  }

  /** 打开工作区面板并定位到某个工作区文件。 */
  function openWorkspaceFile(request: WorkspaceFileRequest) {
    pendingWorkspaceFile.value = request
    setOpen(true)
  }

  function consumePendingWorkspaceFile(): WorkspaceFileRequest | null {
    const next = pendingWorkspaceFile.value
    pendingWorkspaceFile.value = null
    return next
  }

  return {
    open,
    pendingTurnDiff,
    pendingTurnChanges,
    pendingWorkspaceFile,
    conversationTabs,
    gitBranches,
    setGitBranch,
    gitBranchFor,
    setOpen,
    toggleOpen,
    readConversationTabs,
    saveConversationTabs,
    openTurnDiff,
    consumePendingTurnDiff,
    openTurnChanges,
    consumePendingTurnChanges,
    openWorkspaceFile,
    consumePendingWorkspaceFile
  }
})
