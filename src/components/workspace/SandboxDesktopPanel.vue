<template>
  <!--
    全屏分两种：
    · 真全屏（Fullscreen API，`nativeFullscreen`）：铺满整个显示器，没有浏览器标签栏 /
      地址栏，也没有窗口控件要避让，所以直接 inset-0 不留白；
    · 回落态（API 不存在 / 被浏览器拒绝）：原来的 CSS 覆盖层，铺满应用窗口，但顶部
      40px（2.5rem）要让给窗口自己的控件，否则「已接管」那行会被红绿灯和窗口标题压住。
      让位方式分平台：macOS 红绿灯是原生浮层、盖不住，用 pt-10 下移内容；其它平台窗口
      按钮是应用自绘的，用 top-10 保住标题栏，不然全屏时关不掉窗口。
  -->
  <div ref="rootRef" :class="fullscreen ? fullscreenClass : 'flex min-h-0 flex-1 flex-col'">
    <div
      class="desktop-toolbar flex shrink-0 items-center gap-2 border-b border-border px-3 py-1.5"
      :class="{ 'is-fullscreen': fullscreen }"
    >
      <Monitor class="h-3.5 w-3.5 shrink-0" :class="statusClass" />
      <span
        class="desktop-toolbar-status min-w-0 flex-1 truncate text-xs text-muted"
        :title="statusText"
        >{{ statusText }}</span
      >
      <!-- 图标按钮，和右边的重连/全屏保持一致；状态由 title 和配色表达 -->
      <button
        v-if="connected"
        type="button"
        class="workspace-tab desktop-toolbar-btn shrink-0"
        :class="{ 'text-accent': !viewOnly }"
        :title="viewOnly ? t('workspace.desktopTakeControl') : t('workspace.desktopReleaseControl')"
        @click="toggleControl"
      >
        <Hand v-if="!viewOnly" class="h-3.5 w-3.5" />
        <MousePointer v-else class="h-3.5 w-3.5" />
      </button>
      <!-- 断开 / 失败时也要能重连：只有 connecting 时藏起来（那时点了也没用，只会误导）。 -->
      <button
        v-if="reconnectable"
        type="button"
        class="workspace-tab desktop-toolbar-btn shrink-0"
        :title="t('workspace.desktopReconnect')"
        @click="emit('reconnect')"
      >
        <RotateCw class="h-3.5 w-3.5" />
      </button>
      <button
        type="button"
        class="workspace-tab desktop-toolbar-btn shrink-0"
        :title="fullscreen ? t('workspace.desktopExitFullscreen') : t('workspace.desktopFullscreen')"
        @click="toggleFullscreen"
      >
        <Minimize2 v-if="fullscreen" class="h-3.5 w-3.5" />
        <Maximize2 v-else class="h-3.5 w-3.5" />
      </button>
    </div>

    <!--
      剪贴板失败的一次性提示：3 秒自动消失，不常驻、不进工具栏。
      带重试动作时整条可点——写系统剪贴板必须由用户手势触发。
    -->
    <div
      v-if="clipboardNotice"
      class="desktop-toolbar flex shrink-0 items-center gap-2 border-b border-border px-3 py-1.5"
      :class="{ 'is-fullscreen': fullscreen }"
    >
      <button
        v-if="clipboardNotice.retry"
        type="button"
        class="min-w-0 flex-1 truncate text-left text-xs text-accent hover:underline"
        @click="runClipboardNoticeRetry"
      >
        {{ clipboardNotice.message }}
      </button>
      <span v-else class="min-w-0 flex-1 truncate text-xs text-danger">
        {{ clipboardNotice.message }}
      </span>
    </div>

    <div class="relative min-h-0 flex-1 overflow-hidden bg-black">
      <!-- noVNC 会往这个容器里插 canvas -->
      <!-- noVNC 用这个盒子的尺寸算缩放：整块桌面缩进面板，一屏看全。 -->
      <div ref="screenRef" class="desktop-screen absolute inset-0 overflow-hidden" />

      <!--
        画布不是可编辑元素，浏览器不会给它派发 paste 事件——Cmd/Ctrl+V 需要一个可编辑的
        接收器。它只在粘贴那一刻临时拿焦点（见 onPasteShortcut），处理完立刻还给画布。
      -->
      <textarea
        ref="pasteSinkRef"
        aria-hidden="true"
        tabindex="-1"
        class="pointer-events-none absolute left-0 top-0 h-px w-px resize-none opacity-0"
      />

      <!--
        默认只读：容器桌面常常正在被 agent 操作，直接接管会互相抢鼠标。
        点这个半透明按钮才把键盘鼠标交给虚拟机；Esc 或工具栏「释放」退回只读。

        铺满 + 居中由外层 div 负责，button 自己就是那颗胶囊：button 当 grid/flex 容器时
        Firefox 会把内容放进匿名盒子，`display:grid` + `place-items-center` 不作用于子元素，
        胶囊会贴在左上角（Chrome 已修掉这个历史行为，所以在 Chrome 里看起来是居中的）。
      -->
      <div
        v-if="connected && viewOnly"
        class="pointer-events-none absolute inset-0 grid place-items-center"
      >
        <!-- 只有胶囊本身可点：整块铺满会让宿主指针停在按钮上（cursor-pointer），
             把画面里的远程光标盖住。 -->
        <button
          type="button"
          class="pointer-events-auto cursor-pointer rounded-full bg-black/50 px-4 py-2 text-xs text-white/90 ring-1 ring-white/20 backdrop-blur-sm transition hover:bg-black/70"
          @click="takeControl"
        >
          {{ t('workspace.desktopTakeControl') }}
        </button>
      </div>

      <!--
        断开 / 失败时「点重连继续」这句话本身就是入口：外层仍然穿透（别挡住画面里的远程
        光标），只有这行文字自己吃事件。connecting 时是纯提示，不可点。
      -->
      <div
        v-if="!connected"
        class="pointer-events-none absolute inset-0 grid place-items-center p-6 text-center"
      >
        <button
          v-if="reconnectable"
          type="button"
          class="pointer-events-auto max-w-72 cursor-pointer rounded-md px-3 py-1.5 text-xs leading-relaxed transition hover:bg-white/10"
          :class="state === 'error' ? 'text-danger' : 'text-muted'"
          @click="emit('reconnect')"
        >
          {{ statusText }}
        </button>
        <p
          v-else
          class="max-w-72 text-xs leading-relaxed"
          :class="state === 'error' ? 'text-danger' : 'text-muted'"
        >
          {{ statusText }}
        </p>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  Hand,
  Maximize2,
  Minimize2,
  Monitor,
  MousePointer,
  RotateCw,
} from 'lucide-vue-next'
import RFB from '@novnc/novnc/lib/rfb.js'
import {
  getSandboxDesktopClipboard,
  setSandboxDesktopActive,
  setSandboxDesktopClipboard,
  setSandboxDesktopSize,
} from '../../lib/api'
import { detectDesktopOs } from '../../lib/desktopOs'
import { writeClipboardText } from '../../lib/clipboardText'

