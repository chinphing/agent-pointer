// @vitest-environment happy-dom
//
// 三档 / 管道 / 媒体生成的下拉：选完必须把目录里的显式 `modelId` 一起写下去，
// 展示仍然按「服务商 / 模型名」。挂载整个设置弹窗要拖进 Tauri invoke，这里直接
// 在 composable 层面钉住选择动作的落库形状。
import { createApp, defineComponent, h, ref } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { ProviderConfig, UserSettings } from '../types/chat'

vi.mock('../lib/theme', () => ({ applyTheme: vi.fn() }))
vi.mock('../lib/api', async importOriginal => {
  const actual = await importOriginal<typeof import('../lib/api')>()
  return {
    ...actual,
    listAgents: vi.fn(async () => []),
    getSettings: vi.fn(),
    updateUserSettings: vi.fn(async (snapshot: unknown) => ({
      user: snapshot,
      platform: {},
      merged: {},
      canEditPlatform: false,
      isPlatformAdmin: false,
      isLocalAdmin: false
    })),
    updateDebugSessionSettings: vi.fn(),
    setApiKey: vi.fn(),
    clearApiKey: vi.fn(),
    testConnection: vi.fn()
  }
})

import { provideSettingsDialogForm, type SettingsDialogForm } from './useSettingsDialogForm'
import { useSettingsStore } from '../stores/settings'
import { updateUserSettings } from '../lib/api'

const ID_A = '0123456789abcdef0123456789abcdef'
const ID_B = 'fedcba9876543210fedcba9876543210'

function provider(): ProviderConfig {
  return {
    id: 'qwen',
    name: '千问',
    baseUrl: 'https://example.invalid/v1',
    apiKey: 'sk-test',
    models: ['qwen3.5-plus', 'wan-video'],
    modelConfigs: {
      'qwen3.5-plus': { modelId: ID_A, supportsVision: true },
      'wan-video': { modelId: ID_B, canGenerateVideo: true }
    }
  }
}

/** 在组件上下文里建表单（provide/inject 需要 setup 作用域）。 */
function mountForm(pinia: ReturnType<typeof createPinia>): SettingsDialogForm {
  let form: SettingsDialogForm | undefined
  const Root = defineComponent({
    setup() {
      form = provideSettingsDialogForm({
        onClose: () => {},
        activeSection: ref('assistant'),
        debugSectionIds: new Set<string>()
      })
      return () => h('div')
    }
  })
  const app = createApp(Root)
  app.use(pinia)
  app.mount(document.createElement('div'))
  if (!form) throw new Error('form not created')
  return form
}

describe('设置弹窗的模型下拉按 modelId 落库', () => {
  let pinia: ReturnType<typeof createPinia>

  beforeEach(() => {
    pinia = createPinia()
    setActivePinia(pinia)
    vi.clearAllMocks()
  })

  function seed(store: ReturnType<typeof useSettingsStore>) {
    store.settings.providers = [provider()]
    store.settings.activeProviderId = 'qwen'
    store.settings.model = 'qwen3.5-plus'
    // 后端保存后回吐 merged（含 providers），客户端据此重建目录。
    vi.mocked(updateUserSettings).mockImplementation(async (snapshot: UserSettings) => ({
      user: snapshot,
      platform: { providers: [], modelCatalog: {}, tierDefaults: {} },
      merged: {
        ...JSON.parse(JSON.stringify(store.settings)),
        providers: JSON.parse(JSON.stringify(store.settings.providers))
      },
      canEditPlatform: false,
      isPlatformAdmin: false,
      isLocalAdmin: false
    }))
  }

  it('三档：选完写 modelId，展示仍用服务商 / 名字', () => {
    const store = useSettingsStore()
    seed(store)
    const form = mountForm(pinia)

    form.selectAgentModeModel('general', 'fast', 'qwen:qwen3.5-plus')

    expect(store.settings.agentModeLlm?.general?.fast).toMatchObject({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
    expect(form.agentModeLlm('general', 'fast')).toMatchObject({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
  })

  it('三档：只有 id 的存量配置也能显示出模型名', () => {
    const store = useSettingsStore()
    seed(store)
    store.settings.agentModeLlm = {
      general: { fast: { modelId: ID_A } as never }
    }
    const form = mountForm(pinia)

    expect(form.agentModeLlm('general', 'fast')).toMatchObject({
      providerId: 'qwen',
      model: 'qwen3.5-plus'
    })
  })

  it('管道档位：选完写 *ModelId，清空回「继承」', () => {
    const store = useSettingsStore()
    seed(store)
    const form = mountForm(pinia)

    form.selectPipelineTierModel('verify', 'fast', 'qwen:wan-video')
    expect(store.settings.computerPipelineLlm?.byTier?.fast).toMatchObject({
      verifyProviderId: 'qwen',
      verify: 'wan-video',
      verifyModelId: ID_B
    })
    expect(form.pipelineTierValue('verify', 'fast')).toBe('qwen:wan-video')

    form.selectPipelineTierModel('verify', 'fast', '')
    expect(store.settings.computerPipelineLlm?.byTier?.fast?.verifyModelId).toBeUndefined()
    expect(form.pipelineTierValue('verify', 'fast')).toBe('')
  })

  it('管道全局槽位：选完写 *ModelId', () => {
    const store = useSettingsStore()
    seed(store)
    const form = mountForm(pinia)

    form.selectComputerPipelineLocate('qwen:qwen3.5-plus')
    expect(store.settings.computerPipelineLlm?.locateModelId).toBe(ID_A)
    expect(form.computerPipelineLocateValue()).toBe('qwen:qwen3.5-plus')
  })

  it('媒体生成：选完写 modelId，并同步下拉回显', async () => {
    const store = useSettingsStore()
    seed(store)
    const form = mountForm(pinia)

    await form.selectMediaModelWithProvider('imageGeneration', 'qwen:wan-video')

    expect(store.getMediaModelOverride('imageGeneration')).toEqual({
      providerId: 'qwen',
      model: 'wan-video',
      modelId: ID_B
    })
    expect(form.mediaImageGenerationModel.value).toBe('qwen:wan-video')
  })

  it('联网搜索 / 媒体理解：选完写 modelId', () => {
    const store = useSettingsStore()
    seed(store)
    const form = mountForm(pinia)

    form.selectWebSearchModel('qwen:qwen3.5-plus')
    expect(store.settings.webSearchLlm).toMatchObject({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })

    form.selectMediaUnderstandingModel('image', 'qwen:qwen3.5-plus')
    expect(store.settings.mediaUnderstanding?.image).toMatchObject({
      providerId: 'qwen',
      model: 'qwen3.5-plus',
      modelId: ID_A
    })
  })
})
