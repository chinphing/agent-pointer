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

vi.mock('../../../stores/chat', () => ({
  useChatStore: () => ({ openWebhookConversation: vi.fn() })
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
