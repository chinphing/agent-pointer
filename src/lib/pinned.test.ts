// @vitest-environment happy-dom
import { beforeEach, describe, expect, it } from 'vitest'
import {
  PINNED_EXPERTS_KEY,
  PINNED_SKILLS_KEY,
  createPinnedStore,
  usePinnedExperts,
  usePinnedSkills
} from './pinned'

function memoryStorage(): Storage {
  const map = new Map<string, string>()
  return {
    get length() {
      return map.size
    },
    clear: () => map.clear(),
    getItem: (key: string) => map.get(key) ?? null,
    key: (index: number) => [...map.keys()][index] ?? null,
    removeItem: (key: string) => void map.delete(key),
    setItem: (key: string, value: string) => void map.set(key, value)
  } as Storage
}

describe('pinned 置顶集合', () => {
  beforeEach(() => {
    localStorage.clear()
  })

  it('默认 key 为 pointer.pinned.skills.v1 / pointer.pinned.experts.v1', () => {
    expect(PINNED_SKILLS_KEY).toBe('pointer.pinned.skills.v1')
    expect(PINNED_EXPERTS_KEY).toBe('pointer.pinned.experts.v1')
  })

  it('togglePin 增删置顶并写入 localStorage；isPinned 反映当前状态', () => {
    const store = createPinnedStore('test.pinned', memoryStorage())
    expect(store.pinnedIds.value).toEqual([])
    expect(store.isPinned('docx')).toBe(false)

    expect(store.togglePin('docx')).toBe(true)
    expect(store.togglePin('deep-research')).toBe(true)
    expect(store.isPinned('docx')).toBe(true)
    expect(store.pinnedIds.value).toEqual(['docx', 'deep-research'])

    expect(store.togglePin('docx')).toBe(false)
    expect(store.pinnedIds.value).toEqual(['deep-research'])
    expect(store.isPinned('docx')).toBe(false)
  })

  it('空 id 不写入', () => {
    const storage = memoryStorage()
    const store = createPinnedStore('test.pinned', storage)
    expect(store.togglePin('  ')).toBe(false)
    expect(store.pinnedIds.value).toEqual([])
    expect(storage.getItem('test.pinned')).toBeNull()
  })

  it('新实例读取已持久化的集合', () => {
    const storage = memoryStorage()
    const first = createPinnedStore('test.pinned', storage)
    first.togglePin('docx')
    const second = createPinnedStore('test.pinned', storage)
    expect(second.pinnedIds.value).toEqual(['docx'])
    expect(second.isPinned('docx')).toBe(true)
  })

  it('JSON 损坏 / 非数组 / 非字符串条目时安全回退空集合', () => {
    const storage = memoryStorage()
    storage.setItem('broken', '{not json')
    expect(createPinnedStore('broken', storage).pinnedIds.value).toEqual([])

    storage.setItem('object', JSON.stringify({ a: 1 }))
    expect(createPinnedStore('object', storage).pinnedIds.value).toEqual([])

    storage.setItem('mixed', JSON.stringify(['docx', 42, null, ' docx ', '  ', 'x']))
    expect(createPinnedStore('mixed', storage).pinnedIds.value).toEqual(['docx', 'x'])
  })

  it('storage 不可用 / 抛错时仍能在内存中置顶', () => {
    const throwing = {
      getItem: () => {
        throw new Error('denied')
      },
      setItem: () => {
        throw new Error('quota')
      }
    } as unknown as Storage
    const store = createPinnedStore('test.pinned', throwing)
    expect(store.pinnedIds.value).toEqual([])
    expect(store.togglePin('docx')).toBe(true)
    expect(store.isPinned('docx')).toBe(true)

    const nullStore = createPinnedStore('test.pinned', null)
    expect(nullStore.togglePin('docx')).toBe(true)
    expect(nullStore.isPinned('docx')).toBe(true)
  })

  it('usePinnedSkills / usePinnedExperts 读写各自的 localStorage key', () => {
    const skills = usePinnedSkills()
    skills.togglePin('docx')
    expect(JSON.parse(localStorage.getItem(PINNED_SKILLS_KEY) ?? '[]')).toEqual(['docx'])

    const experts = usePinnedExperts()
    experts.togglePin('workbuddy.equity-research')
    expect(JSON.parse(localStorage.getItem(PINNED_EXPERTS_KEY) ?? '[]')).toEqual([
      'workbuddy.equity-research'
    ])
    // 互不影响。
    expect(usePinnedSkills().pinnedIds.value).toEqual(['docx'])
  })
})
