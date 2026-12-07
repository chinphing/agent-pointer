import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type {
  EffectiveSettingsView,
  ModelSettings,
  ProviderConfig,
  UserSettings
} from '../types/chat'

const updateUserSettings = vi.hoisted(() => vi.fn())

vi.mock('../lib/theme', () => ({ applyTheme: vi.fn() }))
vi.mock('../lib/api', () => ({
  getSettings: vi.fn(),
  updateUserSettings,
  updatePlatformSettings: vi.fn(),
  updateDebugSessionSettings: vi.fn(),
  setApiKey: vi.fn(),
  clearApiKey: vi.fn(),
  testConnection: vi.fn()
}))

import { useSettingsStore } from './settings'

const ID_A = '0123456789abcdef0123456789abcdef'
const ID_B = 'fedcba9876543210fedcba9876543210'

function jsonClone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T
}

function provider(over: Partial<ProviderConfig> = {}): ProviderConfig {
  return {
    id: 'qwen',
    name: '千问',
    baseUrl: 'https://example.invalid/v1',
    apiKey: 'sk-test',
    models: ['qwen3.5-plus', 'qwen-vl-max', 'wan-video'],
    modelConfigs: {
      'qwen3.5-plus': { modelId: ID_A, supportsVision: true },
      'qwen-vl-max': { supportsVision: true },
      'wan-video': { modelId: ID_B, canGenerateVideo: true }
    },
    ...over
  }
}

/**
 * 模拟后端回吐的 merged 视图：引用对象可能是 `{modelId}` 这种「只有 id」的
 * 线格式（类型上 providerId/model 必填，线格式由运行时归一化补齐）。
 */
function applyMerged(store: ReturnType<typeof useSettingsStore>, patch: Record<string, unknown>) {
  store.applyEffectiveView({
    canEditPlatform: false,
    isPlatformAdmin: false,
    isLocalAdmin: false,
    user: {},
    platform: { providers: [], modelCatalog: {}, tierDefaults: {} },
    merged: {
      ...jsonClone(store.settings),
      providers: [provider()],
      activeProviderId: 'qwen',
      ...patch
    } as unknown as ModelSettings
  })
}

/** 后端保存后回吐的 effective view（user 层用刚提交的快照）。 */
function echoView(
  store: ReturnType<typeof useSettingsStore>,
  snapshot: UserSettings,
  merged: Partial<ModelSettings> = {}
): EffectiveSettingsView {
  return {
    canEditPlatform: false,
    isPlatformAdmin: false,
    isLocalAdmin: false,
    user: jsonClone(snapshot),
    platform: { providers: [], modelCatalog: {}, tierDefaults: {} },
    merged: { ...jsonClone(store.settings), ...merged }
  }
}

