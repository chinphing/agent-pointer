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
import { createPinia } from 'pinia'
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
  // 技能 / 专家目录（useSummonCatalogs 依赖）
  listSkills: vi.fn(async () => [] as unknown[]),
  listAvailableOrgSkills: vi.fn(async () => [] as unknown[]),
  listPlugins: vi.fn(async () => [] as unknown[]),
  listOrgPlugins: vi.fn(async () => [] as unknown[]),
  refreshOrgCatalog: vi.fn(async () => {}),
  installOrgPlugin: vi.fn(async () => null),
  orgPluginAvatarPath: vi.fn(async () => null),
  skillOrgAvatarPath: vi.fn(async () => null),
  // 定时任务附件上传
  saveChatAttachment: vi.fn(async (_payload: unknown) => 'cronjob-attachments/att-1'),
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

// 默认桌面端（不加载 webhook 区块）；附件上传用例可切换为 web 走 multipart。
const runtimeState = vi.hoisted(() => ({ desktop: true }))
vi.mock('../../../lib/runtime', () => ({ isTauriRuntime: () => runtimeState.desktop }))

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
  for (let i = 0; i < 5; i += 1) {
    await Promise.resolve()
    await nextTick()
  }
  await new Promise(resolve => setTimeout(resolve, 0))
  await nextTick()
}

function mountPanel(): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(AutomationSettingsPanel)
  app.use(createPinia())
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

function promptOf(root: ParentNode): HTMLTextAreaElement {
  const el = root.querySelector('[data-testid="cron-composer-prompt"]') as HTMLTextAreaElement
  expect(el, '找不到定时任务提示词输入框').toBeTruthy()
  return el
}

function modeButtonOf(root: ParentNode): HTMLButtonElement {
  const el = root.querySelector(
    'button[title="模式设置：快速、标准、高级"]'
  ) as HTMLButtonElement
  expect(el, '找不到档位按钮').toBeTruthy()
  return el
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

function originCheckboxOf(host: HTMLElement): HTMLInputElement {
  const label = [...host.querySelectorAll('label')].find(l =>
    (l.textContent ?? '').includes('在原会话中续跑')
  )
  expect(label, '找不到原会话续跑复选框').toBeTruthy()
  return label!.querySelector('input[type="checkbox"]') as HTMLInputElement
}

function setNativeValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  el.value = value
  el.dispatchEvent(new Event('input'))
}