/**
 * 面板内接管容器桌面。
 *
 * 只在被挂载时连接（父组件用 `v-if` 控制），离开标签页即断开——「接管」是一个
 * 明确的开关，不是常驻流。人和 agent 共用同一个 X 桌面，不仲裁（见设计 §7.5）。
 */
const props = defineProps<{
  wsUrl: string | null
  password: string | null
  conversationId: string
}>()

const emit = defineEmits<{ reconnect: [] }>()

const { t } = useI18n()

const screenRef = ref<HTMLElement | null>(null)
/** 面板根元素：`requestFullscreen()` 的目标（真全屏时它自己就是全屏元素）。 */
const rootRef = ref<HTMLElement | null>(null)
const state = ref<'connecting' | 'connected' | 'disconnected' | 'error'>('connecting')
const errorText = ref('')
const fullscreen = ref(false)
/**
 * 是否由 Fullscreen API 进入的真全屏。
 * 真全屏铺满显示器、没有浏览器 chrome，也就不必给窗口控件留 40px（见 `fullscreenClass`）；
 * 回落态（CSS 覆盖层）仍要给窗口控件让位。
 */
const nativeFullscreen = ref(false)
/** 默认只读：避免和 agent 抢鼠标键盘，点一下才接管。 */
const viewOnly = ref(true)

/**
 * 剪贴板失败的一次性提示：3 秒自动消失，不常驻、不进工具栏。
 * 带 `retry` 时整条可点——写系统剪贴板必须由用户手势触发。
 */
const clipboardNotice = ref<{ message: string; retry?: () => void } | null>(null)
/** 粘贴接收器：画布不可编辑，浏览器只会给可编辑元素派发 paste 事件。 */
const pasteSinkRef = ref<HTMLTextAreaElement | null>(null)

let noticeTimer: ReturnType<typeof setTimeout> | null = null

const isMac = detectDesktopOs() === 'macos'
const fullscreenClass = computed(() => {
  // 真全屏：浏览器已经把整个显示器给了我们，没有标签栏也没有窗口按钮，直接铺满
  if (nativeFullscreen.value) return 'fixed inset-0 z-50 flex flex-col bg-black'
  // 回落态：只是盖住应用窗口，顶部 40px 仍要让给窗口控件
  return isMac
    ? 'fixed inset-0 z-50 flex flex-col bg-black pt-10'
    : 'fixed inset-x-0 bottom-0 top-10 z-50 flex flex-col bg-black'
})

