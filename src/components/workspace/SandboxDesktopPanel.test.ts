// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n, t } from '../../i18n'
import { applyUiLocale } from '../../lib/uiLocale'

/** 记录 noVNC 实例，方便断言"什么时候连、什么时候断、带了什么密码"。 */
const rfbInstances: MockRfb[] = []

class MockRfb {
  static lastOptions: Record<string, unknown> | null = null

  listeners = new Map<string, (event: Event) => void>()
  viewOnly = true
  focusOnClick = false
  scaleViewport = false
  clipViewport = true
  dragViewport = true
  focused = 0
  blurred = 0
  disconnected = 0
  /** 往远端写的剪贴板文本（本地 → 远端）。 */
  pasted: string[] = []

  constructor(
    public target: HTMLElement,
    public url: string,
    public options?: Record<string, unknown>
  ) {
    MockRfb.lastOptions = options ?? null
    rfbInstances.push(this)
  }

  addEventListener(type: string, listener: (event: Event) => void) {
    this.listeners.set(type, listener)
  }

  removeEventListener(type: string) {
    this.listeners.delete(type)
  }

  emit(type: string, event: Event = new Event(type)) {
    this.listeners.get(type)?.(event)
  }

  disconnect() {
    this.disconnected += 1
  }

  focus() {
    this.focused += 1
  }

  blur() {
    this.blurred += 1
  }

  clipboardPasteFrom(text: string) {
    this.pasted.push(text)
  }
}

vi.mock('@novnc/novnc/lib/rfb.js', () => ({ default: MockRfb }))

const pinCalls: Array<[string, boolean]> = []
vi.mock('../../lib/api', () => ({
  setSandboxDesktopActive: (id: string, active: boolean) => {
    pinCalls.push([id, active])
    return Promise.resolve()
  },
}))

const mountedApps: Array<ReturnType<typeof createApp>> = []

beforeEach(() => {
  applyUiLocale('zh-CN')
  rfbInstances.length = 0
  pinCalls.length = 0
  MockRfb.lastOptions = null
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  restoreClipboard()
  vi.restoreAllMocks()
})

async function mountPanel(props: {
  wsUrl: string | null
  password: string | null
  conversationId?: string
}) {
  const { default: SandboxDesktopPanel } = await import('./SandboxDesktopPanel.vue')
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(SandboxDesktopPanel, { conversationId: 'conv-1', ...props })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  await nextTick()
  return { host, app }
}

/** happy-dom 没实现剪贴板，测试里按需替换成可控实现。 */
const originalClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')

function stubClipboard(impl: {
  writeText?: (text: string) => Promise<void>
  readText?: () => Promise<string>
}) {
  Object.defineProperty(navigator, 'clipboard', { value: impl, configurable: true })
}

function restoreClipboard() {
  if (originalClipboard) {
    Object.defineProperty(navigator, 'clipboard', originalClipboard)
  } else {
    delete (navigator as unknown as Record<string, unknown>).clipboard
  }
}

/** 造一个 Cmd/Ctrl+V 的 paste 事件（happy-dom 的 ClipboardEvent 不能塞 clipboardData）。 */
function pasteEvent(text: string) {
  const event = new Event('paste', { bubbles: true, cancelable: true })
  Object.defineProperty(event, 'clipboardData', {
    value: { getData: (type: string) => (type === 'text/plain' ? text : '') },
  })
  return event
}

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0))

function buttonByTitle(host: HTMLElement, title: string) {
  return [...host.querySelectorAll('button')].find((b) => b.getAttribute('title') === title)
}

function buttonContaining(host: HTMLElement, text: string) {
  return [...host.querySelectorAll('button')].find((b) => b.textContent?.includes(text))
}

