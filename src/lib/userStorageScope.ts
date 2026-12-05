/**
 * 浏览器本地存储的「按账号分桶」公共逻辑。
 *
 * 同一台浏览器 / 同一个 Web 前端会先后登录多个平台账号，任何跨会话的 UI 偏好
 * 若用固定 key 落盘，换账号后就会被上一个账号的数据污染（会话指针会直接打开
 * 别人的会话、项目展开状态会串号）。这里只负责作用域本身：规范化、拼 key、
 * 当前作用域与切换通知；载荷（blob / 字符串 / 数组）仍由各自的模块维护，
 * 避免每个模块各写一份 normalize 而慢慢分叉。
 */

/** 未登录时的桶名；登录后一律换成平台会话 userId。 */
export const USER_STORAGE_ANON_SCOPE = 'anon'

export type UserStorageScopeListener = (scope: string) => void

let activeScope = USER_STORAGE_ANON_SCOPE

const listeners = new Set<UserStorageScopeListener>()

/** 把平台用户 id 规范成可安全拼进 key 的片段（空 → anon）。 */
export function normalizeUserStorageScope(userId: string | null | undefined): string {
  const id = userId?.trim()
  if (!id) return USER_STORAGE_ANON_SCOPE
  return id.replace(/[^\w.@+-]/g, '_').slice(0, 200) || USER_STORAGE_ANON_SCOPE
}

/** `prefix::scope`；不传 scope 时用当前作用域。 */
export function userStorageKey(prefix: string, scope: string = activeScope): string {
  return `${prefix}::${scope}`
}

export function getUserStorageScope(): string {
  return activeScope
}

/**
 * 订阅作用域切换（换账号 / 登出）。返回取消订阅函数。
 * 各模块在这里丢弃上一个账号的内存态，并按新作用域重新读盘。
 */
export function onUserStorageScopeChange(listener: UserStorageScopeListener): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

/**
 * 绑定当前登录账号。只有桶真的变了才通知——会话刷新会反复带同一个 userId，
 * 每次都清内存态会让界面白闪一下。
 */
export function setUserStorageScope(userId: string | null | undefined): void {
  const next = normalizeUserStorageScope(userId)
  if (next === activeScope) return
  activeScope = next
  // 快照一份：listener 里可能再改订阅集合。
  for (const listener of [...listeners]) {
    try {
      listener(next)
    } catch (err) {
      console.warn('[userStorageScope] scope listener failed', err)
    }
  }
}

/**
 * 删除改造前「不带账号」的旧 key。
 *
 * 旧值无法判断属于哪个账号，迁给谁都可能把别人的会话 / 项目暴露给当前账号，
 * 所以只删不迁。
 */
export function dropLegacyUnscopedKey(legacyKey: string, tag: string): void {
  if (typeof localStorage === 'undefined') return
  try {
    if (localStorage.getItem(legacyKey) != null) {
      localStorage.removeItem(legacyKey)
      console.info(`[${tag}] dropped legacy unscoped key`, legacyKey)
    }
  } catch (err) {
    console.warn(`[${tag}] legacy key cleanup failed`, err)
  }
}

/**
 * 测试用：把作用域复位到 anon。订阅关系保留——模块级 listener 是在 import 时
 * 注册的，清掉它们会让后续用例看不到切换。
 */
export function resetUserStorageScopeForTests(): void {
  activeScope = USER_STORAGE_ANON_SCOPE
}
