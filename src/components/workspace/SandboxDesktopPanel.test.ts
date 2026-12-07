// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n, t } from '../../i18n'
import { applyUiLocale } from '../../lib/uiLocale'

/** 记录 noVNC 实例，方便断言"什么时候连、什么时候断、带了什么密码"。 */
const rfbInstances: MockRfb[] = []
/** 构造时直接抛错（Firefox 遇到相对 ws 地址就是这样炸的）。 */
let rfbThrows = false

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
  /** 合成给客户机的按键：[keysym, code, down]。 */
  keys: Array<[number, string | null, boolean]> = []

  constructor(
    public target: HTMLElement,
    public url: string,
    public options?: Record<string, unknown>
  ) {
    MockRfb.lastOptions = options ?? null
    if (rfbThrows) throw new SyntaxError("Failed to construct 'WebSocket': The URL is invalid.")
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

  sendKey(keysym: number, code: string | null, down = true) {
    this.keys.push([keysym, code, down])
  }
}

vi.mock('@novnc/novnc/lib/rfb.js', () => ({ default: MockRfb }))

const pinCalls: Array<[string, boolean]> = []
/** 下发给后端的改桌面尺寸请求：[conversationId, width, height]。 */
const sizeCalls: Array<[string, number, number]> = []
/** 改尺寸请求是否失败（容器没了 / xrandr 报错）。 */
let sizeFails = false
/** 容器剪贴板（xclip）的写入记录：非 Latin-1 文本必须走这条，不能走 RFB。 */
const remoteWrites: Array<[string, string]> = []
/** `GET clipboard` 的返回值（容器内 `xclip -o` 的权威文本）。 */
let remoteClipboardText = ''
/** 写容器剪贴板是否失败（没有容器 / xclip 报错）。 */
let remoteWriteFails = false

vi.mock('../../lib/api', () => ({
  setSandboxDesktopActive: (id: string, active: boolean) => {
    pinCalls.push([id, active])
    return Promise.resolve()
  },
  /** 改桌面尺寸：后端在容器里跑 `xrandr --fb`，前端只负责报尺寸。 */
  setSandboxDesktopSize: (id: string, width: number, height: number) => {
    sizeCalls.push([id, width, height])
    return sizeFails
      ? Promise.reject(new Error('sandbox_desktop_resize_failed'))
      : Promise.resolve()
  },
  getSandboxDesktopClipboard: () => Promise.resolve(remoteClipboardText),
  setSandboxDesktopClipboard: (id: string, text: string) => {
    remoteWrites.push([id, text])
    return remoteWriteFails
      ? Promise.reject(new Error('sandbox_desktop_unavailable'))
      : Promise.resolve()
  },
}))

const mountedApps: Array<ReturnType<typeof createApp>> = []

/**
 * happy-dom 的 ResizeObserver 不会真的触发（也不做布局）。这里换成可手动触发的假实现，
 * 才能断言「面板尺寸变了 → 防抖后通知后端」。
 */