let rfb: RFB | null = null

const connected = computed(() => state.value === 'connected')

/**
 * 有没有「重连」这个动作可做：断开和失败都要给入口，connecting 时不给
 * （正在连，再点一次没有意义，按钮只会误导）。工具栏和中央提示共用这一个判断。
 */
const reconnectable = computed(() => state.value !== 'connecting')

const statusText = computed(() => {
  switch (state.value) {
    case 'connecting':
      return t('workspace.desktopConnecting')
    case 'connected':
      // 「已接管」指的是接管电脑（连上了远程桌面），不是键鼠已被接管——
      // 默认还是只读，键鼠状态单独说清楚。
      return viewOnly.value
        ? t('workspace.desktopConnected')
        : t('workspace.desktopConnectedControlling')
    case 'error':
      return errorText.value || t('workspace.desktopError')
    default:
      return t('workspace.desktopDisconnected')
  }
})

const statusClass = computed(() => {
  if (state.value === 'connected') return 'text-accent'
  if (state.value === 'error') return 'text-danger'
  return 'text-muted'
})

/** 提示条：3 秒自动消失。`retry` 有值时可点（用户手势才能写系统剪贴板）。 */
function showClipboardNotice(message: string, retry?: () => void) {
  clipboardNotice.value = { message, retry }
  if (noticeTimer) clearTimeout(noticeTimer)
  noticeTimer = setTimeout(() => {
    clipboardNotice.value = null
    noticeTimer = null
  }, 3000)
}

function runClipboardNoticeRetry() {
  const retry = clipboardNotice.value?.retry
  clipboardNotice.value = null
  if (noticeTimer) {
    clearTimeout(noticeTimer)
    noticeTimer = null
  }
  retry?.()
}

/**
 * 容器剪贴板的权威文本（容器内 `xclip -o`）。
 *
 * RFB 的剪贴板只支持 Latin-1，noVNC 会把 >0xff 的字符换成 `?`，所以中文必须从这里取。
 * 读不到（老服务端 / 请求失败）返回空串，调用方退回事件里的文本。
 */
async function readRemoteClipboard(): Promise<string> {
  try {
    return await getSandboxDesktopClipboard(props.conversationId)
  } catch {
    return ''
  }
}

/** 写本机剪贴板；两条路都失败才提示一次，提示本身可点（用户手势重试），不静默丢文本。 */
function copyToLocalClipboard(text: string) {
  void writeClipboardText(text).then(ok => {
    if (ok) return
    showClipboardNotice(t('workspace.desktopClipboardBlocked'), () => copyToLocalClipboard(text))
  })
}

/**
 * 远端 → 本地，全自动：容器里复制了东西就直接进本机剪贴板，不出按钮、不弹窗。
 * 文本先向容器要 UTF-8 原文，失败才用 RFB 事件里那份（可能是 Latin-1 的降级结果）。
 */
async function onRemoteClipboard(event: Event) {
  const fallback = (event as CustomEvent<{ text?: string }>).detail?.text
  const text = (await readRemoteClipboard()) || (typeof fallback === 'string' ? fallback : '')
  if (!text) return
  copyToLocalClipboard(text)
}

/** 只有接管态才往远端写；预览态下用户不该把自己的剪贴板塞给容器。 */
function canSendToRemote() {
  return !!rfb && state.value === 'connected' && !viewOnly.value
}

/** 含非 Latin-1 字符：RFB 剪贴板发不过去（noVNC 会把它们换成 `?`），必须走容器内 xclip。 */
function needsUtf8Clipboard(text: string): boolean {
  for (const char of text) {
    if ((char.codePointAt(0) ?? 0) > 0xff) return true
  }
  return false
}

/** Control_L / Super_L / Alt_L / 'v' 的 X keysym：合成 Ctrl+V 用。 */
const KEYSYM_CONTROL_L = 0xffe3
const KEYSYM_SUPER_L = 0xffeb
const KEYSYM_ALT_L = 0xffe9
const KEYSYM_V = 0x76

/**
 * 合成一次 Ctrl+V —— 只设剪贴板不会触发客户机的粘贴动作，用户按一次 Cmd+V 光标处
 * 什么都不会出现。宿主是 Cmd 还是 Ctrl 都一样发 Ctrl+V，客户机行为一致。
 *
 * 合成前先把宿主的修饰键在客户机侧松开：macOS 的 Cmd 早被 noVNC 转成了 Super（部分版本
 * 映射成 Alt），Windows 的 Ctrl 是 Control，不清掉客户机看到的是 Super+Ctrl+V / Alt+Ctrl+V，
 * 那不是粘贴（实测：客户机收到的 Super_L 还在按下状态时，xterm 不会响应 Ctrl+V）。
 */