/** 连上并接管键鼠（剪贴板「本地 → 远端」只在接管态生效）。 */
async function takeControl(host: HTMLElement) {
  const rfb = rfbInstances[0]
  rfb.emit('connect')
  await nextTick()
  const overlay = buttonContaining(host, t('workspace.desktopTakeControl'))
  expect(overlay).toBeTruthy()
  overlay!.click()
  await nextTick()
  expect(rfb.viewOnly).toBe(false)
  return rfb
}

describe('SandboxDesktopPanel', () => {
  it('有 ws 地址时用密码连上，并聚焦画布', async () => {
    await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: 'abcd2345' })

    expect(rfbInstances).toHaveLength(1)
    expect(rfbInstances[0].url).toBe('ws://127.0.0.1:6123/websockify')
    expect(MockRfb.lastOptions).toEqual({ credentials: { password: 'abcd2345' } })
    // 默认只读：容器桌面常常正被 agent 操作，不能一上来就抢键鼠。
    expect(rfbInstances[0].viewOnly).toBe(true)

    rfbInstances[0].emit('connect')
    await nextTick()

    // 只读态不抢焦点
    expect(rfbInstances[0].focused).toBe(0)
    // 整块桌面缩进面板：一屏看全
    expect(rfbInstances[0].scaleViewport).toBe(true)
  })

  it('没有 ws 地址时不建连接，并说明镜像不支持', async () => {
    const { host } = await mountPanel({ wsUrl: null, password: null })

    expect(rfbInstances).toHaveLength(0)
    expect(host.textContent).toContain(t('workspace.desktopUnsupported'))
  })

  it('卸载时断开连接（离开标签页就释放，不留常驻流）', async () => {
    await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    expect(rfbInstances).toHaveLength(1)

    for (const app of mountedApps.splice(0)) app.unmount()

    expect(rfbInstances[0].disconnected).toBe(1)
  })

  it('接管页打开时 pin、关闭时 unpin（避免接管期间被空闲回收）', async () => {
    await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    expect(pinCalls).toEqual([['conv-1', true]])

    for (const app of mountedApps.splice(0)) app.unmount()
    await nextTick()

    expect(pinCalls).toEqual([
      ['conv-1', true],
      ['conv-1', false],
    ])
  })

  it('整块桌面缩进面板，且不再有缩放切换按钮', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const rfb = rfbInstances[0]

    const screen = host.querySelector('.desktop-screen') as HTMLElement
    const canvas = document.createElement('canvas')
    canvas.width = 1920
    canvas.height = 1080
    screen.appendChild(canvas)

    rfb.emit('connect')
    await nextTick()

    // 缩放显示：canvas 交给 noVNC 缩进盒子，承载盒不被撑成 1920×1080。
    expect(rfb.scaleViewport).toBe(true)
    expect(rfb.dragViewport).toBe(false)
    expect(screen.style.width).toBe('')
    expect(screen.style.height).toBe('')

    // 缩放切换按钮已删除。
    expect(
      [...host.querySelectorAll('button')].some((b) => b.getAttribute('title')?.includes('1:1'))
    ).toBe(false)
  })

  it('全屏只铺满顶栏以下，不盖住窗口标题栏', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const root = host.firstElementChild as HTMLElement
    const btn = host.querySelector<HTMLElement>(`[title="${t('workspace.desktopFullscreen')}"]`)
    expect(btn).toBeTruthy()

    btn!.click()
    await nextTick()

    // 回归：全屏必须给窗口控件让出顶部 40px，否则「已接管」那行会被红绿灯/标题压住。
    // macOS 用 pt-10（红绿灯是原生浮层），其它平台用 top-10（保住自绘窗口按钮）。
    expect(root.className).toContain('fixed')
    expect(root.className).toMatch(/\b(pt-10|top-10)\b/)

    // 全屏底衬是纯黑，主题灰在上面看不见——工具栏必须切到高对比配色。
    const toolbar = root.querySelector('.desktop-toolbar') as HTMLElement
    expect(toolbar.className).toContain('is-fullscreen')
    // 未连接时只有全屏按钮常驻，逐个检查更稳。
    const btns = [...toolbar.querySelectorAll('button')]
    expect(btns.length).toBeGreaterThan(0)
    for (const b of btns) expect(b.className).toContain('desktop-toolbar-btn')
  })

  it('点半透明按钮才接管键鼠，Esc/释放退回只读', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const rfb = rfbInstances[0]
    rfb.emit('connect')
    await nextTick()

    expect(rfb.viewOnly).toBe(true)
    // 「已接管」只表示连上了远程桌面，不能说成键鼠已接管。
    expect(host.textContent).toContain(t('workspace.desktopConnected'))
    expect(host.textContent).not.toContain(t('workspace.desktopConnectedControlling'))

    const overlay = [...host.querySelectorAll('button')].find((b) =>
      b.textContent?.includes(t('workspace.desktopTakeControl'))
    )
    expect(overlay).toBeTruthy()

    overlay!.click()
    await nextTick()
    expect(rfb.viewOnly).toBe(false)
    expect(rfb.focused).toBe(1)
    expect(host.textContent).toContain(t('workspace.desktopConnectedControlling'))
    // 接管后遮罩消失，画布直接收键鼠
    expect(
      [...host.querySelectorAll('button')].some((b) =>
        b.textContent?.includes(t('workspace.desktopTakeControl'))
      )
    ).toBe(false)

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await nextTick()
    expect(rfb.viewOnly).toBe(true)
    expect(rfb.blurred).toBe(1)
  })

  it('对端断开后提示可以重连', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    rfbInstances[0].emit('connect')
    await nextTick()
    rfbInstances[0].emit('disconnect')
    await nextTick()

    expect(host.textContent).toContain(t('workspace.desktopDisconnected'))
  })

  describe('剪贴板：远端 → 本地', () => {
    it('收到远端 clipboard 事件就写进本地剪贴板', async () => {
      const writeText = vi.fn(() => Promise.resolve())
      stubClipboard({ writeText })
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()

      rfb.emit('clipboard', new CustomEvent('clipboard', { detail: { text: 'from container' } }))
      await flush()

      expect(writeText).toHaveBeenCalledWith('from container')
      // 写成功后按钮短暂变「已复制」，title 就是轻量提示（不弹 toast）
      expect(buttonByTitle(host, t('workspace.desktopClipboardCopied'))).toBeTruthy()
    })

    it('写不进本地剪贴板时保留文本，按钮点一下再试一次', async () => {
      const writeText = vi
        .fn<(text: string) => Promise<void>>()
        .mockRejectedValueOnce(new Error('NotAllowedError'))
        .mockResolvedValue(undefined)
      stubClipboard({ writeText })
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()

      rfb.emit('clipboard', new CustomEvent('clipboard', { detail: { text: 'keep me' } }))
      await flush()
      expect(writeText).toHaveBeenCalledTimes(1)

      // 文本没丢：按钮还在，标题里就是那段内容
      const btn = buttonByTitle(host, t('workspace.desktopClipboardCopyRemote', { preview: 'keep me' }))
      expect(btn).toBeTruthy()

      btn!.click()
      await flush()

      expect(writeText).toHaveBeenCalledTimes(2)
      expect(writeText).toHaveBeenLastCalledWith('keep me')
      // 成功后只把图标/标题换一下，不弹 toast
      await nextTick()
      expect(btn!.getAttribute('title')).toBe(t('workspace.desktopClipboardCopied'))
    })

    it('没有远端内容时不显示复制按钮', async () => {
      stubClipboard({ writeText: () => Promise.resolve() })
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      rfbInstances[0].emit('connect')
      await nextTick()

      expect(
        [...host.querySelectorAll('button')].some((b) => b.getAttribute('title')?.includes('复制远端剪贴板'))
      ).toBe(false)
    })
  })

  describe('剪贴板：本地 → 远端', () => {
    it('接管态按 Cmd+V 推给远端并吃掉默认行为', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const event = pasteEvent('local text')
      document.body.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual(['local text'])
      expect(event.defaultPrevented).toBe(true)
    })

    it('预览态按 Cmd+V 不往远端写，也不劫持默认行为', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()
      expect(rfb.viewOnly).toBe(true)

      const event = pasteEvent('should stay local')
      document.body.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual([])
      expect(event.defaultPrevented).toBe(false)
      // 预览态连「发送本地剪贴板」按钮都不出现
      expect(buttonByTitle(host, t('workspace.desktopClipboardSendLocal'))).toBeUndefined()
    })

    it('接管态把 Cmd+V 从 noVNC 键盘手里抢下来，但不阻止浏览器粘贴', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()

      // 模拟 noVNC 插进 .desktop-screen 的 canvas（它自己的 keydown 处理器挂在 canvas 上，
      // 会 stopPropagation + preventDefault，把 Cmd+V 的默认粘贴吃掉）
      const screen = host.querySelector('.desktop-screen') as HTMLElement
      const canvas = document.createElement('canvas')
      screen.appendChild(canvas)
      const seen: KeyboardEvent[] = []
      canvas.addEventListener('keydown', (event) => seen.push(event as KeyboardEvent))

      const shortcut = () =>
        new KeyboardEvent('keydown', { key: 'v', metaKey: true, bubbles: true, cancelable: true })

      // 预览态不干预键盘
      const preview = shortcut()
      canvas.dispatchEvent(preview)
      expect(seen).toHaveLength(1)

      // 接管态：不让 noVNC 看到，但也不 preventDefault（否则浏览器不会派发 paste）
      const overlay = buttonContaining(host, t('workspace.desktopTakeControl'))
      overlay!.click()
      await nextTick()
      const controlling = shortcut()
      canvas.dispatchEvent(controlling)

      expect(seen).toHaveLength(1)
      expect(controlling.defaultPrevented).toBe(false)
    })

    it('页面里的输入框粘贴照常走，不被截走', async () => {      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const input = document.createElement('input')
      document.body.append(input)
      const event = pasteEvent('into the input')
      input.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual([])
      expect(event.defaultPrevented).toBe(false)
    })

    it('读不到本地剪贴板时退化成手动粘贴输入框', async () => {
      stubClipboard({ readText: () => Promise.reject(new Error('NotAllowedError')) })
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      buttonByTitle(host, t('workspace.desktopClipboardSendLocal'))!.click()
      await flush()

      const input = host.querySelector<HTMLInputElement>('input')
      expect(input).toBeTruthy()
      input!.value = 'manual text'
      input!.dispatchEvent(new Event('input'))
      await nextTick()
      input!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter' }))
      await nextTick()

      expect(rfb.pasted).toEqual(['manual text'])
      // 发出去后输入框收起
      expect(host.querySelector('input')).toBeNull()
    })

    it('能读到本地剪贴板时直接发送，不弹输入框', async () => {
      stubClipboard({ readText: () => Promise.resolve('from clipboard') })
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      buttonByTitle(host, t('workspace.desktopClipboardSendLocal'))!.click()
      await flush()

      expect(rfb.pasted).toEqual(['from clipboard'])
      expect(host.querySelector('input')).toBeNull()
    })
  })

  it('卸载后解绑 paste 与远端剪贴板监听', async () => {
    const removeSpy = vi.spyOn(window, 'removeEventListener')
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const rfb = await takeControl(host)

    for (const app of mountedApps.splice(0)) app.unmount()
    await nextTick()

    expect(removeSpy).toHaveBeenCalledWith('paste', expect.any(Function))
    expect(rfb.listeners.has('clipboard')).toBe(false)

    // 卸载后再按 Cmd+V 也不会推给远端
    document.body.dispatchEvent(pasteEvent('after unmount'))
    expect(rfb.pasted).toEqual([])
  })
})
