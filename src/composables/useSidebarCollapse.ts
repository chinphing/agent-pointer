import { computed, ref, watch, type ComputedRef } from 'vue'

const STORAGE_KEY = 'pointer.sidebar.collapsed'
/** 与右侧工作区面板的覆盖抽屉同断点（Tailwind lg = 1024px）。 */
const NARROW_MEDIA_QUERY = '(max-width: 1023px)'

function readStored(): boolean | null {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    return raw === null ? null : raw === '1'
  } catch {
    return null
  }
}

function writeStored(collapsed: boolean) {
  try {
    localStorage.setItem(STORAGE_KEY, collapsed ? '1' : '0')
  } catch {
    /* ignore quota / private mode */
  }
}

function isNarrowViewport(): boolean {
  if (typeof window === 'undefined') return false
  if (typeof window.matchMedia === 'function') return window.matchMedia(NARROW_MEDIA_QUERY).matches
  return window.innerWidth < 1024
}

// 用户偏好（落盘）与窄屏自动收缩分开：窄屏下默认收起，但不覆盖宽屏偏好。
const userCollapsed = ref(readStored() ?? false)
const narrow = ref(isNarrowViewport())
const narrowCollapsed = ref(true)
const collapsed: ComputedRef<boolean> = computed(() =>
  narrow.value ? narrowCollapsed.value : userCollapsed.value
)
let wired = false

function ensureWiring() {
  if (wired) return
  wired = true
  watch(userCollapsed, writeStored, { flush: 'sync' })
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    const query = window.matchMedia(NARROW_MEDIA_QUERY)
    query.addEventListener('change', event => {
      narrow.value = event.matches
      if (event.matches) narrowCollapsed.value = true
    })
  }
}

/** Persisted left sidebar collapsed state (desktop). Restored on next open. */
export function useSidebarCollapse() {
  ensureWiring()

  function toggle() {
    if (narrow.value) narrowCollapsed.value = !narrowCollapsed.value
    else userCollapsed.value = !userCollapsed.value
  }

  return { collapsed, toggle }
}
