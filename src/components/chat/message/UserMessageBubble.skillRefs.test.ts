// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../../i18n'
import { applyUiLocale } from '../../../lib/uiLocale'
import type { ChatMessage } from '../../../types/chat'
import UserMessageBubble from './UserMessageBubble.vue'

const hoisted = vi.hoisted(() => ({
  chatState: { currentId: 'c1' as string | null, showUiToast: vi.fn() },
  writeClipboardText: vi.fn(async (_text: string) => true)
}))

vi.mock('../../../stores/chat', () => ({
  useChatStore: () => hoisted.chatState
}))

vi.mock('../../../stores/skills', () => ({
  useSkillsStore: () => ({
    skills: [{ id: 'skill-pdf', name: 'pdf', displayName: 'PDF 处理' }],
    available: []
  })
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
  writeClipboardText: hoisted.writeClipboardText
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

const mountedApps: Array<ReturnType<typeof createApp>> = []

function skillBlock(name: string, path: string, body: string): string {
  return `<skill>\n<name>${name}</name>\n<path>${path}</path>\n${body}\n</skill>`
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
  hoisted.writeClipboardText.mockClear()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('UserMessageBubble skill refs', () => {
  it('renders read-only skill chips inside the bubble from trailing <skill> blocks', async () => {
    const content = `帮我处理这个文档\n\n${skillBlock('pdf', '/skills/pdf/SKILL.md', '# PDF\n正文不应出现在气泡')}`
    const host = mountUserBubble({
      id: 'u1',
      role: 'user',
      content,
      status: 'done',
      createdAt: 1,
      uiBindings: { skillIds: ['skill-pdf'] }
    })
    await flush()

    const bubble = host.querySelector('.message-user-bubble') as HTMLElement
    expect(bubble).not.toBeNull()
    const chips = bubble.querySelectorAll('.skill-ref-chips > div')
    expect(chips.length).toBe(1)
    expect(chips[0].textContent).toContain('PDF 处理')
    // title 与输入框 chip 一致：显示名，而不是技能 id。
    expect(chips[0].querySelector('[title]')?.getAttribute('title')).toBe('PDF 处理')
    // 只读 chip：无删除按钮、无展开、无正文。
    expect(bubble.querySelector('.skill-ref-chips button')).toBeNull()
    expect(bubble.querySelector('.skill-ref-chips [aria-expanded]')).toBeNull()
    expect(bubble.textContent).not.toContain('正文不应出现在气泡')
    expect(bubble.textContent).not.toContain('<skill>')
    expect(bubble.querySelector('.md-body')?.textContent).toContain('帮我处理这个文档')
  })

  it('shows chips from uiBindings.skillIds even without injected blocks', async () => {
    const host = mountUserBubble({
      id: 'u2',
      role: 'user',
      content: '纯文本消息',
      status: 'done',
      createdAt: 1,
      uiBindings: { skillIds: ['skill-pdf'] }
    })
    await flush()

    const bubble = host.querySelector('.message-user-bubble') as HTMLElement
    expect(bubble).not.toBeNull()
    expect(bubble.querySelector('.skill-ref-chips')?.textContent).toContain('PDF 处理')
    expect(bubble.querySelector('.md-body')?.textContent).toContain('纯文本消息')
  })

  it('dedupes skillIds and injected blocks for the same skill', async () => {
    const host = mountUserBubble({
      id: 'u3',
      role: 'user',
      content: `任务\n\n${skillBlock('pdf', '/skills/pdf/SKILL.md', 'body')}`,
      status: 'done',
      createdAt: 1,
      uiBindings: { skillIds: ['skill-pdf'] }
    })
    await flush()

    const bubble = host.querySelector('.message-user-bubble') as HTMLElement
    expect(bubble.querySelectorAll('.skill-ref-chips > div').length).toBe(1)
  })

  it('copies only the user text, not the injected skill body', async () => {
    const host = mountUserBubble({
      id: 'u4',
      role: 'user',
      content: `复制我\n\n${skillBlock('pdf', '/skills/pdf/SKILL.md', 'SECRET BODY')}`,
      status: 'done',
      createdAt: 1,
      uiBindings: { skillIds: ['skill-pdf'] }
    })
    await flush()

    const buttons = Array.from(host.querySelectorAll('button'))
    const copy = buttons.find(b => (b.getAttribute('title') ?? '').includes('复制') || (b.getAttribute('aria-label') ?? '').includes('复制'))
    expect(copy).toBeTruthy()
    copy!.click()
    await flush()
    expect(hoisted.writeClipboardText).toHaveBeenCalled()
    const copied = hoisted.writeClipboardText.mock.calls[0]?.[0] ?? ''
    expect(copied).toContain('复制我')
    expect(copied).not.toContain('SECRET BODY')
    expect(copied).not.toContain('<skill>')
  })
})
