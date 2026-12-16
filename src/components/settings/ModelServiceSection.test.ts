// @vitest-environment happy-dom

import { createApp, nextTick, reactive, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'
import type { ProviderConfig } from '../../types/chat'

const storeState = vi.hoisted(() => {
  const { reactive } = require('vue') as typeof import('vue')
  const settings = reactive({
    providers: [] as ProviderConfig[],
    activeProviderId: 'qwen',
    model: 'qwen3.5-plus',
    temperature: 0.3,
    maxTokens: 64_000
  })
  return {
    settings,
    saveModelService: vi.fn(async () => undefined),
    removeProvider: vi.fn((id: string) => {
      const remaining = settings.providers.filter(provider => provider.id !== id)
      if (settings.activeProviderId === id) {
        const replacement = remaining.find(provider => provider.models.length > 0)
        if (!replacement) return
        settings.activeProviderId = replacement.id
        if (!replacement.models.includes(settings.model)) settings.model = replacement.models[0]
      }
      settings.providers = remaining
    }),
    addProvider: vi.fn(),
    updateProvider: vi.fn(),
    setActiveProvider: vi.fn()
  }
})

const platformAuthState = vi.hoisted(() => {
  const { ref } = require('vue') as typeof import('vue')
  return { isStandalone: ref(false) }
})

vi.mock('../../stores/settings', () => ({
  useSettingsStore: () => storeState
}))

vi.mock('../../stores/platformAuth', () => ({
  usePlatformAuthStore: () => ({
    get isStandalone() {
      return platformAuthState.isStandalone.value
    }
  })
}))

vi.mock('../../composables/useRuntimeParams', () => ({
  DEFAULT_CONTEXT_BUDGET_TOKENS: 262_144,
  DEFAULT_MODEL_MAX_TOKENS: 64_000,
  DEFAULT_MODEL_TEMPERATURE: 0.3,
  buildCustomModelEntryFromProvider: vi.fn(),
  patchProviderModelCapability: vi.fn(),
  pruneInheritedModelConfigs: vi.fn((value: unknown) => value),
  sanitizeProviderModelConfigs: vi.fn((value: unknown) => value),
  useRuntimeParams: () => ({
    params: ref({}),
    patch: vi.fn(),
    reset: vi.fn(),
    extraBodyJson: () => '',
    setExtraBodyJson: () => ({ ok: true as const }),
    maxTokens: () => 64_000,
    setMaxTokens: vi.fn(),
    contextBudgetTokens: () => 262_144,
    setContextBudgetTokens: vi.fn(),
    thinkingIntensity: () => '',
    setThinkingIntensity: vi.fn(),
    temperature: () => 0.3,
    setTemperature: vi.fn(),
    topP: () => 1,
    setTopP: vi.fn(),
    reasoningOn: () => false,
    setReasoningOn: vi.fn()
  })
}))

import ModelServiceSection from './ModelServiceSection.vue'

const mountedApps: Array<ReturnType<typeof createApp>> = []

function provider(id: string, source?: 'user' | 'platform'): ProviderConfig {
  return {
    id,
    name: id === 'qwen' ? '千问' : '本地模型',
    baseUrl: id === 'qwen' ? 'https://dashscope.aliyuncs.com/compatible-mode/v1' : 'http://127.0.0.1:8000/v1',
    apiKey: `${id}-key`,
    models: [id === 'qwen' ? 'qwen3.5-plus' : 'local-model'],
    modelConfigs: {},
    source
  }
}

async function settle() {
  await Promise.resolve()
  await nextTick()
  await Promise.resolve()
  await nextTick()
}

function mountSection() {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(ModelServiceSection, {
    form: { platformReadOnly: ref(false) }
  })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

beforeEach(() => {
  i18n.global.locale.value = 'zh-CN'
  platformAuthState.isStandalone.value = false
  storeState.settings.providers = [provider('qwen', 'platform'), provider('local')]
  storeState.settings.activeProviderId = 'qwen'
  storeState.settings.model = 'qwen3.5-plus'
  vi.clearAllMocks()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('ModelServiceSection', () => {
  it('only exposes delete for custom providers and waits for confirmation before persisting', async () => {
    const host = mountSection()
    await settle()

    expect(host.querySelector('[aria-label="删除 千问"]')).toBeNull()
    const removeCustom = host.querySelector<HTMLButtonElement>('[aria-label="删除 本地模型"]')
    expect(removeCustom).toBeTruthy()

    removeCustom!.click()
    await settle()

    expect(document.body.textContent).toContain('确认删除模型服务')
    expect(document.body.textContent).toContain('本地模型')
    expect(storeState.removeProvider).not.toHaveBeenCalled()
    expect(storeState.saveModelService).not.toHaveBeenCalled()

    ;[...document.body.querySelectorAll<HTMLButtonElement>('button')]
      .find(button => button.textContent === '确认删除')!
      .click()
    await settle()

    expect(storeState.removeProvider).toHaveBeenCalledWith('local')
    expect(storeState.saveModelService).toHaveBeenCalledWith(expect.objectContaining({
      activeProviderId: 'qwen',
      model: 'qwen3.5-plus',
      providers: [expect.objectContaining({ id: 'qwen', apiKey: '', source: 'platform' })]
    }))
  })

  it('does not modify state when deletion confirmation is cancelled', async () => {
    const host = mountSection()
    await settle()

    host.querySelector<HTMLButtonElement>('[aria-label="删除 本地模型"]')!.click()
    await settle()
    ;[...document.body.querySelectorAll<HTMLButtonElement>('button')]
      .find(button => button.textContent === '取消')!
      .click()
    await settle()

    expect(storeState.settings.providers.map(provider => provider.id)).toEqual(['qwen', 'local'])
    expect(storeState.removeProvider).not.toHaveBeenCalled()
    expect(storeState.saveModelService).not.toHaveBeenCalled()
  })

  it('restores the custom provider when persistence fails', async () => {
    storeState.saveModelService.mockRejectedValueOnce(new Error('disk unavailable'))
    const host = mountSection()
    await settle()

    host.querySelector<HTMLButtonElement>('[aria-label="删除 本地模型"]')!.click()
    await settle()
    ;[...document.body.querySelectorAll<HTMLButtonElement>('button')]
      .find(button => button.textContent === '确认删除')!
      .click()
    await settle()

    expect(storeState.settings.providers.map(provider => provider.id)).toEqual(['qwen', 'local'])
    expect(storeState.settings.activeProviderId).toBe('qwen')
    expect(storeState.settings.model).toBe('qwen3.5-plus')
    expect(host.textContent).toContain('删除服务失败，请重试')
  })

  it('hides the platform entry once the user forked the same provider', async () => {
    // 编辑平台注入项会 fork 出同 id 的 user 服务商；平台那条必须被遮蔽，
    // 否则同一个服务商会显示两次。
    storeState.settings.providers = [
      provider('qwen', 'platform'),
      provider('qwen', 'user'),
      provider('local')
    ]
    const host = mountSection()
    await settle()

    expect(host.querySelectorAll('[aria-label="编辑 千问"]').length).toBe(1)
    expect(host.querySelector('[aria-label="编辑 本地模型"]')).toBeTruthy()
  })

  it('edits providers that have no source field instead of reporting providerMissing', async () => {
    // 老数据没有 source：展示上算「自定义」，编辑保存也必须算自定义，
    // 否则卡片能点开、保存却报「找不到要更新的服务商」。
    const host = mountSection()
    await settle()

    host.querySelector<HTMLButtonElement>('[aria-label="编辑 本地模型"]')!.click()
    await settle()
    // 编辑弹窗 teleport 到 body，不在组件根节点里。
    ;[...document.body.querySelectorAll<HTMLButtonElement>('button')]
      .find(button => button.textContent?.trim() === '保存')!
      .click()
    await settle()

    expect(document.body.textContent).not.toContain('找不到要更新的服务商')
    expect(storeState.updateProvider).toHaveBeenCalled()
  })

  it('shows standalone configured providers as read-only platform services', async () => {
    platformAuthState.isStandalone.value = true
    const host = mountSection()
    await settle()

    expect(host.textContent).toContain('平台服务')
    expect(host.textContent).toContain('[[llm_providers]]')
    expect(host.textContent).toContain('只读')
    expect(host.querySelector('[aria-label="删除 千问"]')).toBeNull()
    expect(host.querySelector('[aria-label="编辑 千问"]')).toBeNull()
    expect(host.querySelector('[aria-label="删除 本地模型"]')).toBeTruthy()
    expect(host.querySelector('[aria-label="编辑 本地模型"]')).toBeTruthy()
  })

  it('hides the platform section in standalone when no provider is configured', async () => {
    platformAuthState.isStandalone.value = true
    storeState.settings.providers = [provider('local')]
    storeState.settings.activeProviderId = 'local'
    storeState.settings.model = 'local-model'
    const host = mountSection()
    await settle()

    expect(host.textContent).not.toContain('平台服务')
    expect(host.textContent).toContain('自定义服务')
  })

  it('leads with the API key and keeps preset URL and models out of the advanced fields', async () => {
    const host = mountSection()
    await settle()

    ;[...host.querySelectorAll<HTMLButtonElement>('button')]
      .find(button => button.textContent?.includes('添加服务'))!
      .click()
    await settle()

    const dialog = document.body
    expect(dialog.textContent).toContain('填入 API Key。地址和模型已预设。')
    // 常用四个直接露出，其余收进「更多服务商」
    const buttonLabels = () =>
      [...dialog.querySelectorAll('button')].map(b => b.textContent?.trim() ?? '')
    const has = (text: string) => buttonLabels().some(l => l.includes(text))
    expect(has('Kimi')).toBe(true)
    expect(has('OpenAI')).toBe(true)
    expect(has('其他')).toBe(true)
    expect(has('GLM')).toBe(true)
    expect(has('DeepSeek')).toBe(false)
    expect(has('MiMo')).toBe(false)
    expect(has('百炼')).toBe(false)
    // 展开后其余服务商出现
    buttonLabels()
    ;[...dialog.querySelectorAll<HTMLButtonElement>('button')]
      .find(b => b.textContent?.includes('更多服务商'))!
      .click()
    await settle()
    expect(has('DeepSeek')).toBe(true)
    expect(has('MiMo')).toBe(true)
    ;[...dialog.querySelectorAll<HTMLButtonElement>('button')]
      .find(b => b.textContent?.trim() === 'DeepSeek')!
      .click()
    await settle()
    expect(dialog.textContent).toContain('https://api.deepseek.com/v1')
    expect(dialog.textContent).toContain('deepseek-flash')
    expect(dialog.textContent).not.toContain('模型参数')
    expect(dialog.querySelector('#provider-api-key')).toBeTruthy()

    ;[...dialog.querySelectorAll<HTMLButtonElement>('button')]
      .find(button => button.textContent?.trim() === 'MiMo')!
      .click()
    await settle()

    expect(dialog.textContent).toContain('https://api.xiaomimimo.com/v1')
    expect(dialog.textContent).toContain('mimo-v2.6-pro')
    expect(dialog.textContent).not.toContain('服务 ID')

    ;[...dialog.querySelectorAll<HTMLButtonElement>('button')]
      .find(button => button.textContent?.includes('高级'))!
      .click()
    await settle()

    expect(dialog.textContent).toContain('服务 ID')
    expect(dialog.textContent).toContain('模型参数')
    const idInput = [...dialog.querySelectorAll('input')].find(
      input => (input as HTMLInputElement).value === 'mimo'
    ) as HTMLInputElement
    expect(idInput.value).toBe('mimo')
  })
})
