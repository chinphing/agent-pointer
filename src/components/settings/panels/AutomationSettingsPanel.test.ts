// @vitest-environment happy-dom
//
// 定时任务的模型档位（performanceMode）：
//
// - 列表里每一行都要显示当前档位，并能直接改（改动即 PATCH）；
// - 老任务（档位为 NULL）显示「跟随默认」，不能显示空白；
// - 创建表单能选档位，且请求体真的带上它。
//
// 这里挂载真实面板，只 mock IPC 层，断言实际发出的 create / update 请求体。
import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../../i18n'
import type { CronJob } from '../../../types/automation'

const apiState = vi.hoisted(() => ({
  jobs: [] as unknown[],
  listCronJobs: vi.fn(async () => apiState.jobs),
  listCronDeliveryTargets: vi.fn(async () => [] as unknown[]),
  listAgents: vi.fn(async () => [] as unknown[]),
  createCronJob: vi.fn(async (input: unknown) => input),
  updateCronJob: vi.fn(async (_id: string, input: unknown) => input),
  deleteCronJob: vi.fn(async () => true),
  getWebhookConfig: vi.fn(async () => ({
    sources: [],
    urlTemplate: '',
    legacyConfigured: false
  })),
  setWebhookSourceToken: vi.fn(),
  patchWebhookSource: vi.fn(),
  clearWebhookSourceToken: vi.fn(),
  clearWebhookLegacyToken: vi.fn(),
  revealWebhookSourceToken: vi.fn()
}))

vi.mock('../../../lib/api', () => apiState)

// 桌面端：不加载 webhook 区块，避免拉取无关状态。
vi.mock('../../../lib/runtime', () => ({ isTauriRuntime: () => true }))

const chatState = vi.hoisted(() => ({
  currentId: 'conv-current',
  current: { id: 'conv-current', title: '当前会话', updatedAt: 100 } as {
    id: string
    title: string
    updatedAt: number
  } | null,
  conversations: [] as Array<{ id: string; title: string; updatedAt: number }>,
  hasMoreConversations: false,
  loadingMoreConversations: false,
  loadMoreConversations: vi.fn(async () => {}),
  selectConversation: vi.fn(),
  openCronConversation: vi.fn(),
  openWebhookConversation: vi.fn()
}))

vi.mock('../../../stores/chat', () => ({
  useChatStore: () => chatState
}))

import AutomationSettingsPanel from './AutomationSettingsPanel.vue'

const mountedApps: Array<ReturnType<typeof createApp>> = []

function job(overrides: Partial<CronJob> = {}): CronJob {
  return {
    id: 'cron-a1',
    label: '每日日报',
    cronExpr: '0 0 9 * * *',
    scheduleKind: 'cron',
    conversationId: 'cron:cron-a1',
    promptText: '汇总今天的消息',
    enabled: true,
    createdAtMs: 0,
    ...overrides
  }
}

async function settle() {
  for (let i = 0; i < 3; i += 1) {
    await Promise.resolve()
    await nextTick()
  }
}

function mountPanel(): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(AutomationSettingsPanel)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

/** 档位下拉（同时含「跟随默认」空值与 fast/standard/expert）。 */
function tierSelects(host: HTMLElement): HTMLSelectElement[] {
  return [...host.querySelectorAll('select')].filter(select => {
    const values = [...select.options].map(o => o.value)
    return values.includes('') && values.includes('expert')
  }) as HTMLSelectElement[]
}

function buttonByText(host: HTMLElement, text: string): HTMLButtonElement {
  const found = [...host.querySelectorAll('button')].find(
    b => (b.textContent ?? '').trim() === text
  )
  expect(found, `找不到按钮：${text}`).toBeTruthy()
  return found as HTMLButtonElement
}

function setNativeValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  el.value = value
  el.dispatchEvent(new Event('input'))
}