class MockResizeObserver {
  static instances: MockResizeObserver[] = []
  observed: Element[] = []
  constructor(public callback: ResizeObserverCallback) {
    MockResizeObserver.instances.push(this)
  }
  observe(el: Element) {
    this.observed.push(el)
  }
  unobserve() {}
  disconnect() {
    this.observed = []
  }
  /** 模拟一次尺寸变化。 */
  trigger() {
    this.callback([], this as unknown as ResizeObserver)
  }
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  rfbInstances.length = 0
  pinCalls.length = 0
  sizeCalls.length = 0
  sizeFails = false
  remoteWrites.length = 0
  remoteClipboardText = ''
  remoteWriteFails = false
  MockRfb.lastOptions = null
  rfbThrows = false
  MockResizeObserver.instances = []
  vi.stubGlobal('ResizeObserver', MockResizeObserver)
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  restoreClipboard()
  restoreFullscreenApi()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

async function mountPanel(props: {
  wsUrl: string | null
  password: string | null
  conversationId?: string
  /** 父组件收到的 `reconnect` 事件（测试里用来断言按钮真的接上了动作）。 */
  onReconnect?: () => void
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

/**
 * happy-dom 不做布局，`getBoundingClientRect()` 永远是 0×0。测「按面板尺寸通知后端」
 * 需要手动给画布容器一个尺寸。
 */
function stubScreenSize(host: HTMLElement, width: number, height: number) {
  const screen = host.querySelector('.desktop-screen') as HTMLElement
  screen.getBoundingClientRect = () =>
    ({
      width,
      height,
      top: 0,
      left: 0,
      right: width,
      bottom: height,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    }) as DOMRect
  return screen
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

/**
 * 模拟浏览器 Fullscreen API（happy-dom 没实现）：给元素补 `requestFullscreen`，
 * 给 document 补 `fullscreenElement` / `exitFullscreen`。
 *
 * 组件判断「是否真全屏」看的是 `document.fullscreenElement === 面板根元素`，所以这里
 * 用一个可写的 `fullscreenTarget` 充当浏览器侧状态——测试里也能直接清掉它来模拟用户
 * 按 Esc / F11 退出（浏览器只会派发 fullscreenchange，不会回调我们的代码）。
 */
let fullscreenTarget: Element | null = null
let requestFullscreenCalls = 0
let exitFullscreenCalls = 0
let requestFullscreenRejects = false

const originalRequestFullscreen = Object.getOwnPropertyDescriptor(
  HTMLElement.prototype,
  'requestFullscreen'
)
const originalFullscreenElement = Object.getOwnPropertyDescriptor(document, 'fullscreenElement')
const originalExitFullscreen = Object.getOwnPropertyDescriptor(document, 'exitFullscreen')

function stubFullscreenApi() {
  fullscreenTarget = null
  requestFullscreenCalls = 0
  exitFullscreenCalls = 0
  requestFullscreenRejects = false
  Object.defineProperty(HTMLElement.prototype, 'requestFullscreen', {
    configurable: true,
    writable: true,
    value: function (this: Element) {
      requestFullscreenCalls += 1
      if (requestFullscreenRejects) return Promise.reject(new Error('NotAllowedError'))
      fullscreenTarget = this
      return Promise.resolve()
    },
  })
  Object.defineProperty(document, 'fullscreenElement', {
    configurable: true,
    get: () => fullscreenTarget,
  })
  Object.defineProperty(document, 'exitFullscreen', {
    configurable: true,
    writable: true,
    value: () => {
      exitFullscreenCalls += 1
      // 浏览器退出全屏后一定会派发 fullscreenchange
      fullscreenTarget = null
      document.dispatchEvent(new Event('fullscreenchange'))
      return Promise.resolve()
    },
  })
}

function restoreFullscreenApi() {
  if (originalRequestFullscreen) {
    Object.defineProperty(HTMLElement.prototype, 'requestFullscreen', originalRequestFullscreen)
  } else {
    delete (HTMLElement.prototype as unknown as Record<string, unknown>).requestFullscreen
  }
  if (originalFullscreenElement) {
    Object.defineProperty(document, 'fullscreenElement', originalFullscreenElement)
  } else {
    delete (document as unknown as Record<string, unknown>).fullscreenElement
  }
  if (originalExitFullscreen) {
    Object.defineProperty(document, 'exitFullscreen', originalExitFullscreen)
  } else {
    delete (document as unknown as Record<string, unknown>).exitFullscreen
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

/**
 * 合成 Ctrl+V 的完整按键序列：先松开宿主修饰键（macOS 的 Cmd 在客户机侧是 Super/Alt，
 * Windows 的 Ctrl 是 Control），再 Ctrl+V —— 否则客户机看到的是 Super+Ctrl+V，不是粘贴。
 */
const CTRL_V_KEYS: Array<[number, string, boolean]> = [
  [0xffeb, 'MetaLeft', false],
  [0xffe9, 'AltLeft', false],
  [0xffe3, 'ControlLeft', false],
  [0xffe3, 'ControlLeft', true],
  [0x76, 'KeyV', true],
  [0x76, 'KeyV', false],
  [0xffe3, 'ControlLeft', false],
]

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
    // 面板塌成 0×0（happy-dom 不做布局）时不发改尺寸请求
    expect(sizeCalls).toEqual([])
  })

  it('窄面板不改桌面尺寸（Chrome 最小窗口宽度会裁掉右侧），保持默认 1920×1080 走缩放', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const rfb = rfbInstances[0]
    // 竖长条面板（就是「只显示一小条」的那个尺寸）：桌面改成 359 宽后，Chromium 窗口仍按
    // 最小宽度（约 500）渲染，右侧被切掉，还不如整块缩放
    stubScreenSize(host, 359, 712)

    rfb.emit('connect')
    await nextTick()

    // 低于 800×600 的门槛：桌面保持默认尺寸，交给 scaleViewport 缩放
    expect(sizeCalls).toEqual([['conv-1', 1920, 1080]])
    // 只是改分辨率，键鼠仍然在用户手里
    expect(rfb.viewOnly).toBe(true)
    // 一屏看全：整块桌面缩进面板，不裁切
    expect(rfb.scaleViewport).toBe(true)
  })

  it('从全屏退回窄面板时把桌面改回 1920×1080（不会停在大尺寸上只看一角）', async () => {
    vi.useFakeTimers()
    try {
      const { host } = await mountPanel({
        wsUrl: 'ws://127.0.0.1:6123/websockify',
        password: null,
      })
      const rfb = rfbInstances[0]
      // 全屏：面板 1800×917，桌面 1:1 铺满
      stubScreenSize(host, 1800, 917)
      rfb.emit('connect')
      await vi.advanceTimersByTimeAsync(0)
      expect(sizeCalls).toEqual([['conv-1', 1800, 917]])

      // 退出全屏后只剩一条窄面板：桌面必须改回默认尺寸（不是跳过），否则比面板还大
      const observer = MockResizeObserver.instances[MockResizeObserver.instances.length - 1]!
      stubScreenSize(host, 359, 712)
      observer.trigger()
      await vi.advanceTimersByTimeAsync(300)

      expect(sizeCalls).toEqual([
        ['conv-1', 1800, 917],
        ['conv-1', 1920, 1080],
      ])
    } finally {
      vi.useRealTimers()
    }
  })

  it('面板尺寸变化时防抖后通知后端，同尺寸不重复发', async () => {
    vi.useFakeTimers()
    try {
      const { host } = await mountPanel({
        wsUrl: 'ws://127.0.0.1:6123/websockify',
        password: null,
      })
      const rfb = rfbInstances[0]
      stubScreenSize(host, 1200, 800)
      rfb.emit('connect')
      await vi.advanceTimersByTimeAsync(0)
      expect(sizeCalls).toEqual([['conv-1', 1200, 800]])

      const observer = MockResizeObserver.instances[MockResizeObserver.instances.length - 1]!
      // 拖窗口：连续三次尺寸变化只该合并成一次请求（300ms 防抖）
      stubScreenSize(host, 1100, 760)
      observer.trigger()
      stubScreenSize(host, 1050, 740)
      observer.trigger()
      stubScreenSize(host, 1000, 720)
      observer.trigger()
      await vi.advanceTimersByTimeAsync(299)
      expect(sizeCalls).toHaveLength(1)
      await vi.advanceTimersByTimeAsync(1)
      expect(sizeCalls).toEqual([
        ['conv-1', 1200, 800],
        ['conv-1', 1000, 720],
      ])

      // 尺寸没变：不重复发（每次改尺寸所有客户端都要重绘一遍）
      observer.trigger()
      await vi.advanceTimersByTimeAsync(300)
      expect(sizeCalls).toHaveLength(2)
    } finally {
      vi.useRealTimers()
    }
  })

  it('画布过小时不通知后端（切标签页/折叠会把容器塌成 0×0）', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const rfb = rfbInstances[0]
    stubScreenSize(host, 0, 0)

    rfb.emit('connect')
    await nextTick()

    // 发 0×0 等于把远端桌面缩成一条线，切回来还得再改一次
    expect(sizeCalls).toEqual([])
    // 但缩放开关照旧打开，尺寸恢复后立刻能看全
    expect(rfb.scaleViewport).toBe(true)

    // 尺寸恢复正常后要能补上（全屏切换走这条路，ResizeObserver 也会兜住）
    stubScreenSize(host, 1200, 793)
    const fullscreen = host.querySelector<HTMLElement>(`[title="${t('workspace.desktopFullscreen')}"]`)
    fullscreen!.click()
    await nextTick()
    await nextTick()

    expect(sizeCalls).toEqual([['conv-1', 1200, 793]])
  })

  it('面板尺寸超过 Xvfb 上限时夹到 1920×1080（服务端还会再钳一次）', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    stubScreenSize(host, 2560, 1440)

    rfbInstances[0].emit('connect')
    await nextTick()

    // xrandr --fb 超过 Xvfb 的 maximum 会直接失败，前端先夹一次省掉一次失败请求
    expect(sizeCalls).toEqual([['conv-1', 1920, 1080]])
  })

