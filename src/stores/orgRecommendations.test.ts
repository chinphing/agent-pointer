import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const apiState = vi.hoisted(() => ({
  getOrgRecommendations: vi.fn(async () => ({
    skills: ['travel'],
    experts: ['workbuddy.remote']
  }))
}))

vi.mock('../lib/api', () => apiState)

import { useOrgRecommendationsStore } from './orgRecommendations'
import { usePlatformAuthStore } from './platformAuth'

beforeEach(() => {
  setActivePinia(createPinia())
  vi.clearAllMocks()
})

describe('orgRecommendations store', () => {
  it('platform 模式加载推荐位', async () => {
    const store = useOrgRecommendationsStore()
    await store.load(true)
    expect(apiState.getOrgRecommendations).toHaveBeenCalledTimes(1)
    expect(store.skills).toEqual(['travel'])
    expect(store.experts).toEqual(['workbuddy.remote'])
    expect(store.loaded).toBe(true)
  })

  it('standalone 不请求推荐位接口，列表保持为空', async () => {
    usePlatformAuthStore().authMode = 'standalone'
    const store = useOrgRecommendationsStore()
    await store.load(true)
    expect(apiState.getOrgRecommendations).not.toHaveBeenCalled()
    expect(store.skills).toEqual([])
    expect(store.experts).toEqual([])
    expect(store.loaded).toBe(true)
  })
})