function synthesizePaste(target: RFB) {
  target.sendKey(KEYSYM_SUPER_L, 'MetaLeft', false)
  target.sendKey(KEYSYM_ALT_L, 'AltLeft', false)
  target.sendKey(KEYSYM_CONTROL_L, 'ControlLeft', false)
  target.sendKey(KEYSYM_CONTROL_L, 'ControlLeft', true)
  target.sendKey(KEYSYM_V, 'KeyV', true)
  target.sendKey(KEYSYM_V, 'KeyV', false)
  target.sendKey(KEYSYM_CONTROL_L, 'ControlLeft', false)
}

/**
 * 本地 → 远端：把文本放进客户机剪贴板，再合成 Ctrl+V（一次就粘上）。
 *
 * 中文走容器内 `xclip`（RFB 只有 Latin-1，过去就是一堆 `?`）；纯 Latin-1 仍走
 * `clipboardPasteFrom`，少一次请求。写入是异步的，必须等它完成再合成按键，
 * 否则客户机粘到的是上一份内容。
 */
function pasteTextToRemote(text: string): boolean {
  if (!text || !canSendToRemote()) return false
  const target = rfb!
  if (needsUtf8Clipboard(text)) {
    void setSandboxDesktopClipboard(props.conversationId, text).then(
      () => {
        // 请求期间用户可能已经释放键鼠 / 断开：那就不要再往客户机发按键
        if (canSendToRemote()) synthesizePaste(target)
      },
      () => showClipboardNotice(t('workspace.desktopClipboardPasteFailed'))
    )
    return true
  }
  target.clipboardPasteFrom(text)
  synthesizePaste(target)
  return true
}

/**
 * 上一次粘贴快捷键是否带 Shift（`paste` 事件本身不带修饰键信息，只能从 keydown 记）。
 * Ctrl+Shift+V 是终端里的粘贴，归客户机自己处理，我们不拦也不合成。
 */
let pasteWithShift = false

/** 页面里的输入框/可编辑区域要正常粘贴，不能被我们截走。 */
function isEditableTarget(target: EventTarget | null) {
  const el = target as HTMLElement | null
  if (!el) return false
  const tag = el.tagName
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || el.isContentEditable === true
}

/**
 * Cmd/Ctrl+V：接管态把剪贴板文本推给远端并合成 Ctrl+V（一次就粘上），
 * 再吃掉默认行为（否则浏览器什么都不做，用户会以为粘贴失败）。
 * 预览态、页面其它输入框、Ctrl/Cmd+Shift+V 一律放行。
 */
function onPaste(event: Event) {
  const shifted = pasteWithShift
  pasteWithShift = false
  if (!canSendToRemote()) return
  const sink = pasteSinkRef.value
  const fromSink = !!sink && event.target === sink
  // 页面里真正的输入框照常粘贴；只有我们自己的粘贴接收器例外
  if (!fromSink && isEditableTarget(event.target)) return
  // Shift 版是客户机自己的粘贴（终端里 Ctrl+Shift+V），不推剪贴板也不合成
  if (shifted) return
  const text = (event as ClipboardEvent).clipboardData?.getData('text/plain') ?? ''
  if (pasteTextToRemote(text)) event.preventDefault()
  if (fromSink) {
    // 文本已经推给客户机了，接收器不留内容，焦点还给画布继续驱远程桌面
    sink.value = ''
    rfb?.focus()
  }
}

/**
 * noVNC 的键盘处理器（挂在画布上）对每个 keydown 都 stopPropagation + preventDefault，
 * 接管态下画布有焦点时，Cmd/Ctrl+V 会被它吃掉；更根本的是画布不可编辑，浏览器不会给
 * 它派发 paste 事件。所以这里把这次粘贴转交给隐形接收器：
 * 只 stopPropagation（远端不会多收一个空 Ctrl+V）、不 preventDefault，
 * 浏览器照常把粘贴派发到接收器上，由 onPaste 处理。
 *
 * Ctrl/Cmd+Shift+V 例外：不拦，让 noVNC 原样转发给客户机（终端粘贴就是它）。
 */