beforeEach(() => {
  i18n.global.locale.value = 'zh-CN'
  apiState.jobs = []
  chatState.currentId = 'conv-current'
  chatState.current = { id: 'conv-current', title: '当前会话', updatedAt: 100 }
  chatState.conversations = []
  chatState.hasMoreConversations = false
  chatState.loadingMoreConversations = false
  vi.clearAllMocks()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('AutomationSettingsPanel 定时任务档位', () => {
  it('老任务没有档位时显示「跟随默认」而不是空白', async () => {
    apiState.jobs = [job({ performanceMode: null })]
    const host = mountPanel()
    await settle()

    const [select] = tierSelects(host)
    expect(select).toBeTruthy()
    expect(select.value).toBe('')
    expect(select.selectedOptions[0]?.textContent?.trim()).toBe('跟随默认')
  })

  it('已有档位显示当前档位', async () => {
    apiState.jobs = [job({ performanceMode: 'expert' })]
    const host = mountPanel()
    await settle()

    const [select] = tierSelects(host)
    expect(select.value).toBe('expert')
    expect(select.selectedOptions[0]?.textContent?.trim()).toBe('高级')
  })

  it('在列表里改档位立即 PATCH，并清空时传空串', async () => {
    apiState.jobs = [job({ performanceMode: 'fast' })]
    const host = mountPanel()
    await settle()

    const [select] = tierSelects(host)
    select.value = 'expert'
    select.dispatchEvent(new Event('change'))
    await settle()

    expect(apiState.updateCronJob).toHaveBeenCalledWith('cron-a1', {
      performanceMode: 'expert'
    })

    const [reselect] = tierSelects(host)
    reselect.value = ''
    reselect.dispatchEvent(new Event('change'))
    await settle()

    expect(apiState.updateCronJob).toHaveBeenLastCalledWith('cron-a1', {
      performanceMode: ''
    })
  })

  it('创建时把选中的档位带进请求体（默认跟随默认）', async () => {
    const host = mountPanel()
    await settle()

    buttonByText(host, '新建').click()
    await settle()

    const nameInput = host.querySelector('input.input-base') as HTMLInputElement
    const promptInput = host.querySelector('textarea.input-base') as HTMLTextAreaElement
    setNativeValue(nameInput, '每小时巡检')
    setNativeValue(promptInput, '检查一次')

    const formTiers = tierSelects(host)
    const formTier = formTiers[formTiers.length - 1]
    expect(formTier).toBeTruthy()
    // 新任务默认「跟随默认」，不能悄悄套某个档位。
    expect(formTier.value).toBe('')
    formTier.value = 'standard'
    formTier.dispatchEvent(new Event('change'))
    await settle()

    buttonByText(host, '创建').click()
    await settle()

    expect(apiState.createCronJob).toHaveBeenCalledTimes(1)
    const payload = apiState.createCronJob.mock.calls[0][0] as {
      performanceMode?: string | null
    }
    expect(payload.performanceMode).toBe('standard')
  })
})

describe('AutomationSettingsPanel 定时任务详情与编辑', () => {
  it('打开编辑面板显示完整信息，保存时提交名称/提示词/档位/投递', async () => {
    apiState.jobs = [
      job({
        id: 'cron-edit',
        label: '旧名称',
        promptText: '旧提示词',
        leadAgentId: 'agent-x',
        performanceMode: 'fast',
        deliver: 'feishu',
        createdAtMs: 1700000000000,
        nextRunAtMs: 1700003600000
      })
    ]
    const host = mountPanel()
    await settle()

    const editBtn = host.querySelector(
      'button[aria-label="编辑任务"]'
    ) as HTMLButtonElement
    expect(editBtn).toBeTruthy()
    editBtn.click()
    await settle()

    const editor = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    expect(editor).toBeTruthy()
    expect(editor.textContent).toContain('cron-edit')
    expect(editor.textContent).toContain('创建时间')

    const nameInput = editor.querySelector('input.input-base') as HTMLInputElement
    const promptInput = editor.querySelector('textarea.input-base') as HTMLTextAreaElement
    expect(nameInput.value).toBe('旧名称')
    expect(promptInput.value).toBe('旧提示词')

    setNativeValue(nameInput, '新名称')
    setNativeValue(promptInput, '新提示词')
    const editTier = [...editor.querySelectorAll('select')].find(s =>
      [...s.options].some(o => o.value === 'expert')
    ) as HTMLSelectElement
    editTier.value = 'expert'
    editTier.dispatchEvent(new Event('change'))
    await settle()

    buttonByText(editor, '保存').click()
    await settle()

    expect(apiState.updateCronJob).toHaveBeenCalledWith('cron-edit', {
      label: '新名称',
      promptText: '新提示词',
      leadAgentId: 'agent-x',
      deliver: 'feishu',
      originConversationId: '',
      performanceMode: 'expert'
    })
  })

  it('修改调度后保存会提交 schedule 与 cronExpr', async () => {
    apiState.jobs = [
      job({
        id: 'cron-schedule',
        label: '每日任务',
        cronExpr: '0 0 9 * * *',
        promptText: '跑一次'
      })
    ]
    const host = mountPanel()
    await settle()

    ;(
      host.querySelector('button[aria-label="编辑任务"]') as HTMLButtonElement
    ).click()
    await settle()

    const editor = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    const timeInput = editor.querySelector('input[type="time"]') as HTMLInputElement
    expect(timeInput).toBeTruthy()
    setNativeValue(timeInput, '10:30')
    await settle()

    buttonByText(editor, '保存').click()
    await settle()

    expect(apiState.updateCronJob).toHaveBeenCalledWith('cron-schedule', {
      label: '每日任务',
      promptText: '跑一次',
      leadAgentId: 'general',
      deliver: '',
      originConversationId: '',
      performanceMode: '',
      schedule: '0 30 10 * * *',
      cronExpr: '0 30 10 * * *'
    })
  })

  it('已完成的一次性任务锁定调度，保存不带调度字段', async () => {
    apiState.jobs = [
      job({
        id: 'cron-once-done',
        label: '一次性提醒',
        scheduleKind: 'once',
        scheduleRaw: '30m',
        cronExpr: '@once',
        enabled: false,
        nextRunAtMs: null,
        lastRunAtMs: 1700000000000,
        promptText: '提醒我'
      })
    ]
    const host = mountPanel()
    await settle()

    ;(
      host.querySelector('button[aria-label="编辑任务"]') as HTMLButtonElement
    ).click()
    await settle()

    const editor = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    expect(editor.textContent).toContain('已完成的一次性任务不可修改调度')
    expect(editor.querySelector('input[type="time"]')).toBeNull()

    buttonByText(editor, '保存').click()
    await settle()

    const payload = apiState.updateCronJob.mock.calls[0][1] as Record<string, unknown>
    expect(payload).not.toHaveProperty('schedule')
    expect(payload).not.toHaveProperty('cronExpr')
  })
})

describe('AutomationSettingsPanel origin 续跑', () => {
  it('从当前会话创建时默认绑定 origin，并与 IM 通道一起提交', async () => {
    apiState.listCronDeliveryTargets.mockResolvedValueOnce([
      {
        deliver: 'feishu',
        channel: 'feishu',
        accountId: 'default',
        label: '飞书',
        recipientId: 'ou_1',
        isGroup: false,
        isHome: true,
        bound: true
      }
    ])
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()

    const nameInput = host.querySelector('input.input-base') as HTMLInputElement
    const promptInput = host.querySelector('textarea.input-base') as HTMLTextAreaElement
    setNativeValue(nameInput, '原会话任务')
    setNativeValue(promptInput, '继续上次的话题')

    const originLabel = [...host.querySelectorAll('label')].find(l =>
      (l.textContent ?? '').includes('在原会话中续跑')
    ) as HTMLElement
    const originCheckbox = originLabel.querySelector('input[type="checkbox"]') as HTMLInputElement
    expect(originCheckbox.checked).toBe(true)
    const originTrigger = host.querySelector('[data-testid="create-origin-trigger"]') as HTMLButtonElement
    expect(originTrigger).toBeTruthy()
    expect(originTrigger.textContent?.trim()).toBe('当前会话')

    const pushLabel = [...host.querySelectorAll('label')].find(l =>
      (l.textContent ?? '').includes('推送到 IM')
    ) as HTMLElement
    ;(pushLabel.querySelector('input[type="checkbox"]') as HTMLInputElement).click()
    await settle()
    const channelLabel = [...host.querySelectorAll('label')].find(
      l => (l.textContent ?? '').trim() === '飞书'
    ) as HTMLElement
    ;(channelLabel.querySelector('input[type="checkbox"]') as HTMLInputElement).click()
    await settle()
    expect(pushLabel.parentElement?.textContent).toContain('飞书')

    buttonByText(host, '创建').click()
    await settle()

    expect(apiState.createCronJob).toHaveBeenCalledTimes(1)
    const payload = apiState.createCronJob.mock.calls[0][0] as {
      deliver?: string | null
      originConversationId?: string | null
    }
    expect(payload.originConversationId).toBe('conv-current')
    expect(payload.deliver).toBe('origin,feishu')
  })

  it('可以在同一行更换 origin 会话', async () => {
    chatState.conversations = [
      { id: 'conv-current', title: '当前会话', updatedAt: 100 },
      { id: 'conv-other', title: '另一个会话', updatedAt: 200 }
    ]
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()

    const nameInput = host.querySelector('input.input-base') as HTMLInputElement
    const promptInput = host.querySelector('textarea.input-base') as HTMLTextAreaElement
    setNativeValue(nameInput, '换会话任务')
    setNativeValue(promptInput, '在另一个会话继续')

    const originTrigger = host.querySelector('[data-testid="create-origin-trigger"]') as HTMLButtonElement
    expect(originTrigger).toBeTruthy()
    expect(originTrigger.textContent?.trim()).toBe('当前会话')
    originTrigger.click()
    await settle()
    const picker = host.querySelector('[data-testid="create-origin-picker"]') as HTMLElement
    const otherOption = [...picker.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '另一个会话'
    ) as HTMLButtonElement
    expect(otherOption).toBeTruthy()
    otherOption.click()
    await settle()
    expect(originTrigger.textContent?.trim()).toBe('另一个会话')

    buttonByText(host, '创建').click()
    await settle()

    const payload = apiState.createCronJob.mock.calls[0][0] as {
      originConversationId?: string | null
      deliver?: string | null
    }
    expect(payload.originConversationId).toBe('conv-other')
    expect(payload.deliver).toBe('origin')
  })

  it('origin 选择器默认按更新时间逆序，并支持过滤', async () => {
    chatState.conversations = [
      { id: 'conv-old', title: '旧会话', updatedAt: 100 },
      { id: 'conv-current', title: '当前会话', updatedAt: 200 },
      { id: 'conv-new', title: '最新会话', updatedAt: 300 },
      { id: 'conv-alpha', title: 'Alpha 项目', updatedAt: 150 },
      { id: 'webhook:github:20261220', title: 'Webhook 会话', updatedAt: 400 },
      { id: 'cron:isolated', title: '定时任务会话', updatedAt: 500 }
    ]
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()

    const originTrigger = host.querySelector('[data-testid="create-origin-trigger"]') as HTMLButtonElement
    originTrigger.click()
    await settle()
    const picker = host.querySelector('[data-testid="create-origin-picker"]') as HTMLElement
    const optionTexts = () =>
      [...picker.querySelectorAll('button')].map(b => (b.textContent ?? '').trim())

    expect(optionTexts()).toEqual(['最新会话', '当前会话', 'Alpha 项目', '旧会话'])

    const search = picker.querySelector('[data-testid="create-origin-search"]') as HTMLInputElement
    setNativeValue(search, 'alpha')
    await settle()
    expect(optionTexts()).toEqual(['Alpha 项目'])
  })

  it('origin 选择器在更新时间相同时按 id 逆序，与最近板块一致', async () => {
    chatState.conversations = [
      { id: 'conv-a', title: '会话 A', updatedAt: 200 },
      { id: 'conv-b', title: '会话 B', updatedAt: 200 }
    ]
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()

    const originTrigger = host.querySelector('[data-testid="create-origin-trigger"]') as HTMLButtonElement
    originTrigger.click()
    await settle()
    const picker = host.querySelector('[data-testid="create-origin-picker"]') as HTMLElement
    const optionTexts = [...picker.querySelectorAll('button')].map(b => (b.textContent ?? '').trim())
    expect(optionTexts).toEqual(['会话 B', '会话 A', '当前会话'])
  })

  it('origin 选择器有更多会话时可以加载更多', async () => {
    chatState.hasMoreConversations = true
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()

    const originTrigger = host.querySelector('[data-testid="create-origin-trigger"]') as HTMLButtonElement
    originTrigger.click()
    await settle()
    const loadMore = [...host.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '加载更多'
    ) as HTMLButtonElement
    expect(loadMore).toBeTruthy()
    loadMore.click()
    await settle()
    expect(chatState.loadMoreConversations).toHaveBeenCalledTimes(1)
  })

  it('编辑已绑定 origin 的任务：取消勾选会清除 origin 并从 deliver 移除', async () => {
    chatState.conversations = [{ id: 'conv-origin', title: '原会话标题', updatedAt: 50 }]
    apiState.jobs = [
      job({
        id: 'cron-origin',
        label: '原会话任务',
        promptText: '继续上次的话题',
        originConversationId: 'conv-origin',
        deliver: 'origin,feishu'
      })
    ]
    const host = mountPanel()
    await settle()
    ;(
      host.querySelector('button[aria-label="编辑任务"]') as HTMLButtonElement
    ).click()
    await settle()
    const editor = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    const originLabel = [...editor.querySelectorAll('label')].find(l =>
      (l.textContent ?? '').includes('在原会话中续跑')
    ) as HTMLElement
    const originCheckbox = originLabel.querySelector('input[type="checkbox"]') as HTMLInputElement
    expect(originCheckbox.checked).toBe(true)
    const originTrigger = editor.querySelector('[data-testid="edit-origin-trigger"]') as HTMLButtonElement
    expect(originTrigger).toBeTruthy()
    expect(originTrigger.textContent?.trim()).toBe('原会话标题')
    originCheckbox.click()
    await settle()
    buttonByText(editor, '保存').click()
    await settle()

    const payload = apiState.updateCronJob.mock.calls[0][1] as Record<string, unknown>
    expect(payload.originConversationId).toBe('')
    expect(payload.deliver).toBe('feishu')
  })

  it('已绑定 origin 的任务点查看会话会打开原会话', async () => {
    apiState.jobs = [
      job({
        id: 'cron-origin',
        label: '原会话任务',
        originConversationId: 'conv-origin',
        deliver: 'origin'
      })
    ]
    const host = mountPanel()
    await settle()
    const viewBtn = host.querySelector('button[title="查看会话"]') as HTMLButtonElement
    expect(viewBtn).toBeTruthy()
    viewBtn.click()
    await settle()
    expect(chatState.selectConversation).toHaveBeenCalledWith('conv-origin')
  })
})
