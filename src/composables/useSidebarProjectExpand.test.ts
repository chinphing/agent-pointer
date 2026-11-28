// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from 'vitest'
import { nextTick } from 'vue'
import {
  SIDEBAR_PROJECT_EXPAND_LEGACY_STORAGE_KEY,
  __resetSidebarProjectExpandForTests,
  useSidebarProjectExpand
} from './useSidebarProjectExpand'
import { resetUserStorageScopeForTests, setUserStorageScope } from '../lib/userStorageScope'

const STORAGE_KEY_PREFIX = 'pointer.sidebar.expandedProjectIds'
const scopedKey = (scope: string) => `${STORAGE_KEY_PREFIX}::${scope}`

describe('useSidebarProjectExpand', () => {
  beforeEach(() => {
    localStorage.clear()
    setUserStorageScope(null)
    resetUserStorageScopeForTests()
    __resetSidebarProjectExpandForTests()
  })

  it('persists expanded projects under the current account', async () => {
    setUserStorageScope('alice')
    const api = useSidebarProjectExpand()
    api.setExpanded('p1', true)
    await nextTick()
    expect(JSON.parse(localStorage.getItem(scopedKey('alice'))!)).toEqual(['p1'])
    expect(api.isExpanded('p1')).toBe(true)
  })

  it('drops the bucket key once the last project collapses', async () => {
    setUserStorageScope('alice')
    const api = useSidebarProjectExpand()
    api.setExpanded('p1', true)
    await nextTick()
    api.forgetProject('p1')
    await nextTick()
    expect(localStorage.getItem(scopedKey('alice'))).toBeNull()
  })

  it('keeps expand state per account', async () => {
    setUserStorageScope('alice')
    const api = useSidebarProjectExpand()
    api.setExpanded('p-alice', true)
    await nextTick()

    // 换账号：模块级 ref 必须按新桶重新读盘，不能把 alice 的项目带过去。
    setUserStorageScope('bob')
    expect(api.isExpanded('p-alice')).toBe(false)
    expect(api.expandedProjectIds.value.size).toBe(0)

    api.setExpanded('p-bob', true)
    await nextTick()
    expect(JSON.parse(localStorage.getItem(scopedKey('bob'))!)).toEqual(['p-bob'])

    setUserStorageScope('alice')
    expect(api.isExpanded('p-alice')).toBe(true)
    expect(api.isExpanded('p-bob')).toBe(false)
  })

  it('drops the pre-isolation unscoped key instead of migrating it', () => {
    localStorage.setItem(
      SIDEBAR_PROJECT_EXPAND_LEGACY_STORAGE_KEY,
      JSON.stringify(['p-legacy'])
    )
    setUserStorageScope('carol')
    expect(localStorage.getItem(SIDEBAR_PROJECT_EXPAND_LEGACY_STORAGE_KEY)).toBeNull()
    expect(useSidebarProjectExpand().isExpanded('p-legacy')).toBe(false)
  })
})