function onPasteShortcut(event: KeyboardEvent) {
  if (!canSendToRemote()) return
  if (isEditableTarget(event.target)) return
  if (!(event.metaKey || event.ctrlKey) || event.altKey) return
  if (event.key.toLowerCase() !== 'v') return
  if (event.shiftKey) {
    pasteWithShift = true
    return
  }
  pasteWithShift = false
  event.stopPropagation()
  const sink = pasteSinkRef.value
  if (!sink) return
  sink.focus()
  // 兜底：这一轮没等到 paste（浏览器不派发）就把焦点还回去，别让键盘卡在接收器上
  setTimeout(() => {
    if (document.activeElement === sink) rfb?.focus()
  }, 0)
}

/**
 * 面板尺寸 → 容器桌面尺寸。
 *
 * 由**服务端**在容器里跑 `xrandr --fb WxH`：x11vnc（`-xrandr`）把新尺寸广播给所有
 * 客户端，noVNC 收到后画布跟着变，画面 1:1 铺满面板。客户端发 SetDesktopSize 这条路
 * 在 Xvfb 上走不通——Xvfb 只注册了一个 1920×1080 模式，x11vnc 直接回
 * `resize prohibited`，noVNC 之后就不再发了。
 *
 * 只有面板**够大**才改桌面尺寸：Chromium 有最小窗口宽度（约 500px），桌面被改成比它还窄
 * 时窗口不跟着缩，右侧直接被裁掉——用户只能看到一部分。低于阈值就保持默认 1920×1080，
 * 交给 `scaleViewport` 整块缩放（一屏看全，宁可缩小也不裁切）。
 * 超过上限由服务端夹到 1920×1080。
 */
const MIN_RESIZE_WIDTH = 800
const MIN_RESIZE_HEIGHT = 600
/** Xvfb 的启动分辨率（`docker/entrypoint-container.sh` 的 `-screen 0 1920x1080x24`）。 */
const DEFAULT_DESKTOP_WIDTH = 1920
const DEFAULT_DESKTOP_HEIGHT = 1080
/** 上限就是默认值：Xvfb 只注册了这一个模式，`xrandr --fb` 超过它会失败。 */
const MAX_DESKTOP_WIDTH = DEFAULT_DESKTOP_WIDTH
const MAX_DESKTOP_HEIGHT = DEFAULT_DESKTOP_HEIGHT
/** 拖窗口时尺寸连续变化，合并成一次请求。 */
const RESIZE_DEBOUNCE_MS = 300

/** 上一次下发过的尺寸：同尺寸不重复请求（每次改尺寸所有客户端都要重绘一遍）。 */
let lastRequestedSize = ''
let resizeDebounceTimer: ReturnType<typeof setTimeout> | null = null
let resizeObserver: ResizeObserver | null = null

/** 面板当前尺寸（CSS 像素，取整）。 */
function panelSize(): { width: number; height: number } | null {
  const box = screenRef.value?.getBoundingClientRect()
  if (!box) return null
  return { width: Math.floor(box.width), height: Math.floor(box.height) }
}

/**
 * 把面板尺寸告诉后端，让容器桌面改成同样大小（面板太窄时改回默认尺寸，见下）。
 *
 * 失败只记日志：预览还有 `scaleViewport` 兜底，画面照旧能看全，不值得打断用户。
 */
function syncDesktopSize() {
  if (!rfb || state.value !== 'connected') return
  const size = panelSize()
  if (!size) return
  // 布局塌陷（标签页切走 / 面板折叠）读到 0×0：测到的不是真实尺寸，别据此发请求
  if (size.width <= 0 || size.height <= 0) return
  // 面板不够大就不按面板尺寸改桌面：桌面比 Chrome 的最小窗口宽度（约 500px）还窄时窗口
  // 不跟着缩，右侧会被裁掉。窄面板保持默认尺寸、走缩放，反而一屏看全。
  // 注意这里取默认值而不是直接 return：从全屏退回窄面板时要把桌面改回默认尺寸，否则会
  // 停在刚才的大尺寸上，桌面比面板还大、只能看一角。
  const resizable = size.width >= MIN_RESIZE_WIDTH && size.height >= MIN_RESIZE_HEIGHT
  const width = resizable ? Math.min(size.width, MAX_DESKTOP_WIDTH) : DEFAULT_DESKTOP_WIDTH
  const height = resizable ? Math.min(size.height, MAX_DESKTOP_HEIGHT) : DEFAULT_DESKTOP_HEIGHT
  const target = `${width}x${height}`
  if (target === lastRequestedSize) return
  lastRequestedSize = target
  void setSandboxDesktopSize(props.conversationId, width, height).catch((err) => {
    // 失败后清掉记录：下次尺寸变化还能再试，别让一次抖动锁死到卸载
    if (lastRequestedSize === target) lastRequestedSize = ''
    console.warn('sandbox desktop resize failed', err)
  })
}