  it('改尺寸请求失败只记日志，不影响预览（scaleViewport 兜底）', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    sizeFails = true
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const rfb = rfbInstances[0]
    stubScreenSize(host, 900, 600)

    rfb.emit('connect')
    await nextTick()
    await flush()

    expect(sizeCalls).toEqual([['conv-1', 900, 600]])
    expect(warn).toHaveBeenCalled()
    // 预览照旧：整块桌面缩进面板，不出错误提示
    expect(rfb.scaleViewport).toBe(true)
    expect(host.textContent).not.toContain(t('workspace.desktopError'))
  })

  it('卸载时把桌面恢复成 1920×1080（agent 截图要整块桌面）', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    stubScreenSize(host, 800, 600)
    rfbInstances[0].emit('connect')
    await nextTick()
    expect(sizeCalls).toEqual([['conv-1', 800, 600]])

    for (const app of mountedApps.splice(0)) app.unmount()
    await flush()

    expect(sizeCalls).toEqual([
      ['conv-1', 800, 600],
      ['conv-1', 1920, 1080],
    ])
  })

  it('从没改过尺寸时卸载不发恢复请求（桌面本来就是默认值）', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    stubScreenSize(host, 0, 0)
    rfbInstances[0].emit('connect')
    await nextTick()
    expect(sizeCalls).toEqual([])

    for (const app of mountedApps.splice(0)) app.unmount()
    await flush()

    expect(sizeCalls).toEqual([])
  })

  it('没有 ws 地址时不建连接，并说明镜像不支持', async () => {
    const { host } = await mountPanel({ wsUrl: null, password: null })

    expect(rfbInstances).toHaveLength(0)
    expect(host.textContent).toContain(t('workspace.desktopUnsupported'))
  })

  it('建连抛错时给用户通用文案，同时把真实原因留在控制台', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    rfbThrows = true

    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })

    expect(host.textContent).toContain(t('workspace.desktopError'))
    const logged = warn.mock.calls.flat().map(String).join(' ')
    expect(logged).toContain('sandbox desktop connect failed')
    expect(logged).toContain('The URL is invalid')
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

  it('Fullscreen API 不可用时回落成 CSS 覆盖层：只铺满顶栏以下，不盖住窗口标题栏', async () => {
    // happy-dom 没有 requestFullscreen —— 正好走「API 不可用」这条回落路径
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    const root = host.firstElementChild as HTMLElement
    const btn = host.querySelector<HTMLElement>(`[title="${t('workspace.desktopFullscreen')}"]`)
    expect(btn).toBeTruthy()

    btn!.click()
    await nextTick()

    // 回归：回落态铺满的是应用窗口，必须给窗口控件让出顶部 40px，否则「已接管」那行会被
    // 红绿灯/标题压住。macOS 用 pt-10（红绿灯是原生浮层），其它平台用 top-10（保住自绘窗口按钮）。
    expect(root.className).toContain('fixed')
    expect(root.className).toMatch(/\b(pt-10|top-10)\b/)

    // 全屏底衬是纯黑，主题灰在上面看不见——工具栏必须切到高对比配色。
    const toolbar = root.querySelector('.desktop-toolbar') as HTMLElement
    expect(toolbar.className).toContain('is-fullscreen')
    // connecting 时只有全屏按钮常驻（重连按钮此时故意不出现），逐个检查更稳。
    const btns = [...toolbar.querySelectorAll('button')]
    expect(btns.length).toBeGreaterThan(0)
    for (const b of btns) expect(b.className).toContain('desktop-toolbar-btn')
  })

  describe('全屏：Fullscreen API 优先，CSS 覆盖层兜底', () => {
    /** 工具栏的全屏 / 退出全屏按钮（title 跟着状态变）。 */
    function fullscreenBtn(host: HTMLElement, title: string) {
      return host.querySelector<HTMLElement>(`[title="${title}"]`)
    }

    it('点全屏走 Fullscreen API：真全屏铺满显示器，不再给窗口控件留 40px', async () => {
      stubFullscreenApi()
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const root = host.firstElementChild as HTMLElement
      const enter = fullscreenBtn(host, t('workspace.desktopFullscreen'))
      expect(enter).toBeTruthy()

      enter!.click()
      await nextTick()
      await flush()

      // 请求打在面板根元素上：全屏元素就是它自己（铺满整个显示器）
      expect(requestFullscreenCalls).toBe(1)
      expect(fullscreenTarget).toBe(root)
      // 真全屏没有浏览器 chrome，也没有窗口控件要避让：不留 pt-10 / top-10
      expect(root.className).toContain('fixed')
      expect(root.className).not.toMatch(/\b(pt-10|top-10)\b/)
      // 图标切成「退出全屏」
      expect(fullscreenBtn(host, t('workspace.desktopExitFullscreen'))).toBeTruthy()
    })

    it('requestFullscreen 被拒时回落到 CSS 覆盖层，状态仍是全屏', async () => {
      stubFullscreenApi()
      requestFullscreenRejects = true
      const info = vi.spyOn(console, 'info').mockImplementation(() => {})
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const root = host.firstElementChild as HTMLElement

      fullscreenBtn(host, t('workspace.desktopFullscreen'))!.click()
      await nextTick()
      await flush()

      expect(requestFullscreenCalls).toBe(1)
      // 没进真全屏：回到覆盖层，重新给窗口控件让出顶部 40px
      expect(fullscreenTarget).toBeNull()
      expect(root.className).toContain('fixed')
      expect(root.className).toMatch(/\b(pt-10|top-10)\b/)
      // 仍然算全屏（按钮是「退出全屏」），只是不铺满显示器
      expect(fullscreenBtn(host, t('workspace.desktopExitFullscreen'))).toBeTruthy()
      // 回落只记一条 info，不弹错误
      expect(info).toHaveBeenCalledTimes(1)
      expect(host.textContent).not.toContain(t('workspace.desktopError'))
    })

    it('浏览器侧退出全屏（Esc / F11）时把状态同步回来', async () => {
      stubFullscreenApi()
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const root = host.firstElementChild as HTMLElement

      fullscreenBtn(host, t('workspace.desktopFullscreen'))!.click()
      await nextTick()
      await flush()
      expect(root.className).toContain('fixed')

      // 浏览器自己退（Esc / F11 / 系统手势）：只改自己的状态，然后派发 fullscreenchange
      fullscreenTarget = null
      document.dispatchEvent(new Event('fullscreenchange'))
      await nextTick()

      expect(root.className).not.toContain('fixed')
      expect(fullscreenBtn(host, t('workspace.desktopFullscreen'))).toBeTruthy()
    })

    it('真全屏下 Esc 不重复翻转状态（交给浏览器 + fullscreenchange）', async () => {
      stubFullscreenApi()
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const root = host.firstElementChild as HTMLElement

      fullscreenBtn(host, t('workspace.desktopFullscreen'))!.click()
      await nextTick()
      await flush()

      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await nextTick()

      // 我们不动状态：仍是全屏，等浏览器的 fullscreenchange 回来再复位
      expect(root.className).toContain('fixed')
      expect(fullscreenBtn(host, t('workspace.desktopExitFullscreen'))).toBeTruthy()
      expect(exitFullscreenCalls).toBe(0)
    })

    it('再点一次全屏按钮走 document.exitFullscreen 并复位', async () => {
      stubFullscreenApi()
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const root = host.firstElementChild as HTMLElement

      fullscreenBtn(host, t('workspace.desktopFullscreen'))!.click()
      await nextTick()
      await flush()

      fullscreenBtn(host, t('workspace.desktopExitFullscreen'))!.click()
      await nextTick()
      await flush()

      expect(exitFullscreenCalls).toBe(1)
      expect(fullscreenTarget).toBeNull()
      expect(root.className).not.toContain('fixed')
    })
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

  /**
   * Firefox 把 button 的内容放进匿名盒子，`display:grid` + `place-items-center` 不作用于
   * 子元素——button 自己当容器时胶囊会贴左上角（Chrome 已修掉，所以在 Chrome 里看不出问题）。
   * 结构上钉死：铺满 + 居中归外层 div，button 只做胶囊。
   */
  it('接管胶囊由覆盖层 div 居中，button 自己就是胶囊', async () => {
    const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
    rfbInstances[0].emit('connect')
    await nextTick()

    const pill = buttonContaining(host, t('workspace.desktopTakeControl')) as HTMLElement
    expect(pill).toBeTruthy()

    // button 只做胶囊：不铺满、不当 grid/flex 容器，且自己可点
    expect(pill.className).not.toContain('inset-0')
    expect(pill.className).not.toMatch(/\b(grid|flex|place-items-center)\b/)
    expect(pill.className).toContain('pointer-events-auto')
    expect(pill.className).toContain('rounded-full')

    // 铺满 + 居中交给外层 div；覆盖层不吃事件，免得盖住画面里的远程光标
    const overlay = pill.parentElement as HTMLElement
    expect(overlay.tagName).toBe('DIV')
    expect(overlay.className).toContain('inset-0')
    expect(overlay.className).toContain('grid')
    expect(overlay.className).toContain('place-items-center')
    expect(overlay.className).toContain('pointer-events-none')
  })

  it('对端断开后提示可以重连', async () => {
    const onReconnect = vi.fn()
    const { host } = await mountPanel({
      wsUrl: 'ws://127.0.0.1:6123/websockify',
      password: null,
      onReconnect,
    })
    rfbInstances[0].emit('connect')
    await nextTick()
    rfbInstances[0].emit('disconnect')
    await nextTick()

    expect(host.textContent).toContain(t('workspace.desktopDisconnected'))

    // 文案说「点重连继续」，界面上就必须真有一个：工具栏那颗
    const toolbarBtn = host.querySelector<HTMLElement>(
      `.desktop-toolbar [title="${t('workspace.desktopReconnect')}"]`
    )
    expect(toolbarBtn).toBeTruthy()
    toolbarBtn!.click()
    await nextTick()
    expect(onReconnect).toHaveBeenCalledTimes(1)

    // 中央那行字自己也是入口，不用回头去工具栏找
    const hint = buttonContaining(host, t('workspace.desktopDisconnected')) as HTMLElement
    expect(hint).toBeTruthy()
    expect(hint.className).toContain('pointer-events-auto')
    hint.click()
    await nextTick()
    expect(onReconnect).toHaveBeenCalledTimes(2)
  })

  it('connecting 时没有重连入口（点了也没用，只会误导）', async () => {
    const onReconnect = vi.fn()
    const { host } = await mountPanel({
      wsUrl: 'ws://127.0.0.1:6123/websockify',
      password: null,
      onReconnect,
    })

    // 初始状态就是 connecting
    expect(host.textContent).toContain(t('workspace.desktopConnecting'))
    expect(host.querySelector(`[title="${t('workspace.desktopReconnect')}"]`)).toBeNull()
    // 中央只是纯提示文字，不是按钮
    expect(buttonContaining(host, t('workspace.desktopConnecting'))).toBeUndefined()
  })

  describe('剪贴板：远端 → 本地（全自动）', () => {
    it('收到远端 clipboard 事件就自动写进本地剪贴板，不留按钮', async () => {
      const writeText = vi.fn(() => Promise.resolve())
      stubClipboard({ writeText })
      // 容器内 xclip 里的才是 UTF-8 原文；RFB 事件里那份已经被换成 '?'
      remoteClipboardText = '协和医院报销'
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()

      rfb.emit('clipboard', new CustomEvent('clipboard', { detail: { text: '??????' } }))
      await flush()

      expect(writeText).toHaveBeenCalledWith('协和医院报销')
      // 写成功就完事：工具栏不出现任何剪贴板图标
      const toolbar = host.querySelector('.desktop-toolbar') as HTMLElement
      expect(toolbar.textContent).not.toContain('剪贴板')
      // 只剩 键鼠接管 / 重连 / 全屏 三个按钮
      expect(toolbar.querySelectorAll('button')).toHaveLength(3)
    })

    it('读不到容器剪贴板时退回事件里的文本', async () => {
      const writeText = vi.fn(() => Promise.resolve())
      stubClipboard({ writeText })
      remoteClipboardText = ''
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()

      rfb.emit('clipboard', new CustomEvent('clipboard', { detail: { text: 'plain ascii' } }))
      await flush()

      expect(writeText).toHaveBeenCalledWith('plain ascii')
      expect(host.textContent).not.toContain(t('workspace.desktopClipboardBlocked'))
    })

    it('自动写入失败只出一次性提示条，点一下用用户手势重试', async () => {
      const writeText = vi
        .fn<(text: string) => Promise<void>>()
        .mockRejectedValueOnce(new Error('NotAllowedError'))
        .mockResolvedValue(undefined)
      stubClipboard({ writeText })
      remoteClipboardText = '协和医院报销'
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()

      rfb.emit('clipboard', new CustomEvent('clipboard', { detail: { text: '??????' } }))
      await flush()
      expect(writeText).toHaveBeenCalledTimes(1)

      // 提示条：不是常驻图标，整条可点（用户手势才能写系统剪贴板）
      expect(host.textContent).toContain(t('workspace.desktopClipboardBlocked'))
      const retry = buttonContaining(host, t('workspace.desktopClipboardBlocked'))
      expect(retry).toBeTruthy()

      retry!.click()
      await flush()

      expect(writeText).toHaveBeenCalledTimes(2)
      expect(writeText).toHaveBeenLastCalledWith('协和医院报销')
      // 成功后提示条收起，不留任何东西
      expect(host.textContent).not.toContain(t('workspace.desktopClipboardBlocked'))
    })

    it('提示条 3 秒后自己消失', async () => {
      vi.useFakeTimers()
      try {
        const writeText = vi.fn(() => Promise.reject(new Error('NotAllowedError')))
        stubClipboard({ writeText })
        remoteClipboardText = 'keep me'
        const { host } = await mountPanel({
          wsUrl: 'ws://127.0.0.1:6123/websockify',
          password: null,
        })
        const rfb = rfbInstances[0]
        rfb.emit('connect')
        await vi.advanceTimersByTimeAsync(0)

        rfb.emit('clipboard', new CustomEvent('clipboard', { detail: { text: 'keep me' } }))
        await vi.advanceTimersByTimeAsync(0)
        expect(host.textContent).toContain(t('workspace.desktopClipboardBlocked'))

        await vi.advanceTimersByTimeAsync(3000)
        await nextTick()
        expect(host.textContent).not.toContain(t('workspace.desktopClipboardBlocked'))
      } finally {
        vi.useRealTimers()
      }
    })
  })

  describe('剪贴板：本地 → 远端', () => {
    it('接管态按 Cmd+V 推给远端、合成 Ctrl+V 并吃掉默认行为', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const event = pasteEvent('local text')
      document.body.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual(['local text'])
      // 只设剪贴板不会触发客户机的粘贴动作：必须补一次 Ctrl+V（宿主 Cmd 也一样）
      expect(rfb.keys).toEqual(CTRL_V_KEYS)
      expect(event.defaultPrevented).toBe(true)
    })

    it('预览态按 Cmd+V 不往远端写、不合成按键，也不劫持默认行为', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()
      expect(rfb.viewOnly).toBe(true)

      const event = pasteEvent('should stay local')
      document.body.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual([])
      expect(rfb.keys).toEqual([])
      expect(event.defaultPrevented).toBe(false)
      // 预览态也没有任何剪贴板按钮
      const toolbar = host.querySelector('.desktop-toolbar') as HTMLElement
      expect(toolbar.textContent).not.toContain('剪贴板')
    })

    it('Ctrl+Shift+V 交给客户机自己粘：不拦截、不转给接收器、不合成', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)
      const sink = host.querySelector('textarea') as HTMLTextAreaElement

      // 模拟 noVNC 挂在画布上的 keydown：Shift 版必须原样到达它
      const screen = host.querySelector('.desktop-screen') as HTMLElement
      const canvas = document.createElement('canvas')
      screen.appendChild(canvas)
      const seen: KeyboardEvent[] = []
      canvas.addEventListener('keydown', (event) => seen.push(event as KeyboardEvent))

      const down = new KeyboardEvent('keydown', {
        key: 'v',
        ctrlKey: true,
        shiftKey: true,
        bubbles: true,
        cancelable: true,
      })
      canvas.dispatchEvent(down)
      await nextTick()

      expect(seen).toHaveLength(1)
      expect(down.defaultPrevented).toBe(false)
      // 焦点没被挪走：noVNC 继续收键盘
      expect(document.activeElement).not.toBe(sink)

      // 浏览器随后派发的 paste 也不该被我们处理
      const event = pasteEvent('terminal paste')
      document.body.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual([])
      expect(rfb.keys).toEqual([])
      expect(event.defaultPrevented).toBe(false)
    })

    it('预览态 Cmd+V 不拦键盘、不转给接收器', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = rfbInstances[0]
      rfb.emit('connect')
      await nextTick()
      expect(rfb.viewOnly).toBe(true)
      const sink = host.querySelector('textarea') as HTMLTextAreaElement

      const screen = host.querySelector('.desktop-screen') as HTMLElement
      const canvas = document.createElement('canvas')
      screen.appendChild(canvas)
      const seen: KeyboardEvent[] = []
      canvas.addEventListener('keydown', (event) => seen.push(event as KeyboardEvent))

      const down = new KeyboardEvent('keydown', {
        key: 'v',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      })
      canvas.dispatchEvent(down)
      await flush()

      // 预览态完全不干预：键盘照常到 noVNC（只读态它自己也不发键）
      expect(seen).toHaveLength(1)
      expect(down.defaultPrevented).toBe(false)
      expect(document.activeElement).not.toBe(sink)
      expect(rfb.pasted).toEqual([])
      expect(rfb.keys).toEqual([])
    })

    it('接管态按 Cmd+V 把粘贴转给接收器：推给客户机并合成 Ctrl+V', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)
      const sink = host.querySelector('textarea') as HTMLTextAreaElement
      expect(sink).toBeTruthy()
      const focusBefore = rfb.focused

      const down = new KeyboardEvent('keydown', {
        key: 'v',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      })
      document.body.dispatchEvent(down)
      await nextTick()

      // 画布不可编辑，浏览器不会给它派发 paste：快捷键把这次粘贴转给隐形接收器
      expect(document.activeElement).toBe(sink)
      expect(rfb.keys).toEqual([])

      // 浏览器随后把这次 Cmd+V 的粘贴派发到接收器上
      const paste = pasteEvent('pointer-paste-ok')
      sink.dispatchEvent(paste)
      await nextTick()

      expect(rfb.pasted).toEqual(['pointer-paste-ok'])
      expect(rfb.keys).toEqual(CTRL_V_KEYS)
      expect(paste.defaultPrevented).toBe(true)
      // 接收器不留内容，焦点还给画布继续驱远程桌面
      expect(sink.value).toBe('')
      expect(rfb.focused).toBe(focusBefore + 1)
    })

    it('Windows 的 Ctrl+V 走同一条路', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)
      const sink = host.querySelector('textarea') as HTMLTextAreaElement

      document.body.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'v', ctrlKey: true, bubbles: true, cancelable: true })
      )
      await nextTick()
      expect(document.activeElement).toBe(sink)

      sink.dispatchEvent(pasteEvent('ctrl text'))
      await nextTick()

      expect(rfb.pasted).toEqual(['ctrl text'])
      expect(rfb.keys.map(([keysym]) => keysym)).toEqual(CTRL_V_KEYS.map(([keysym]) => keysym))
    })

    it('接收器收到空粘贴时不合成按键，焦点仍还给画布', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)
      const sink = host.querySelector('textarea') as HTMLTextAreaElement
      const focusBefore = rfb.focused

      document.body.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'v', metaKey: true, bubbles: true, cancelable: true })
      )
      await nextTick()

      const paste = pasteEvent('')
      sink.dispatchEvent(paste)
      await nextTick()

      expect(rfb.pasted).toEqual([])
      expect(rfb.keys).toEqual([])
      expect(paste.defaultPrevented).toBe(false)
      expect(rfb.focused).toBe(focusBefore + 1)
    })

    it('收到 paste 事件时同样推给远端并合成 Ctrl+V', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const event = pasteEvent('local text')
      document.body.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual(['local text'])
      // 只设剪贴板不会触发客户机的粘贴动作：必须补一次 Ctrl+V（宿主 Cmd 也一样）
      expect(rfb.keys).toEqual(CTRL_V_KEYS)
      expect(event.defaultPrevented).toBe(true)
    })

    it('页面里的输入框粘贴照常走，不被截走', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const input = document.createElement('input')
      document.body.append(input)
      const event = pasteEvent('into the input')
      input.dispatchEvent(event)
      await nextTick()

      expect(rfb.pasted).toEqual([])
      expect(rfb.keys).toEqual([])
      expect(event.defaultPrevented).toBe(false)
    })

    it('中文走容器内 xclip，再合成 Ctrl+V', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const event = pasteEvent('协和医院报销')
      document.body.dispatchEvent(event)
      await flush()

      // RFB 剪贴板只支持 Latin-1（noVNC 会把中文换成 '?'）：必须走 xclip，不能用 clipboardPasteFrom
      expect(rfb.pasted).toEqual([])
      expect(remoteWrites).toEqual([['conv-1', '协和医院报销']])
      expect(rfb.keys).toEqual(CTRL_V_KEYS)
      expect(event.defaultPrevented).toBe(true)
    })

    it('纯 Latin-1 仍走 RFB 剪贴板，少一次请求', async () => {
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const event = pasteEvent('plain ascii')
      document.body.dispatchEvent(event)
      await flush()

      expect(rfb.pasted).toEqual(['plain ascii'])
      expect(remoteWrites).toEqual([])
      expect(rfb.keys).toEqual(CTRL_V_KEYS)
      expect(event.defaultPrevented).toBe(true)
    })

    it('写容器剪贴板失败只出一次性提示，不合成按键（免得粘出上一份内容）', async () => {
      remoteWriteFails = true
      const { host } = await mountPanel({ wsUrl: 'ws://127.0.0.1:6123/websockify', password: null })
      const rfb = await takeControl(host)

      const event = pasteEvent('协和医院报销')
      document.body.dispatchEvent(event)
      await flush()

      expect(remoteWrites).toEqual([['conv-1', '协和医院报销']])
      expect(rfb.pasted).toEqual([])
      expect(rfb.keys).toEqual([])
      // 粘贴快捷键本身仍被吃掉：文本已经交给远端剪贴板接口，不该再落回页面
      expect(event.defaultPrevented).toBe(true)
      expect(host.textContent).toContain(t('workspace.desktopClipboardPasteFailed'))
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
