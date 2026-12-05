// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n, t } from '../i18n'
import { applyUiLocale } from '../lib/uiLocale'
import { useMarkdownCodeCopy } from './useMarkdownCodeCopy'

const mountedApps: Array<ReturnType<typeof createApp>> = []

const Host = defineComponent({
  setup() {
    const root = ref<HTMLElement | null>(null)
    useMarkdownCodeCopy(root, () => 'v1')
    return () => h('div', { ref: root }, [h('div', { class: 'code-block' }, [h('code', null, 'npm run dev')])])
  }
})

beforeEach(() => {
  applyUiLocale('zh-CN')
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  Reflect.deleteProperty(navigator as unknown as Record<string, unknown>, 'clipboard')
  Reflect.deleteProperty(document as unknown as Record<string, unknown>, 'execCommand')
  vi.restoreAllMocks()
})

function mountHost(): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(Host)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

async function flush(): Promise<void> {
  await nextTick()
  await nextTick()
}

function stubClipboard(writeText: () => Promise<void>): void {
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
}

function stubExecCommand(result: boolean): void {
  Object.defineProperty(document, 'execCommand', {
    value: (command: string) => {
      if (command !== 'copy') return false
      // 记下兜底真正交给系统剪贴板的文本。
      const area = document.querySelector('textarea')
      copiedText = area instanceof HTMLTextAreaElement ? area.value : ''
      return result
    },
    configurable: true
  })
}

let copiedText = ''

describe('useMarkdownCodeCopy', () => {
  it('copies through the textarea fallback when the Clipboard API rejects', async () => {
    copiedText = ''
    const writeText = vi.fn(async () => {
      throw new Error('The request is not allowed by the user agent')
    })
    stubClipboard(writeText)
    stubExecCommand(true)

    const host = mountHost()
    await flush()
    const button = host.querySelector('.code-copy-btn')
    expect(button instanceof HTMLButtonElement).toBe(true)
    ;(button as HTMLButtonElement).click()
    await flush()

    // 桌面端 WebView 拒绝 Clipboard API 时，兜底必须真的把代码写进剪贴板。
    expect(writeText).toHaveBeenCalledTimes(1)
    expect(copiedText).toBe('npm run dev')
    expect((button as HTMLButtonElement).title).toBe(t('common.copied'))
    expect((button as HTMLButtonElement).classList.contains('text-success')).toBe(true)
  })

  it('shows a visible failure when both clipboard paths fail', async () => {
    copiedText = ''
    stubClipboard(async () => {
      throw new Error('denied')
    })
    stubExecCommand(false)

    const host = mountHost()
    await flush()
    const button = host.querySelector('.code-copy-btn') as HTMLButtonElement
    button.click()
    await flush()

    // 两条路都失败时不能静默：按钮变红并把 title 换成「复制失败」。
    expect(button.title).toBe(t('common.copyFailed'))
    expect(button.classList.contains('text-danger')).toBe(true)
    expect(button.classList.contains('text-success')).toBe(false)
  })
})
