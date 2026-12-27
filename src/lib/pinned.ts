import { ref, type Ref } from 'vue'

/** localStorage key：置顶技能 / 置顶专家。 */
export const PINNED_SKILLS_KEY = 'pointer.pinned.skills.v1'
export const PINNED_EXPERTS_KEY = 'pointer.pinned.experts.v1'

export interface PinnedStore {
  /** 当前置顶 id 列表（响应式）。 */
  pinnedIds: Ref<string[]>
  isPinned(id: string): boolean
  /** 切换置顶；返回切换后的置顶状态。 */
  togglePin(id: string): boolean
}

function defaultStorage(): Storage | null {
  try {
    if (typeof localStorage === 'undefined') return null
    return localStorage
  } catch {
    // 隐私模式 / 沙箱禁用了 localStorage。
    return null
  }
}

function readPinned(storage: Storage | null, key: string): string[] {
  if (!storage) return []
  try {
    const raw = storage.getItem(key)
    if (!raw) return []
    const parsed: unknown = JSON.parse(raw)
    if (!Array.isArray(parsed)) return []
    const out: string[] = []
    for (const item of parsed) {
      if (typeof item !== 'string') continue
      const id = item.trim()
      if (id && !out.includes(id)) out.push(id)
    }
    return out
  } catch {
    // JSON 损坏或存储不可读：安全回退空集合。
    return []
  }
}

function writePinned(storage: Storage | null, key: string, ids: string[]): void {
  if (!storage) return
  try {
    storage.setItem(key, JSON.stringify(ids))
  } catch {
    // 配额满 / 只读存储：仅本次会话内存生效。
  }
}

/** 创建一个以 localStorage 持久化的置顶集合。 */
export function createPinnedStore(
  storageKey: string,
  storage: Storage | null = defaultStorage()
): PinnedStore {
  const pinnedIds = ref<string[]>(readPinned(storage, storageKey))

  function isPinned(id: string): boolean {
    return pinnedIds.value.includes(id)
  }

  function togglePin(id: string): boolean {
    const key = (id ?? '').trim()
    if (!key) return false
    const next = pinnedIds.value.includes(key)
      ? pinnedIds.value.filter(item => item !== key)
      : [...pinnedIds.value, key]
    pinnedIds.value = next
    writePinned(storage, storageKey, next)
    return next.includes(key)
  }

  return { pinnedIds, isPinned, togglePin }
}

/** 技能面板置顶集合（每次挂载读取最新 localStorage）。 */
export function usePinnedSkills(): PinnedStore {
  return createPinnedStore(PINNED_SKILLS_KEY)
}

/** 专家面板置顶集合（下一轮专家面板使用）。 */
export function usePinnedExperts(): PinnedStore {
  return createPinnedStore(PINNED_EXPERTS_KEY)
}