/** 面板尺寸变了（拖窗口 / 切全屏 / 侧栏折叠）：防抖后通知后端。 */
function onScreenResize() {
  if (resizeDebounceTimer) clearTimeout(resizeDebounceTimer)
  resizeDebounceTimer = setTimeout(() => {
    resizeDebounceTimer = null
    syncDesktopSize()
  }, RESIZE_DEBOUNCE_MS)
}

/**
 * 卸载 / 断开时把桌面恢复成默认尺寸。
 *
 * 人和 agent 共用同一块桌面：留着一个 800×600 的桌面，之后 `computer` 截图拿到的就是
 * 小画布（图标挤在一起、截图裁切）。服务端幂等，本来就是默认尺寸时不会真的跑 `xrandr`。
 */
function restoreDesktopSize() {
  // 这次打开面板从没改过尺寸，桌面本来就是默认的，不用发请求
  if (!lastRequestedSize) return
  lastRequestedSize = ''
  void setSandboxDesktopSize(
    props.conversationId,
    DEFAULT_DESKTOP_WIDTH,
    DEFAULT_DESKTOP_HEIGHT
  ).catch((err) => {
    console.warn('sandbox desktop size restore failed', err)
  })
}

function applyScale() {
  if (!rfb) return
  // 兜底：面板比 Xvfb 上限（1920×1080）还大，或后端改尺寸失败时，仍按容器尺寸缩放
  // 显示——宁可整体缩小，也不裁切、不出滚动条。缩放优先于裁切，两者不冲突。
  rfb.scaleViewport = true
  rfb.clipViewport = false
  rfb.dragViewport = false
}

/** 布局尺寸变了（全屏切换走这里）：重新适配，并把新尺寸告诉后端。 */
function applyLayoutChange() {
  void nextTick(() => {
    applyScale()
    syncDesktopSize()
  })
}

function teardown() {
  if (!rfb) return
  rfb.removeEventListener('connect', onConnect)
  rfb.removeEventListener('disconnect', onDisconnect)
  rfb.removeEventListener('securityfailure', onSecurityFailure)
  rfb.removeEventListener('clipboard', onRemoteClipboard)
  try {
    rfb.disconnect()
  } catch {
    // 已经断了
  }
  rfb = null
  if (screenRef.value) screenRef.value.innerHTML = ''
}

function onConnect() {
  state.value = 'connected'
  errorText.value = ''
  applyScale()
  // 连上后立刻同步桌面尺寸（够大才改，窄面板保持默认走缩放）：预览态（默认态）也要发，
  // 上下黑边就是这里出来的
  syncDesktopSize()
  // 只读态不抢焦点；接管态才把键盘交给画布
  if (!viewOnly.value) rfb?.focus()
}

function onDisconnect() {
  if (state.value === 'error') return
  state.value = 'disconnected'
  // 画面没了但面板可能还开着：桌面回默认尺寸，别把 agent 之后要截的屏留在小尺寸上
  restoreDesktopSize()
}

function onSecurityFailure(event: Event) {
  const detail = (event as Event & { detail?: { reason?: string } }).detail
  state.value = 'error'
  errorText.value = t('workspace.desktopAuthFailed', { reason: detail?.reason || '-' })
}

function connect() {
  teardown()
  // 新连接是另一块桌面（容器可能刚重建，Xvfb 回到默认尺寸）：尺寸要重新下发一次
  lastRequestedSize = ''
  if (!props.wsUrl) {
    state.value = 'error'
    errorText.value = t('workspace.desktopUnsupported')
    return
  }
  const target = screenRef.value
  if (!target) return

  state.value = 'connecting'
  try {
    const instance = new RFB(target, props.wsUrl, {
      credentials: { password: props.password ?? '' },
    })
    instance.addEventListener('connect', onConnect)
    instance.addEventListener('disconnect', onDisconnect)
    instance.addEventListener('securityfailure', onSecurityFailure)
    instance.addEventListener('clipboard', onRemoteClipboard)
    instance.focusOnClick = !viewOnly.value
    instance.viewOnly = viewOnly.value
    rfb = instance
    applyScale()
  } catch (err) {
    state.value = 'error'
    errorText.value = t('workspace.desktopError')
    // 通用文案给用户；真实异常留在控制台，否则分不清是 URL 非法还是别的失败。
    console.warn(
      'sandbox desktop connect failed',
      err instanceof Error ? err.message : err,
      err
    )
  }
}

function applyInput() {
  if (!rfb) return
  rfb.viewOnly = viewOnly.value
  rfb.focusOnClick = !viewOnly.value
  if (viewOnly.value) rfb.blur()
  else rfb.focus()
}

function takeControl() {
  viewOnly.value = false
  applyInput()
}

function releaseControl() {
  viewOnly.value = true
  applyInput()
}

