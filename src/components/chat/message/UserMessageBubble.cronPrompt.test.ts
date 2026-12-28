// @vitest-environment happy-dom

import { createApp, nextTick, reactive } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../../i18n'
import { applyUiLocale } from '../../../lib/uiLocale'
import type { ChatMessage } from '../../../types/chat'
import UserMessageBubble from './UserMessageBubble.vue'

const hoisted = vi.hoisted(() => ({
  chatState: { currentId: 'c1' as string | null, showUiToast: vi.fn() }
}))

vi.mock('../../../stores/chat', () => ({
  useChatStore: () => hoisted.chatState
}))

vi.mock('../../../stores/skills', () => ({
  useSkillsStore: () => ({ skills: [], available: [] })
}))

vi.mock('../../../stores/messageMilestones', () => ({
  useMessageMilestoneStore: () => ({
    isMilestone: () => false,
    isPending: () => false,
    setMilestone: vi.fn(async () => {})
  })
}))

vi.mock('../../../lib/runtime', () => ({ isTauriRuntime: () => true }))

vi.mock('../../../lib/tauri', () => ({
  getChatMediaLocalPath: vi.fn(async () => {
    throw new Error('no local file in test')
  })
}))

vi.mock('../../../lib/clipboardText', () => ({
  writeClipboardText: vi.fn(async () => true)
}))

vi.mock('../../../lib/api', () => ({
  previewChatMedia: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  previewMediaRef: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  revealInFinder: vi.fn(async () => {}),
  openPathWithDefaultApp: vi.fn(async () => {}),
  openChatMedia: vi.fn(async () => {}),
  downloadChatMedia: vi.fn(async () => {}),
  downloadChatMediaRef: vi.fn(async () => {})
}))

/** 与 `crates/pointer-core/src/scheduler.rs` 的 `CRON_USER_HINT` 同形。 */
const CRON_FIXED_PROMPT =
  '[IMPORTANT: You are running as a scheduled cron job. ' +
  'DELIVERY: Your final response will be automatically delivered ' +
  'to the user — do NOT use im_send or try to deliver ' +
  'the output yourself. Just produce your report/output as your ' +
  'final response and the system handles the rest. ' +
  'SILENT: If there is genuinely nothing new to report, respond ' +
  'with exactly "[SILENT]" (nothing else) to suppress delivery. ' +
  'Never combine [SILENT] with content — either report your ' +
  'findings normally, or say [SILENT] and nothing more.]'

const TASK_PROMPT = '检查今天的日报并汇总'

const mountedApps: Array<ReturnType<typeof createApp>> = []

function messageOf(content: string, id = 'u1'): ChatMessage {
  return { id, role: 'user', content, status: 'done', createdAt: 1 }
}

function mountUserBubble(message: ChatMessage): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(UserMessageBubble, { message })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

async function flush() {
  for (let i = 0; i < 4; i += 1) await nextTick()
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  hoisted.chatState.currentId = 'c1'
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('UserMessageBubble cron fixed prompt', () => {
  it('renders the fixed hint as a static chip and keeps the task prompt as body', async () => {
    const host = mountUserBubble(messageOf(`${CRON_FIXED_PROMPT}\n\n${TASK_PROMPT}`))
    await flush()

    const chip = host.querySelector('.cron-fixed-prompt-chip') as HTMLElement
    expect(chip).not.toBeNull()
    expect(chip.tagName).toBe('SPAN')
    expect(chip.textContent).toContain('定时任务')
    expect(chip.textContent).not.toContain('固定提示词')
    // 时钟图标直接放进 chip，不再套一层带底色的方块
    const icon = chip.querySelector('svg')
    expect(icon).not.toBeNull()
    expect(icon!.getAttribute('class')).toContain('h-3.5 w-3.5')
    expect(icon!.getAttribute('class')).toContain('text-muted')
    expect(chip.querySelector('.bg-muted')).toBeNull()
    expect(chip.querySelector('.rounded-\\[4px\\]')).toBeNull()
    // 结构：图标 + 文案两个直接子节点
    expect(chip.children.length).toBe(2)
    expect(chip.children[0].tagName.toLowerCase()).toBe('svg')
    expect(chip.children[1].tagName.toLowerCase()).toBe('span')
    expect(chip.getAttribute('aria-expanded')).toBeNull()
    expect(host.querySelector('.cron-fixed-prompt-chip button')).toBeNull()
    expect(host.querySelector('.cron-fixed-prompt-body')).toBeNull()

    const body = host.querySelector('.md-body') as HTMLElement
    expect(body.textContent).toContain(TASK_PROMPT)
    expect(body.textContent).not.toContain('IMPORTANT')
  })

  it('does not expand the fixed hint on chip clicks', async () => {
    const host = mountUserBubble(messageOf(`${CRON_FIXED_PROMPT}\n\n${TASK_PROMPT}`))
    await flush()

    const chip = host.querySelector('.cron-fixed-prompt-chip') as HTMLElement
    chip.click()
    await flush()
    expect(chip.getAttribute('aria-expanded')).toBeNull()
    expect(host.querySelector('.cron-fixed-prompt-body')).toBeNull()
    expect(host.textContent).not.toContain('You are running as a scheduled cron job')
  })

  it('keeps the static chip when the message changes', async () => {
    const message = reactive<ChatMessage>(
      messageOf(`${CRON_FIXED_PROMPT}\n\n${TASK_PROMPT}`, 'u1')
    )
    const host = mountUserBubble(message)
    await flush()

    message.id = 'u2'
    message.content = `${CRON_FIXED_PROMPT}\n\n另一个任务`
    await flush()
    expect(host.querySelector('.cron-fixed-prompt-chip')).not.toBeNull()
    expect(host.querySelector('.cron-fixed-prompt-body')).toBeNull()
    expect(host.querySelector('.md-body')?.textContent).toContain('另一个任务')
  })

  it('leaves ordinary user messages untouched', async () => {
    const host = mountUserBubble(messageOf('普通消息'))
    await flush()

    expect(host.querySelector('.cron-fixed-prompt-chip')).toBeNull()
    expect(host.querySelector('.md-body')?.textContent).toContain('普通消息')
  })
})
