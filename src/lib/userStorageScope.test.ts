// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from 'vitest'
import {
  USER_STORAGE_ANON_SCOPE,
  dropLegacyUnscopedKey,
  getUserStorageScope,
  normalizeUserStorageScope,
  onUserStorageScopeChange,
  resetUserStorageScopeForTests,
  setUserStorageScope,
  userStorageKey
} from './userStorageScope'

describe('userStorageScope', () => {
  beforeEach(() => {
    localStorage.clear()
    resetUserStorageScopeForTests()
  })

  it('maps blank ids to the anon bucket', () => {
    expect(normalizeUserStorageScope(null)).toBe(USER_STORAGE_ANON_SCOPE)
    expect(normalizeUserStorageScope(undefined)).toBe(USER_STORAGE_ANON_SCOPE)
    expect(normalizeUserStorageScope('   ')).toBe(USER_STORAGE_ANON_SCOPE)
    expect(normalizeUserStorageScope(' alice ')).toBe('alice')
  })

  it('replaces unsafe characters and caps the segment length', () => {
    expect(normalizeUserStorageScope('a/b:c d')).toBe('a_b_c_d')
    expect(normalizeUserStorageScope('x'.repeat(300)).length).toBe(200)
  })

  it('builds one key per scope', () => {
    expect(userStorageKey('pointer.x', 'alice')).toBe('pointer.x::alice')
    setUserStorageScope('bob')
    expect(userStorageKey('pointer.x')).toBe('pointer.x::bob')
  })

  it('notifies listeners only when the bucket actually changes', () => {
    const seen: string[] = []
    const off = onUserStorageScopeChange(scope => seen.push(scope))
    setUserStorageScope('alice')
    // 同一个账号反复绑定（会话刷新）不应该清掉内存态。
    setUserStorageScope('alice')
    setUserStorageScope(null)
    off()
    setUserStorageScope('bob')
    expect(seen).toEqual(['alice', USER_STORAGE_ANON_SCOPE])
    expect(getUserStorageScope()).toBe('bob')
  })

  it('drops a legacy unscoped key', () => {
    localStorage.setItem('pointer.legacy', 'v')
    dropLegacyUnscopedKey('pointer.legacy', 'test')
    expect(localStorage.getItem('pointer.legacy')).toBeNull()
  })
})