function toggleControl() {
  viewOnly.value ? takeControl() : releaseControl()
}

/** Fullscreen API 的兼容面：Safari / 旧 WebKit 只有 `webkit` 前缀版本。 */
type FullscreenElement = HTMLElement & {
  webkitRequestFullscreen?: () => Promise<void> | void
}
type FullscreenDocument = Document & {
  webkitFullscreenElement?: Element | null
  webkitExitFullscreen?: () => Promise<void> | void
}

/** 当前全屏元素（标准属性 + WebKit 前缀兜底）。 */
function fullscreenElement(): Element | null {
  const doc = document as FullscreenDocument
  return doc.fullscreenElement ?? doc.webkitFullscreenElement ?? null
}

/** root 的进全屏函数；浏览器不支持时返回 null（调用方退回 CSS 覆盖层）。 */
function nativeRequest(): (() => Promise<void> | void) | null {
  const el = rootRef.value as FullscreenElement | null
  if (!el) return null
  return el.requestFullscreen?.bind(el) ?? el.webkitRequestFullscreen?.bind(el) ?? null
}

/** 全屏 API 不可用只记一次：这是回落，不是错误，重复点按钮不必刷日志。 */
let nativeFullscreenFallbackLogged = false

/**
 * 进入全屏：优先 Fullscreen API 真全屏（铺满整个显示器，没有浏览器 chrome）。
 *
 * `requestFullscreen()` 是异步的，而且可能被浏览器拒绝（策略 / 权限 / WKWebView 支持
 * 不全），所以先按真全屏置位，被拒再退回原来的 CSS 覆盖层——状态仍是「全屏」，只是
 * 铺满的是应用窗口。
 */
function enterFullscreen() {
  const request = nativeRequest()
  if (!request) {
    // 没有这个 API：行为与改造前完全一致（CSS 覆盖层）
    fullscreen.value = true
    nativeFullscreen.value = false
    applyLayoutChange()
    return
  }
  fullscreen.value = true
  nativeFullscreen.value = true
  // 尺寸变了：noVNC 重新适配，后端也要跟着改桌面尺寸
  applyLayoutChange()
  void (async () => {
    try {
      await request()
      // 布局变更在 resolve 之后才稳定：再量一次（同尺寸会被去重，不会多发请求）
      if (fullscreen.value) applyLayoutChange()
    } catch (err) {
      if (!nativeFullscreenFallbackLogged) {
        nativeFullscreenFallbackLogged = true
        console.info(
          'sandbox desktop: Fullscreen API unavailable, falling back to CSS overlay',
          err
        )
      }
      // 退回覆盖层：仍算全屏，只是重新给窗口控件让出 40px
      nativeFullscreen.value = false
      if (fullscreen.value) applyLayoutChange()
    }
  })()
}

/** 退出全屏：真全屏交给浏览器退，回落态只清本地状态。 */
async function exitFullscreen() {
  if (fullscreenElement() === rootRef.value && rootRef.value) {
    const doc = document as FullscreenDocument
    const exit = doc.exitFullscreen?.bind(doc) ?? doc.webkitExitFullscreen?.bind(doc)
    try {
      await exit?.()
    } catch (err) {
      // 退不掉也要复位本地状态，否则按钮永远停在「退出全屏」
      console.info('sandbox desktop: exitFullscreen failed', err)
    }
  }
  fullscreen.value = false
  nativeFullscreen.value = false
  applyLayoutChange()
}

/**
 * 全屏：真全屏优先（Fullscreen API），不可用时回落到 CSS 覆盖层。
 * 退出交给 `document.exitFullscreen()`；用户自己按 Esc / F11 退出的情况由
 * `fullscreenchange` 监听同步状态。
 */
function toggleFullscreen() {
  if (fullscreen.value) void exitFullscreen()
  else enterFullscreen()
}

/**
 * 浏览器侧退出全屏（Esc / F11 / 系统手势）只改浏览器自己的状态：同步回面板状态，
 * 否则按钮图标会和实际状态对不上，再点一下还以为自己在全屏里。
 */
function onFullscreenChange() {
  if (rootRef.value && fullscreenElement() === rootRef.value) {
    fullscreen.value = true
    nativeFullscreen.value = true
    applyLayoutChange()
    return
  }
  // 回落态（CSS 覆盖层）跟浏览器全屏无关：别被别的元素的全屏事件带跑
  if (!fullscreen.value || !nativeFullscreen.value) return
  fullscreen.value = false
  nativeFullscreen.value = false
  applyLayoutChange()
}