describe('模型引用按 modelId 读', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
  })

  it('agent 默认 / 媒体生成 / 媒体理解 / 联网搜索 / 档位 / 管道都从目录反查', () => {
    const store = useSettingsStore()
    applyMerged(store, {
      agentDefaultModels: { general: { modelId: ID_A } },
      mediaModelOverrides: { imageGeneration: { modelId: ID_B } },
      mediaUnderstanding: { image: { modelId: ID_A, thinkingIntensity: 'low' } },
      webSearchLlm: { modelId: ID_A },
      agentModeLlm: { general: { fast: { modelId: ID_A, thinkingIntensity: 'high' } } },
      computerPipelineLlm: {
        locateModelId: ID_A,
        byTier: { fast: { verifyModelId: ID_B } }
      }
    })

    expect(store.getAgentDefaultModelRef('general')).toEqual({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
    expect(store.getMediaModelOverride('imageGeneration')).toEqual({
      providerId: 'qwen',
      model: 'wan-video',
      modelId: ID_B
    })
    expect(store.getMediaUnderstandingModel('image')).toEqual({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A,
      thinkingIntensity: 'low'
    })
    expect(store.settings.webSearchLlm).toMatchObject({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
    expect(store.settings.agentModeLlm?.general?.fast).toMatchObject({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A,
      thinkingIntensity: 'high'
    })
    expect(store.settings.computerPipelineLlm?.locateProviderId).toBe('qwen')
    expect(store.settings.computerPipelineLlm?.locate).toBe('qwen3.5-plus')
    expect(store.settings.computerPipelineLlm?.locateModelId).toBe(ID_A)
    expect(store.settings.computerPipelineLlm?.byTier?.fast).toMatchObject({
      verifyProviderId: 'qwen',
      verify: 'wan-video',
      verifyModelId: ID_B
    })
  })

  it('老形状（服务商 + 名字）继续可读，目录里有 id 就补上', () => {
    const store = useSettingsStore()
    applyMerged(store, {
      agentDefaultModels: { general: { providerId: 'qwen', model: 'qwen3.5-plus' } }
    })
    expect(store.getAgentDefaultModelRef('general')).toEqual({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
  })

  it('目录里查不到的 id 不丢：保留 id，名字留空', () => {
    const store = useSettingsStore()
    const unknown = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
    applyMerged(store, { agentDefaultModels: { general: { modelId: unknown } } })
    expect(store.getAgentDefaultModelRef('general')).toEqual({
      providerId: '',
      model: '',
      modelId: unknown
    })
  })
})

describe('模型引用按 modelId 写', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
  })

  it('有显式 id 只落 modelId，内存里保留展示用的名字', async () => {
    const store = useSettingsStore()
    applyMerged(store, {})
    updateUserSettings.mockImplementation(async (snapshot: UserSettings) => echoView(store, snapshot))

    await store.setAgentDefaultModel('general', { providerId: 'qwen', model: 'qwen3.5-plus' })

    const sent = updateUserSettings.mock.calls[0][0] as UserSettings
    expect(sent.agentDefaultModels?.general).toEqual({ modelId: ID_A })
    expect(store.settings.agentDefaultModels.general).toEqual({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
  })

  it('目录里没有 id 时保持老形状，配置不丢', async () => {
    const store = useSettingsStore()
    applyMerged(store, {})
    updateUserSettings.mockImplementation(async (snapshot: UserSettings) => echoView(store, snapshot))

    await store.setAgentDefaultModel('general', { providerId: 'qwen', model: 'qwen-vl-max' })

    const sent = updateUserSettings.mock.calls[0][0] as UserSettings
    expect(sent.agentDefaultModels?.general).toEqual({ providerId: 'qwen', model: 'qwen-vl-max' })
  })

  it('媒体生成 / 媒体理解 / 联网搜索 / 档位写盘同样只留 id', async () => {
    const store = useSettingsStore()
    applyMerged(store, {
      mediaUnderstanding: { image: { modelId: ID_A, thinkingIntensity: 'low' } },
      webSearchLlm: { providerId: 'qwen', model: 'qwen3.5-plus', thinkingIntensity: 'high' },
      agentModeLlm: { general: { fast: { modelId: ID_A, thinkingIntensity: 'high' } } }
    })
    updateUserSettings.mockImplementation(async (snapshot: UserSettings) => echoView(store, snapshot))

    await store.setMediaModelOverride('imageGeneration', {
      providerId: 'qwen',
      model: 'wan-video'
    })
    const sent = updateUserSettings.mock.calls[0][0] as UserSettings

    expect(sent.mediaModelOverrides?.imageGeneration).toEqual({ modelId: ID_B })
    expect(sent.mediaUnderstanding?.image).toEqual({ modelId: ID_A, thinkingIntensity: 'low' })
    expect(sent.webSearchLlm).toEqual({ modelId: ID_A, thinkingIntensity: 'high' })
    expect(sent.agentModeLlm?.general?.fast).toEqual({ modelId: ID_A, thinkingIntensity: 'high' })
  })

  it('管道槽位写盘只留 id（含 byTier）', async () => {
    const store = useSettingsStore()
    applyMerged(store, {
      computerPipelineLlm: {
        locateModelId: ID_A,
        locateProviderId: 'qwen',
        locate: 'qwen3.5-plus',
        byTier: {
          fast: { verifyModelId: ID_B, verifyProviderId: 'qwen', verify: 'wan-video' }
        }
      }
    })
    updateUserSettings.mockImplementation(async (snapshot: UserSettings) => echoView(store, snapshot))

    // 与设置弹窗一致：档位/管道改动整块提交。
    await store.saveAgentPreferences({
      computerPipelineLlm: store.settings.computerPipelineLlm
    })
    const sent = updateUserSettings.mock.calls[0][0] as UserSettings

    expect(sent.computerPipelineLlm?.locateModelId).toBe(ID_A)
    expect(sent.computerPipelineLlm?.locate).toBeUndefined()
    expect(sent.computerPipelineLlm?.locateProviderId).toBeUndefined()
    expect(sent.computerPipelineLlm?.byTier?.fast).toEqual({ verifyModelId: ID_B })
  })
})
