// @vitest-environment happy-dom

import { createApp, h, nextTick, reactive, type App } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'
import RunErrorStrip from './RunErrorStrip.vue'

const hoisted = vi.hoisted(() => ({
  retryUserTurn: vi.fn(async () => true),
  openBilling: vi.fn(async () => {}),
  store: null as unknown as {
    generating: boolean
    retryUserTurn: (id: string) => Promise<boolean>
  },
  platformAuth: { isStandalone: true }
}))

vi.mock('../../stores/chat', async () => {
  const { reactive: makeReactive } = await import('vue')
  hoisted.store = makeReactive({
    generating: false,
    retryUserTurn: hoisted.retryUserTurn
  }) as unknown as typeof hoisted.store
  return { useChatStore: () => hoisted.store }
})

vi.mock('../../stores/platformAuth', () => ({
  usePlatformAuthStore: () => hoisted.platformAuth
}))

vi.mock('../../lib/platformUrls', () => ({
  isBalanceExhaustedMessage: (text: string) => text.includes('余额不足'),
  openPlatformBillingPage: hoisted.openBilling
}))

const mountedApps: App[] = []

function mount(props: { text: string; userMessageId: string }): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp({ render: () => h(RunErrorStrip, props) })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

function retryButton(host: HTMLElement): HTMLButtonElement | null {
  return host.querySelector('[data-testid="run-error-retry"]')
}

beforeEach(() => {
  hoisted.retryUserTurn.mockClear()
  hoisted.openBilling.mockClear()
  hoisted.store.generating = false
  hoisted.platformAuth.isStandalone = true
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('RunErrorStrip', () => {
  it('渲染失败原因，并说明这是助手消息异常', () => {
    const host = mount({
      text: 'error sending request for url (https://api.deepseek.com/v1/chat/completions)',
      userMessageId: 'u1'
    })
    expect(host.textContent).toContain('助手消息异常')
    expect(host.textContent).toContain('error sending request for url')
  })

  it('点重试重放失败的那一轮', async () => {
    const host = mount({ text: 'boom', userMessageId: 'u1' })
    const btn = retryButton(host)
    expect(btn).not.toBeNull()

    btn!.click()
    await nextTick()

    expect(hoisted.retryUserTurn).toHaveBeenCalledWith('u1')
  })

  it('没有用户锚点时不给重试按钮（无可重放的回合）', () => {
    const host = mount({ text: 'boom', userMessageId: '' })
    expect(retryButton(host)).toBeNull()
    expect(host.textContent).toContain('boom')
  })

  it('生成中禁用重试，避免并发重放', () => {
    hoisted.store.generating = true
    const host = mount({ text: 'boom', userMessageId: 'u1' })
    expect(retryButton(host)!.disabled).toBe(true)
  })

  it('余额耗尽时给出充值入口', () => {
    hoisted.platformAuth.isStandalone = false
    const host = mount({ text: '账户余额不足，无法继续', userMessageId: 'u1' })
    const recharge = [...host.querySelectorAll('button')].find(b =>
      (b.textContent ?? '').includes('充值')
    )
    expect(recharge).toBeTruthy()
  })
})
