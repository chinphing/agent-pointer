import { ref, watch, type Ref } from 'vue'
import {
  dropLegacyUnscopedKey,
  onUserStorageScopeChange,
  userStorageKey
} from '../lib/userStorageScope'

/**
 * 前缀按账号分桶：`pointer.sidebar.expandedProjectIds::<uid>`。
 * 项目本身按账号隔离（`projects.session_user_id`），展开状态跟着账号走，
 * 否则同一浏览器换账号后会展开别人的项目。
 */
const STORAGE_KEY_PREFIX = 'pointer.sidebar.expandedProjectIds'

/** 改造前的全局 key（不带账号）：旧值无法判断归属，一次性删除、不迁移。 */
export const SIDEBAR_PROJECT_EXPAND_LEGACY_STORAGE_KEY = 'pointer.sidebar.expandedProjectIds'

function storageKey(): string {
  return userStorageKey(STORAGE_KEY_PREFIX)
}

function readStored(): Set<string> {
  try {
    const raw = localStorage.getItem(storageKey())
    if (!raw) return new Set()
    const parsed = JSON.parse(raw) as unknown
    if (!Array.isArray(parsed)) return new Set()
    return new Set(
      parsed.filter((id): id is string => typeof id === 'string' && id.trim().length > 0)
    )
  } catch {
    return new Set()
  }
}

function writeStored(ids: Set<string>) {
  try {
    if (ids.size === 0) {
      localStorage.removeItem(storageKey())
      return
    }
    localStorage.setItem(storageKey(), JSON.stringify([...ids]))
  } catch {
    /* ignore quota / private mode */
  }
}

// Module singleton so AppShell remount / multiple callers share one persisted set.
const expandedProjectIds: Ref<Set<string>> = ref(readStored())

// 启动即清一次旧 key；换账号时再清一次（幂等）。
dropLegacyUnscopedKey(SIDEBAR_PROJECT_EXPAND_LEGACY_STORAGE_KEY, 'useSidebarProjectExpand')
onUserStorageScopeChange(() => {
  dropLegacyUnscopedKey(SIDEBAR_PROJECT_EXPAND_LEGACY_STORAGE_KEY, 'useSidebarProjectExpand')
  // 模块级 ref 不会自己感知作用域变化：换账号后必须按新桶重新读盘。
  expandedProjectIds.value = readStored()
})

let persistWired = false

function ensurePersistWatch() {
  if (persistWired) return
  persistWired = true
  watch(expandedProjectIds, ids => writeStored(ids))
}

/** Test helper: 清空内存态并按当前作用域重新读盘。 */
export function __resetSidebarProjectExpandForTests() {
  expandedProjectIds.value = readStored()
}

/** Persisted per-project expand state for the sidebar project list. */
export function useSidebarProjectExpand() {
  ensurePersistWatch()

  function isExpanded(projectId: string): boolean {
    return expandedProjectIds.value.has(projectId)
  }

  function setExpanded(projectId: string, expanded: boolean) {
    const id = projectId.trim()
    if (!id) return
    const next = new Set(expandedProjectIds.value)
    if (expanded) next.add(id)
    else next.delete(id)
    expandedProjectIds.value = next
  }

  function toggleExpanded(projectId: string): boolean {
    const nextExpanded = !isExpanded(projectId)
    setExpanded(projectId, nextExpanded)
    return nextExpanded
  }

  function forgetProject(projectId: string) {
    setExpanded(projectId, false)
  }

  return {
    expandedProjectIds,
    isExpanded,
    setExpanded,
    toggleExpanded,
    forgetProject
  }
}