beforeEach(() => {
  i18n.global.locale.value = 'zh-CN'
  runtimeState.desktop = true
  apiState.jobs = []
  apiState.listSkills.mockResolvedValue([])
  apiState.listPlugins.mockResolvedValue([])
  apiState.saveChatAttachment.mockReset()
  apiState.saveChatAttachment.mockResolvedValue('cronjob-attachments/att-1')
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
    const promptInput = promptOf(host)
    setNativeValue(nameInput, '每小时巡检')
    setNativeValue(promptInput, '检查一次')

    // 新任务默认「跟随默认」：不点档位按钮时请求体不带档位（null）。
    buttonByText(host, '创建').click()
    await settle()
    expect(apiState.createCronJob).toHaveBeenCalledTimes(1)
    expect(
      (apiState.createCronJob.mock.calls[0][0] as { performanceMode?: string | null })
        .performanceMode
    ).toBeNull()

    apiState.createCronJob.mockClear()
    buttonByText(host, '新建').click()
    await settle()
    setNativeValue(host.querySelector('input.input-base') as HTMLInputElement, '每小时巡检')
    setNativeValue(promptOf(host), '检查一次')
    modeButtonOf(host).click()
    await settle()
    const expertOption = [...host.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '高级'
    ) as HTMLButtonElement
    expect(expertOption).toBeTruthy()
    expertOption.click()
    await settle()

    buttonByText(host, '创建').click()
    await settle()

    expect(apiState.createCronJob).toHaveBeenCalledTimes(1)
    const payload = apiState.createCronJob.mock.calls[0][0] as {
      performanceMode?: string | null
    }
    expect(payload.performanceMode).toBe('expert')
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
    const promptInput = promptOf(editor)
    expect(nameInput.value).toBe('旧名称')
    expect(promptInput.value).toBe('旧提示词')

    setNativeValue(nameInput, '新名称')
    setNativeValue(promptInput, '新提示词')
    modeButtonOf(editor).click()
    await settle()
    const expertOption = [...editor.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '高级'
    ) as HTMLButtonElement
    expect(expertOption).toBeTruthy()
    expertOption.click()
    await settle()

    buttonByText(editor, '保存').click()
    await settle()

    expect(apiState.updateCronJob).toHaveBeenCalledWith('cron-edit', {
      label: '新名称',
      promptText: '新提示词',
      leadAgentId: 'agent-x',
      deliver: 'feishu',
      originConversationId: '',
      performanceMode: 'expert',
      overlapPolicy: 'skip',
      expertId: '',
      skillIds: [],
      attachments: []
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
      overlapPolicy: 'skip',
      expertId: '',
      skillIds: [],
      attachments: [],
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

  it('编辑时档位按钮能显示并改回「跟随默认」，保存为空串', async () => {
    apiState.jobs = [job({ id: 'cron-default', performanceMode: 'fast' })]
    const host = mountPanel()
    await settle()

    ;(
      host.querySelector('button[aria-label="编辑任务"]') as HTMLButtonElement
    ).click()
    await settle()

    const editor = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    const modeButton = modeButtonOf(editor)
    expect(modeButton.textContent).toContain('快速')

    modeButton.click()
    await settle()
    const items = [...editor.querySelectorAll('.composer-dropdown-item')] as HTMLButtonElement[]
    expect(items.map(el => (el.textContent ?? '').trim())).toEqual([
      '跟随默认',
      '快速',
      '标准',
      '高级'
    ])
    items[0].click()
    await settle()
    expect(modeButton.textContent).toContain('跟随默认')

    buttonByText(editor, '保存').click()
    await settle()

    const payload = apiState.updateCronJob.mock.calls[0][1] as Record<string, unknown>
    expect(payload.performanceMode).toBe('')
  })
})

describe('AutomationSettingsPanel origin 续跑', () => {
  it('从当前会话创建时默认不勾选 origin，勾选后默认当前会话并与 IM 通道一起提交', async () => {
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
    const promptInput = promptOf(host)
    setNativeValue(nameInput, '原会话任务')
    setNativeValue(promptInput, '继续上次的话题')

    const originCheckbox = originCheckboxOf(host)
    expect(originCheckbox.checked).toBe(false)
    expect(host.querySelector('[data-testid="create-origin-trigger"]')).toBeNull()
    originCheckbox.click()
    await settle()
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
    const promptInput = promptOf(host)
    setNativeValue(nameInput, '换会话任务')
    setNativeValue(promptInput, '在另一个会话继续')

    originCheckboxOf(host).click()
    await settle()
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
      { id: 'cron:isolated', title: '定时任务会话', updatedAt: 500 },
      { id: 'cronjob-cron-a1', title: '任务附件会话', updatedAt: 600 }
    ]
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()
    originCheckboxOf(host).click()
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
    originCheckboxOf(host).click()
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
    originCheckboxOf(host).click()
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

describe('AutomationSettingsPanel 任务级专家 / 技能 / 附件', () => {
  it('创建时提交专家、技能与附件；斜杠菜单选技能后从提示词中移除 /query', async () => {
    runtimeState.desktop = false
    apiState.listSkills.mockResolvedValue([
      { id: 'skill-a', name: 'skill-a', displayName: '技能甲', description: '甲', userInvocable: true }
    ])
    apiState.listPlugins.mockResolvedValue([
      { pluginId: 'expert-x', name: '写作专家', isExpert: true, description: '', version: '1.0.0' }
    ])
    apiState.saveChatAttachment.mockResolvedValue('cronjob-cron-x/notes.txt')
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()
    setNativeValue(host.querySelector('input.input-base') as HTMLInputElement, '专家任务')

    // `/` 斜杠菜单：选中技能后提示词里的 `/query` 被移除，技能进入 skillIds
    const prompt = promptOf(host)
    prompt.value = '整理 /'
    prompt.setSelectionRange(prompt.value.length, prompt.value.length)
    prompt.dispatchEvent(new Event('input'))
    await settle()
    expect(host.querySelector('.composer-slash-menu')).toBeTruthy()
    prompt.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    await settle()
    expect(prompt.value).toBe('整理 ')
    expect(host.textContent).toContain('技能甲')

    // 加号菜单：只有技能 / 专家，没有连接器
    ;(host.querySelector('[data-testid="cron-composer-add"]') as HTMLButtonElement).click()
    await settle()
    const addMenu = host.querySelector('[role="menu"]') as HTMLElement
    expect(addMenu).toBeTruthy()
    const addMenuTexts = [...addMenu.querySelectorAll('button')].map(b =>
      (b.textContent ?? '').trim()
    )
    expect(addMenuTexts).not.toContain('连接器')
    const expertTab = [...addMenu.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '专家'
    ) as HTMLButtonElement
    expect(expertTab).toBeTruthy()
    expertTab.click()
    await settle()
    const expertEntry = [...addMenu.querySelectorAll('button')].find(
      b => (b.textContent ?? '').trim() === '写作专家'
    ) as HTMLButtonElement
    expect(expertEntry).toBeTruthy()
    expertEntry.click()
    await settle()
    expect(host.textContent).toContain('写作专家')

    // 上传附件（web 走 File multipart）
    const fileInput = host.querySelector(
      '[data-testid="cron-composer-file-input"]'
    ) as HTMLInputElement
    Object.defineProperty(fileInput, 'files', {
      value: [new File(['hello'], 'notes.txt', { type: 'text/plain' })],
      configurable: true
    })
    fileInput.dispatchEvent(new Event('change'))
    await settle()
    expect(apiState.saveChatAttachment).toHaveBeenCalledTimes(1)
    const uploadPayload = apiState.saveChatAttachment.mock.calls[0][0] as {
      conversationId: string
      attachmentId: string
      fileName: string
      file?: File
    }
    expect(uploadPayload.conversationId).toMatch(/^cronjob-cron-/)
    expect(uploadPayload.fileName).toBe('notes.txt')
    expect(uploadPayload.file).toBeTruthy()
    expect(host.textContent).toContain('notes.txt')

    buttonByText(host, '创建').click()
    await settle()
    expect(apiState.createCronJob).toHaveBeenCalledTimes(1)
    const payload = apiState.createCronJob.mock.calls[0][0] as {
      id: string
      expertId?: string | null
      skillIds?: string[]
      attachments?: Array<Record<string, unknown>>
    }
    expect(payload.expertId).toBe('expert-x')
    expect(payload.skillIds).toEqual(['skill-a'])
    expect(payload.attachments).toEqual([
      {
        id: uploadPayload.attachmentId,
        kind: 'document',
        mimeType: 'text/plain',
        fileName: 'notes.txt',
        sizeBytes: 5,
        storageRelPath: 'cronjob-cron-x/notes.txt'
      }
    ])
    expect(uploadPayload.conversationId).toBe(`cronjob-${payload.id}`)
  })

  it('编辑时回填专家 / 技能 / 附件，并可清空后提交', async () => {
    apiState.listPlugins.mockResolvedValue([
      { pluginId: 'expert-x', name: '写作专家', isExpert: true, description: '', version: '1.0.0' }
    ])
    apiState.listSkills.mockResolvedValue([
      { id: 'skill-a', name: 'skill-a', displayName: '技能甲', description: '甲' }
    ])
    apiState.jobs = [
      job({
        id: 'cron-rich',
        label: '专家任务',
        promptText: '写点东西',
        expertId: 'expert-x',
        skillIds: ['skill-a'],
        attachments: [
          {
            id: 'att-1',
            kind: 'image',
            mimeType: 'image/png',
            fileName: 'cover.png',
            sizeBytes: 2048,
            storageRelPath: 'cronjob-cron-rich/att-1/cover.png'
          }
        ]
      })
    ]
    const host = mountPanel()
    await settle()
    // 列表摘要优先显示专家名
    expect(host.textContent).toContain('写作专家')

    ;(
      host.querySelector('button[aria-label="编辑任务"]') as HTMLButtonElement
    ).click()
    await settle()
    const editor = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    const composer = editor.querySelector('[data-testid="cron-composer"]') as HTMLElement
    expect(composer).toBeTruthy()
    expect(composer.textContent).toContain('技能甲')
    expect(composer.textContent).toContain('cover.png')
    expect(composer.textContent).toContain('写作专家')

    // 原样保存：带回填值
    buttonByText(editor, '保存').click()
    await settle()
    expect(apiState.updateCronJob).toHaveBeenCalledWith('cron-rich', {
      label: '专家任务',
      promptText: '写点东西',
      leadAgentId: 'general',
      deliver: '',
      originConversationId: '',
      performanceMode: '',
      overlapPolicy: 'skip',
      expertId: 'expert-x',
      skillIds: ['skill-a'],
      attachments: [
        {
          id: 'att-1',
          kind: 'image',
          mimeType: 'image/png',
          fileName: 'cover.png',
          sizeBytes: 2048,
          storageRelPath: 'cronjob-cron-rich/att-1/cover.png'
        }
      ]
    })

    // 再次打开并清空专家 / 技能 / 附件
    apiState.updateCronJob.mockClear()
    ;(
      host.querySelector('button[aria-label="编辑任务"]') as HTMLButtonElement
    ).click()
    await settle()
    const editor2 = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    const composer2 = editor2.querySelector('[data-testid="cron-composer"]') as HTMLElement

    const skillRemove = [...composer2.querySelectorAll('button')].find(
      b =>
        b.getAttribute('aria-label') === i18n.global.t('chat.addMenuRemove') &&
        !b.classList.contains('absolute')
    ) as HTMLButtonElement
    expect(skillRemove).toBeTruthy()
    skillRemove.click()
    await settle()

    const attachmentRemove = composer2.querySelector(
      'button[aria-label="移除附件"]'
    ) as HTMLButtonElement
    expect(attachmentRemove).toBeTruthy()
    attachmentRemove.click()
    await settle()

    const clearExpert = composer2.querySelector('button.absolute.right-1') as HTMLButtonElement
    expect(clearExpert).toBeTruthy()
    clearExpert.click()
    await settle()

    buttonByText(editor2, '保存').click()
    await settle()
    expect(apiState.updateCronJob).toHaveBeenCalledTimes(1)
    const cleared = apiState.updateCronJob.mock.calls[0][1] as Record<string, unknown>
    expect(cleared.expertId).toBe('')
    expect(cleared.skillIds).toEqual([])
    expect(cleared.attachments).toEqual([])
  })

  it('附件上传中或上传失败时阻止提交并提示', async () => {
    runtimeState.desktop = false
    apiState.saveChatAttachment.mockImplementationOnce(() => new Promise(() => {}))
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()
    setNativeValue(host.querySelector('input.input-base') as HTMLInputElement, '带附件任务')
    setNativeValue(promptOf(host), '整理附件')

    const fileInput = host.querySelector(
      '[data-testid="cron-composer-file-input"]'
    ) as HTMLInputElement
    Object.defineProperty(fileInput, 'files', {
      value: [new File(['x'], 'pending.txt', { type: 'text/plain' })],
      configurable: true
    })
    fileInput.dispatchEvent(new Event('change'))
    await settle()

    buttonByText(host, '创建').click()
    await settle()
    expect(apiState.createCronJob).not.toHaveBeenCalled()
    expect(host.textContent).toContain(i18n.global.t('settings.automation.attachmentsNotReady'))

    // 上传失败（不可重试的错误）同样阻止提交
    apiState.saveChatAttachment.mockRejectedValueOnce(new Error('unsupported attachment'))
    Object.defineProperty(fileInput, 'files', {
      value: [new File(['y'], 'bad.txt', { type: 'text/plain' })],
      configurable: true
    })
    fileInput.dispatchEvent(new Event('change'))
    await settle()
    buttonByText(host, '创建').click()
    await settle()
    expect(apiState.createCronJob).not.toHaveBeenCalled()
    expect(host.textContent).toContain(i18n.global.t('settings.automation.attachmentsNotReady'))
  })

  it('专家目录未加载或查不到专家时列表摘要回退到 agent 名', async () => {
    apiState.jobs = [
      job({ id: 'cron-fallback', label: '普通任务', leadAgentId: 'general', expertId: 'missing-expert' })
    ]
    const host = mountPanel()
    await settle()
    const labelSpan = [...host.querySelectorAll('span')].find(
      s => (s.textContent ?? '').trim() === '普通任务'
    ) as HTMLElement
    expect(labelSpan).toBeTruthy()
    const titleRow = labelSpan.parentElement as HTMLElement
    expect(titleRow.textContent).toContain('普通任务')
    expect(titleRow.textContent).toContain('通用助手')
    expect(titleRow.textContent).not.toContain('missing-expert')
  })
})

describe('AutomationSettingsPanel 重叠策略', () => {
  it('创建表单默认「跳过本次」，改选「结束后补跑一次」后请求体带上 overlapPolicy', async () => {
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()

    const select = host.querySelector(
      '[data-testid="create-overlap-policy"]'
    ) as HTMLSelectElement
    expect(select).toBeTruthy()
    expect(select.value).toBe('skip')
    expect(select.disabled).toBe(false)
    expect([...select.options].map(o => (o.textContent ?? '').trim())).toEqual([
      '跳过本次',
      '结束后补跑一次'
    ])

    setNativeValue(host.querySelector('input.input-base') as HTMLInputElement, '每小时巡检')
    setNativeValue(promptOf(host), '检查一次')
    select.value = 'coalesce'
    select.dispatchEvent(new Event('change'))
    await settle()

    buttonByText(host, '创建').click()
    await settle()
    expect(apiState.createCronJob).toHaveBeenCalledTimes(1)
    const payload = apiState.createCronJob.mock.calls[0][0] as { overlapPolicy?: string }
    expect(payload.overlapPolicy).toBe('coalesce')
  })

  it('创建时切到一次性调度：下拉固定「结束后补跑一次」并禁用，请求体仍为 coalesce', async () => {
    const host = mountPanel()
    await settle()
    buttonByText(host, '新建').click()
    await settle()

    setNativeValue(host.querySelector('input.input-base') as HTMLInputElement, '一次性提醒')
    setNativeValue(promptOf(host), '提醒我')

    const modeSelect = host.querySelector('select.input-base.w-32') as HTMLSelectElement
    expect(modeSelect).toBeTruthy()
    modeSelect.value = 'onceIn'
    modeSelect.dispatchEvent(new Event('change'))
    await settle()

    const select = host.querySelector(
      '[data-testid="create-overlap-policy"]'
    ) as HTMLSelectElement
    expect(select.value).toBe('coalesce')
    expect(select.disabled).toBe(true)

    buttonByText(host, '创建').click()
    await settle()
    expect(apiState.createCronJob).toHaveBeenCalledTimes(1)
    const payload = apiState.createCronJob.mock.calls[0][0] as { overlapPolicy?: string }
    expect(payload.overlapPolicy).toBe('coalesce')
  })

  it('编辑一次性任务：下拉禁用且固定 coalesce，保存提交 coalesce', async () => {
    apiState.jobs = [
      job({
        id: 'cron-once-open',
        label: '一次性提醒',
        scheduleKind: 'once',
        scheduleRaw: '30m',
        cronExpr: '@once',
        enabled: true,
        nextRunAtMs: 1700000060000,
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
    const select = editor.querySelector('[data-testid="edit-overlap-policy"]') as HTMLSelectElement
    expect(select).toBeTruthy()
    expect(select.value).toBe('coalesce')
    expect(select.disabled).toBe(true)

    buttonByText(editor, '保存').click()
    await settle()
    const payload = apiState.updateCronJob.mock.calls[0][1] as { overlapPolicy?: string }
    expect(payload.overlapPolicy).toBe('coalesce')
  })

  it('编辑普通任务：回填已存的 coalesce，可改回 skip', async () => {
    apiState.jobs = [
      job({ id: 'cron-coal', overlapPolicy: 'coalesce', label: '每日任务' })
    ]
    const host = mountPanel()
    await settle()
    ;(
      host.querySelector('button[aria-label="编辑任务"]') as HTMLButtonElement
    ).click()
    await settle()

    const editor = host.querySelector('[data-testid="cron-job-editor"]') as HTMLElement
    const select = editor.querySelector('[data-testid="edit-overlap-policy"]') as HTMLSelectElement
    expect(select.value).toBe('coalesce')
    expect(select.disabled).toBe(false)

    select.value = 'skip'
    select.dispatchEvent(new Event('change'))
    await settle()
    buttonByText(editor, '保存').click()
    await settle()
    const payload = apiState.updateCronJob.mock.calls[0][1] as { overlapPolicy?: string }
    expect(payload.overlapPolicy).toBe('skip')
  })
})
