// @vitest-environment happy-dom

import { createApp, h, nextTick, reactive, type App } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ChatMessage, MediaAttachment } from '../../../../types/chat'
import { i18n } from '../../../../i18n'
import { applyUiLocale } from '../../../../lib/uiLocale'
import AssistantErrorMessage from './AssistantErrorMessage.vue'

const hoisted = vi.hoisted(() => ({
  retryFailedTurn: vi.fn(async () => true),
  store: null as unknown as {
    generating: boolean
    current: { id: string; messages: ChatMessage[] } | null
    retryFailedTurn: (id: string) => Promise<boolean>
  }
}))

vi.mock('../../../../stores/chat', async () => {
  const { reactive: makeReactive } = await import('vue')
  hoisted.store = makeReactive({
    generating: false,
    current: null,
    retryFailedTurn: hoisted.retryFailedTurn
  }) as unknown as typeof hoisted.store
  return { useChatStore: () => hoisted.store }
})

vi.mock('../../../../stores/platformAuth', () => ({
  usePlatformAuthStore: () => ({ isStandalone: true })
}))

const zip: MediaAttachment = {
  id: 'att-1',
  kind: 'file',
  mimeType: 'application/zip',
  fileName: '报销材料.zip',
  sizeBytes: 2048,
  storageRelPath: 'chat-attachments/c1/att-1/报销材料.zip'
}

function userMessage(id: string, content: string, attachments?: MediaAttachment[]): ChatMessage {
  return { id, role: 'user', content, status: 'done', createdAt: 1, ...(attachments ? { attachments } : {}) }
}

function errorMessage(id: string): ChatMessage {
  return {
    id,
    role: 'assistant',
    content: '',
    status: 'error',
    createdAt: 2,
    errorMessage: '容器创建超时'
  }
}

const mountedApps: App[] = []

function mountError(message: ChatMessage): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp({ render: () => h(AssistantErrorMessage, { message }) })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

function retryButton(host: HTMLElement): HTMLButtonElement | null {
  return host.querySelector('[data-testid="assistant-error-retry"]')
}

async function flush() {
  for (let i = 0; i < 3; i += 1) await nextTick()
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  hoisted.retryFailedTurn.mockClear()
  hoisted.retryFailedTurn.mockImplementation(async () => true)
  hoisted.store.generating = false
  hoisted.store.current = null
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('AssistantErrorMessage 重试', () => {
  it('有前置 user 消息时渲染重试按钮，点击后按失败消息重跑原回合', async () => {
    hoisted.store.current = {
      id: 'c1',
      messages: [userMessage('u1', '把这份报销材料过一遍', [zip]), errorMessage('a1')]
    }
    const host = mountError(errorMessage('a1'))
    await flush()

    const button = retryButton(host)
    expect(button).not.toBeNull()
    expect(button!.textContent).toContain('重试')

    button!.click()
    await flush()
    expect(hoisted.retryFailedTurn).toHaveBeenCalledTimes(1)
    expect(hoisted.retryFailedTurn).toHaveBeenCalledWith('a1')
  })

  it('没有前置 user 消息时不渲染重试按钮', async () => {
    hoisted.store.current = { id: 'c1', messages: [errorMessage('a1')] }
    const host = mountError(errorMessage('a1'))
    await flush()
    expect(retryButton(host)).toBeNull()
  })

  it('前置 user 消息既无文字也无附件时不渲染重试按钮', async () => {
    hoisted.store.current = {
      id: 'c1',
      messages: [userMessage('u1', '   '), errorMessage('a1')]
    }
    const host = mountError(errorMessage('a1'))
    await flush()
    expect(retryButton(host)).toBeNull()
  })

  it('重试按钮位于标题行（右上角），不与错误正文同处一个行容器', async () => {
    hoisted.store.current = {
      id: 'c1',
      messages: [userMessage('u1', '原文', [zip]), errorMessage('a1')]
    }
    const host = mountError(errorMessage('a1'))
    await flush()

    const button = retryButton(host)!
    expect(button).not.toBeNull()
    const headerRow = button.parentElement as HTMLElement
    // 与「助手消息异常」标题同一行
    expect(headerRow.textContent).toContain('助手消息异常')
    // 正文不在按钮所在行，长文本不会压到按钮下面
    expect(headerRow.textContent).not.toContain('容器创建超时')
    // 靠右对齐（ml-auto），窄屏换行后仍贴右
    expect(button.className).toContain('ml-auto')
  })

  it('回合进行中按钮禁用，点击不触发重跑', async () => {
    hoisted.store.current = {
      id: 'c1',
      messages: [userMessage('u1', '原文', [zip]), errorMessage('a1')]
    }
    hoisted.store.generating = true
    const host = mountError(errorMessage('a1'))
    await flush()

    const button = retryButton(host)
    expect(button).not.toBeNull()
    expect(button!.disabled).toBe(true)

    button!.click()
    await flush()
    expect(hoisted.retryFailedTurn).not.toHaveBeenCalled()
  })

  it('重试请求未返回前不重复发送（连点保护）', async () => {
    hoisted.store.current = {
      id: 'c1',
      messages: [userMessage('u1', '原文', [zip]), errorMessage('a1')]
    }
    let release: (ok: boolean) => void = () => {}
    hoisted.retryFailedTurn.mockImplementation(
      () => new Promise<boolean>(resolve => { release = resolve })
    )
    const host = mountError(errorMessage('a1'))
    await flush()

    const button = retryButton(host)!
    button.click()
    await flush()
    expect(button.disabled).toBe(true)
    expect(button.textContent).toContain('重试中')

    button.click()
    await flush()
    expect(hoisted.retryFailedTurn).toHaveBeenCalledTimes(1)

    release(true)
    await flush()
    expect(hoisted.retryFailedTurn).toHaveBeenCalledTimes(1)
  })
})