function onKeydown(event: KeyboardEvent) {
  // Esc 优先退出接管（把键盘还给 agent），再退全屏。
  if (event.key === 'Escape' && !viewOnly.value) {
    event.stopPropagation()
    releaseControl()
    return
  }
  // 真全屏下 Esc 由浏览器自己退出并触发 fullscreenchange，这里不重复翻转状态；
  // 只有回落态（CSS 覆盖层）需要我们自己关。
  if (event.key === 'Escape' && fullscreen.value && !nativeFullscreen.value) {
    event.stopPropagation()
    fullscreen.value = false
    applyLayoutChange()
  }
}

onMounted(() => {
  connect()
  // 面板尺寸变了就把新尺寸告诉后端（容器内 `xrandr --fb`）。noVNC 自己只负责把画面
  // 缩进盒子，改不了远端桌面大小。
  if (typeof ResizeObserver !== 'undefined' && screenRef.value) {
    resizeObserver = new ResizeObserver(onScreenResize)
    resizeObserver.observe(screenRef.value)
  }
  // 接管期间别让空闲回收把容器干掉（面板轮询本身不刷新活跃时间）
  void setSandboxDesktopActive(props.conversationId, true)
  window.addEventListener('keydown', onKeydown)
  // Cmd/Ctrl+V → 远端。挂在 window 上是为了画布没焦点时也能收到；处理函数自己
  // 判断接管态和输入框，非接管态完全不干预（页面其它输入框照常粘贴）。
  window.addEventListener('paste', onPaste)
  // 捕获阶段先拦 Cmd/Ctrl+V，否则会被 noVNC 的键盘处理器 preventDefault 掉（见函数注释）
  window.addEventListener('keydown', onPasteShortcut, true)
  // 用户按 Esc / F11 退出真全屏时把状态同步回来（Safari 只发前缀事件）
  document.addEventListener('fullscreenchange', onFullscreenChange)
  document.addEventListener('webkitfullscreenchange', onFullscreenChange)
})

onBeforeUnmount(() => {
  teardown()
  resizeObserver?.disconnect()
  resizeObserver = null
  if (resizeDebounceTimer) {
    clearTimeout(resizeDebounceTimer)
    resizeDebounceTimer = null
  }
  // 面板关掉后桌面恢复默认尺寸：agent 之后 `computer` 截图要的是整块 1920×1080
  restoreDesktopSize()
  window.removeEventListener('keydown', onKeydown)
  window.removeEventListener('paste', onPaste)
  window.removeEventListener('keydown', onPasteShortcut, true)
  document.removeEventListener('fullscreenchange', onFullscreenChange)
  document.removeEventListener('webkitfullscreenchange', onFullscreenChange)
  // 面板关掉时还停在真全屏：退出，否则用户会留在一整屏黑底上（root 已不存在，不用再复位样式）
  if (nativeFullscreen.value && fullscreenElement() === rootRef.value) {
    const doc = document as FullscreenDocument
    const exit = doc.exitFullscreen?.bind(doc) ?? doc.webkitExitFullscreen?.bind(doc)
    void Promise.resolve()
      .then(() => exit?.())
      .catch(() => {})
  }
  if (noticeTimer) {
    clearTimeout(noticeTimer)
    noticeTimer = null
  }
  void setSandboxDesktopActive(props.conversationId, false)
})

// 容器重启后宿主端口会重新分配（`-p 127.0.0.1::6080` 是随机端口），
// 父组件重新解析端点后 URL 会变——这里跟着重连，别抱着死端口重试。
watch(
  () => props.wsUrl,
  (next, prev) => {
    if (next && next !== prev) connect()
  }
)
</script>

<style scoped>
/*
 * 全屏时面板底衬是纯黑，而 text-muted / border-border 是按主题表面配的灰，
 * 叠在黑底上几乎看不出边界——工具栏"像消失了"。全屏单独给一套高对比配色。
 */
.desktop-toolbar.is-fullscreen {
  border-bottom-color: rgba(255, 255, 255, 0.12);
  color: rgba(255, 255, 255, 0.75);
}
.desktop-toolbar.is-fullscreen .desktop-toolbar-status {
  color: rgba(255, 255, 255, 0.75);
}
.desktop-toolbar.is-fullscreen .desktop-toolbar-btn {
  color: rgba(255, 255, 255, 0.8);
}
/*
 * 光标由服务端画进画面（x11vnc -nocursorshape -cursor most），本地光标藏起来，
 * 否则鼠标停在画布上时会有两个指针，宿主那个还会盖住远程的。
 */
.desktop-screen :deep(canvas) {
  cursor: none;
}
.desktop-toolbar.is-fullscreen .desktop-toolbar-btn:hover {
  background: rgba(255, 255, 255, 0.12);
  color: #fff;
}
</style>
