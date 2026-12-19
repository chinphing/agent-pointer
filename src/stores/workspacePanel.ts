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
  /** Per-conversation active view + open doc tabs (newest last). */
  const conversationTabs = ref<Record<string, WorkspaceConversationTabsState>>(readStoredTabs())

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

  return {
    open,
    pendingTurnDiff,
    conversationTabs,
    setOpen,
    toggleOpen,
    readConversationTabs,
    saveConversationTabs,
    openTurnDiff,
    consumePendingTurnDiff
  }
})
