import { describe, expect, it } from 'vitest'
import {
  addRecommendation,
  emptyRecommendations,
  isRecommendable,
  moveRecommendation,
  normalizeRecommendations,
  recommendationColumn,
  recommendationList,
  recommendIndex,
  removeRecommendation,
  type RecommendationConfig,
} from './recommendations'

const config = (skills: string[], experts: string[]): RecommendationConfig => ({
  skills,
  experts,
})

describe('recommendationColumn / isRecommendable', () => {
  it('技能走 skills，插件走 experts', () => {
    expect(recommendationColumn('skill')).toBe('skills')
    expect(recommendationColumn('plugin')).toBe('experts')
  })

  it('其它资源类型不可推荐', () => {
    for (const kind of ['provider', 'model', 'connector', 'tier_profile', '']) {
      expect(recommendationColumn(kind)).toBeNull()
      expect(isRecommendable(kind)).toBe(false)
    }
  })
})

describe('normalizeRecommendations', () => {
  it('空值 / 脏数据退化成空配置', () => {
    expect(normalizeRecommendations(null)).toEqual(emptyRecommendations())
    expect(normalizeRecommendations(undefined)).toEqual(emptyRecommendations())
    expect(normalizeRecommendations({ skills: 'a', experts: 1 })).toEqual(
      emptyRecommendations()
    )
  })

  it('去空、去重、丢弃非字符串，保持原顺序', () => {
    expect(
      normalizeRecommendations({ skills: [' b ', 'a', '', 'b', null, 3], experts: ['x'] })
    ).toEqual({ skills: ['b', 'a'], experts: ['x'] })
  })
})

describe('recommendIndex', () => {
  it('返回 1 起的序号，未推荐为 0', () => {
    const c = config(['a', 'b'], ['p'])
    expect(recommendIndex(c, 'skill', 'a')).toBe(1)
    expect(recommendIndex(c, 'skill', 'b')).toBe(2)
    expect(recommendIndex(c, 'skill', 'z')).toBe(0)
    expect(recommendIndex(c, 'plugin', 'p')).toBe(1)
  })

  it('不可推荐类型恒为 0', () => {
    expect(recommendIndex(config(['a'], ['p']), 'model', 'a')).toBe(0)
  })
})

describe('addRecommendation', () => {
  it('追加到末尾且不改动另一列', () => {
    const before = config(['a'], ['p'])
    const after = addRecommendation(before, 'skill', 'b')
    expect(after).toEqual({ skills: ['a', 'b'], experts: ['p'] })
    expect(before).toEqual({ skills: ['a'], experts: ['p'] })
    expect(addRecommendation(config([], []), 'plugin', 'q')).toEqual({
      skills: [],
      experts: ['q'],
    })
  })

  it('重复添加或空 slug 是空操作', () => {
    const c = config(['a'], [])
    expect(addRecommendation(c, 'skill', 'a')).toBe(c)
    expect(addRecommendation(c, 'skill', '')).toBe(c)
    expect(addRecommendation(c, 'connector', 'x')).toBe(c)
  })
})

describe('removeRecommendation', () => {
  it('移除后其余顺序不变', () => {
    expect(removeRecommendation(config(['a', 'b', 'c'], ['p']), 'skill', 'b')).toEqual({
      skills: ['a', 'c'],
      experts: ['p'],
    })
  })

  it('不在列表里时原样返回', () => {
    const c = config(['a'], [])
    expect(removeRecommendation(c, 'skill', 'z')).toBe(c)
    expect(removeRecommendation(c, 'model', 'a')).toBe(c)
  })
})

describe('moveRecommendation', () => {
  it('上移 / 下移与相邻项交换', () => {
    const c = config(['a', 'b', 'c'], [])
    expect(moveRecommendation(c, 'skill', 'b', -1).skills).toEqual(['b', 'a', 'c'])
    expect(moveRecommendation(c, 'skill', 'b', 1).skills).toEqual(['a', 'c', 'b'])
    expect(c.skills).toEqual(['a', 'b', 'c'])
  })

  it('越界 / 不存在时原样返回', () => {
    const c = config(['a', 'b'], [])
    expect(moveRecommendation(c, 'skill', 'a', -1)).toBe(c)
    expect(moveRecommendation(c, 'skill', 'b', 1)).toBe(c)
    expect(moveRecommendation(c, 'skill', 'z', 1)).toBe(c)
  })

  it('插件列独立排序', () => {
    const c = config(['a'], ['p', 'q'])
    expect(moveRecommendation(c, 'plugin', 'q', -1)).toEqual({
      skills: ['a'],
      experts: ['q', 'p'],
    })
  })
})

describe('recommendationList', () => {
  it('返回拷贝，不可推荐类型返回空数组', () => {
    const c = config(['a'], ['p'])
    const list = recommendationList(c, 'skill')
    list.push('zzz')
    expect(c.skills).toEqual(['a'])
    expect(recommendationList(c, 'model')).toEqual([])
  })
})
