<template>
  <!--
    全屏铺满整个窗口，但顶部 40px（2.5rem）让给窗口自己的控件，否则「已接管」那行
    会被红绿灯和窗口标题压住。让位方式分平台：
    · macOS：红绿灯是原生浮层，盖不住，所以用 pt-10 把内容整体下移（底色仍铺满）；
    · 其它平台：窗口按钮是应用自绘的，直接 top-10 保住标题栏，不然全屏时关不掉窗口。
  -->
  <div :class="fullscreen ? fullscreenClass : 'flex min-h-0 flex-1 flex-col'">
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
      <!--
        远端 → 本地：只在真的收到过远端剪贴板内容后出现。写不进系统剪贴板时
        （非 secure context / 权限被拒）这份缓存不丢，点一下用用户手势再试一次。
      -->
      <button
        v-if="connected && remoteClipboard"
        type="button"
        class="workspace-tab desktop-toolbar-btn shrink-0"
        :class="{ 'text-accent': remoteCopied }"
        :title="remoteClipboardTitle"
        @click="copyRemoteClipboard"
      >
        <Check v-if="remoteCopied" class="h-3.5 w-3.5" />
        <ClipboardCopy v-else class="h-3.5 w-3.5" />
      </button>
      <!-- 本地 → 远端：预览态没有这个按钮（预览态下本地内容不该推到远端） -->
      <button
        v-if="connected && !viewOnly"
        type="button"
        class="workspace-tab desktop-toolbar-btn shrink-0"
        :title="t('workspace.desktopClipboardSendLocal')"
        @click="sendLocalClipboard"
      >
        <ClipboardPaste class="h-3.5 w-3.5" />
      </button>
      <button
        v-if="connected || state === 'error'"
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
      readText 读不到本地剪贴板（无权限 / 非 secure context）时的退化路径：
      用户手动在这里粘一次，回车或点发送推给远端。
    -->
    <div
      v-if="pasteFallbackOpen && connected && !viewOnly"
      class="desktop-toolbar flex shrink-0 items-center gap-2 border-b border-border px-3 py-1.5"
      :class="{ 'is-fullscreen': fullscreen }"
    >
      <input
        ref="pasteFallbackInputRef"
        v-model="pasteFallbackText"
        type="text"
        class="min-w-0 flex-1 rounded border border-border bg-transparent px-2 py-0.5 text-xs text-foreground outline-none focus:border-accent/60"
        :placeholder="t('workspace.desktopClipboardPastePlaceholder')"
        @keydown.enter.prevent="confirmFallbackPaste"
        @keydown.esc.stop.prevent="closeFallbackPaste"
      />
      <button
        type="button"
        class="workspace-tab desktop-toolbar-btn shrink-0"
        :title="t('workspace.desktopClipboardSend')"
        @click="confirmFallbackPaste"
      >
        <Send class="h-3.5 w-3.5" />
      </button>
      <button
        type="button"
        class="workspace-tab desktop-toolbar-btn shrink-0"
        :title="t('workspace.desktopClipboardCancel')"
        @click="closeFallbackPaste"
      >
        <X class="h-3.5 w-3.5" />
      </button>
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
      -->
      <button
        v-if="connected && viewOnly"
        type="button"
        class="pointer-events-none absolute inset-0 grid place-items-center bg-transparent"
        @click="takeControl"
      >
        <!-- 只有胶囊本身可点：整块铺满会让宿主指针停在按钮上（cursor-pointer），
             把画面里的远程光标盖住。 -->
        <span
          class="pointer-events-auto cursor-pointer rounded-full bg-black/50 px-4 py-2 text-xs text-white/90 ring-1 ring-white/20 backdrop-blur-sm transition hover:bg-black/70"
        >
          {{ t('workspace.desktopTakeControl') }}
        </span>
      </button>

      <div
        v-if="!connected"
        class="pointer-events-none absolute inset-0 grid place-items-center p-6 text-center"
      >
        <p class="max-w-72 text-xs leading-relaxed" :class="state === 'error' ? 'text-danger' : 'text-muted'">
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
  Check,
  ClipboardCopy,
  ClipboardPaste,
  Hand,
  Maximize2,
  Minimize2,
  Monitor,
  MousePointer,
  RotateCw,
  Send,
  X,
} from 'lucide-vue-next'
import RFB from '@novnc/novnc/lib/rfb.js'
import { setSandboxDesktopActive } from '../../lib/api'
import { detectDesktopOs } from '../../lib/desktopOs'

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
const state = ref<'connecting' | 'connected' | 'disconnected' | 'error'>('connecting')
const errorText = ref('')
const fullscreen = ref(false)
/** 默认只读：避免和 agent 抢鼠标键盘，点一下才接管。 */
const viewOnly = ref(true)

/**
 * 最近一次远端剪贴板内容（noVNC `clipboard` 事件推上来的）。
 * 浏览器写不进系统剪贴板时（非 secure context / 用户拒绝），这份缓存就是唯一出口：
 * 工具栏按钮点一下用「用户手势」再写一次，不静默丢文本。
 */
const remoteClipboard = ref('')
/** 刚写成功：图标短暂变对勾，不弹 toast 打断操作。 */
const remoteCopied = ref(false)
/** 读不到本地剪贴板时的退化输入框。 */
const pasteFallbackOpen = ref(false)
const pasteFallbackText = ref('')
const pasteFallbackInputRef = ref<HTMLInputElement | null>(null)
/** 粘贴接收器：画布不可编辑，浏览器只会给可编辑元素派发 paste 事件。 */
const pasteSinkRef = ref<HTMLTextAreaElement | null>(null)

let copiedTimer: ReturnType<typeof setTimeout> | null = null

const isMac = detectDesktopOs() === 'macos'
const fullscreenClass = computed(() =>
  isMac
    ? 'fixed inset-0 z-50 flex flex-col bg-black pt-10'
    : 'fixed inset-x-0 bottom-0 top-10 z-50 flex flex-col bg-black'
)

let rfb: RFB | null = null

const connected = computed(() => state.value === 'connected')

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

/** 远端剪贴板的单行预览（按钮 title 用，别把整段文本塞进 tooltip）。 */
const remoteClipboardPreview = computed(() => {
  const flat = remoteClipboard.value.replace(/\s+/g, ' ').trim()
  return flat.length > 40 ? `${flat.slice(0, 40)}…` : flat
})

const remoteClipboardTitle = computed(() =>
  remoteCopied.value
    ? t('workspace.desktopClipboardCopied')
    : t('workspace.desktopClipboardCopyRemote', { preview: remoteClipboardPreview.value })
)

/** 写系统剪贴板：不可用（非 secure context）或被拒时抛错，交给调用方决定退化方式。 */
function writeLocalClipboard(text: string): Promise<void> {
  const clipboard = typeof navigator === 'undefined' ? undefined : navigator.clipboard
  if (!clipboard?.writeText) return Promise.reject(new Error('clipboard unavailable'))
  return clipboard.writeText(text)
}

function flashRemoteCopied() {
  remoteCopied.value = true
  if (copiedTimer) clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    remoteCopied.value = false
    copiedTimer = null
  }, 1500)
}

/**
 * 远端 → 本地。写不进系统剪贴板时不丢：文本留在 remoteClipboard，工具栏按钮可再试。
 * （noVNC 自己会在 viewOnly 下压掉这个事件，所以这里只处理收到的情况。）
 */
function onRemoteClipboard(event: Event) {
  const text = (event as CustomEvent<{ text?: string }>).detail?.text
  if (typeof text !== 'string' || !text) return
  remoteClipboard.value = text
  void writeLocalClipboard(text).then(flashRemoteCopied, () => {
    // 无权限 / 非 secure context：保留文本，等用户点按钮（用户手势）再写
  })
}

/** 工具栏「复制远端剪贴板」：用户手势里重试一次写本地剪贴板。 */
function copyRemoteClipboard() {
  if (!remoteClipboard.value) return
  void writeLocalClipboard(remoteClipboard.value).then(flashRemoteCopied, () => {
    // 还是写不进去：内容仍留在按钮上，不静默丢
  })
}

/** 只有接管态才往远端写；预览态下用户不该把自己的剪贴板塞给容器。 */
function canSendToRemote() {
  return !!rfb && state.value === 'connected' && !viewOnly.value
}

function sendTextToRemote(text: string) {
  if (!text || !canSendToRemote()) return false
  rfb!.clipboardPasteFrom(text)
  return true
}

/** Control_L / Super_L / Alt_L / 'v' 的 X keysym：合成 Ctrl+V 用。 */
const KEYSYM_CONTROL_L = 0xffe3
const KEYSYM_SUPER_L = 0xffeb
const KEYSYM_ALT_L = 0xffe9
const KEYSYM_V = 0x76

/**
 * 把文本推给客户机剪贴板，再合成一次 Ctrl+V —— 只设剪贴板不会触发客户机的粘贴动作，
 * 用户按一次 Cmd+V 光标处什么都不会出现。宿主是 Cmd 还是 Ctrl 都一样发 Ctrl+V，
 * 客户机行为一致（`sendKey(keysym, code, down)` 是 noVNC 公开 API）。
 *
 * 合成前先把宿主的修饰键在客户机侧松开：macOS 的 Cmd 早被 noVNC 转成了 Super（部分版本
 * 映射成 Alt），Windows 的 Ctrl 是 Control，不清掉客户机看到的是 Super+Ctrl+V / Alt+Ctrl+V，
 * 那不是粘贴（实测：客户机收到的 Super_L 还在按下状态时，xterm 不会响应 Ctrl+V）。
 */
function pasteTextToRemote(text: string) {
  if (!sendTextToRemote(text)) return false
  const target = rfb!
  target.sendKey(KEYSYM_SUPER_L, 'MetaLeft', false)
  target.sendKey(KEYSYM_ALT_L, 'AltLeft', false)
  target.sendKey(KEYSYM_CONTROL_L, 'ControlLeft', false)
  target.sendKey(KEYSYM_CONTROL_L, 'ControlLeft', true)
  target.sendKey(KEYSYM_V, 'KeyV', true)
  target.sendKey(KEYSYM_V, 'KeyV', false)
  target.sendKey(KEYSYM_CONTROL_L, 'ControlLeft', false)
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

/** 工具栏「发送本地剪贴板」：先读系统剪贴板，读不到就退化成手动粘贴输入框。 */
async function sendLocalClipboard() {
  const clipboard = typeof navigator === 'undefined' ? undefined : navigator.clipboard
  if (clipboard?.readText) {
    try {
      const text = await clipboard.readText()
      if (text) {
        // 只设置客户机剪贴板，不合成 Ctrl+V：用户可能想稍后再粘
        sendTextToRemote(text)
        return
      }
    } catch {
      // 无权限 / 非 secure context：走下面的退化输入框
    }
  }
  openFallbackPaste()
}

function openFallbackPaste() {
  pasteFallbackOpen.value = true
  // 打开就聚焦，用户可以直接 Cmd+V 进来（输入框里的 paste 不会被我们截走）
  void nextTick(() => pasteFallbackInputRef.value?.focus())
}

function confirmFallbackPaste() {
  if (sendTextToRemote(pasteFallbackText.value)) closeFallbackPaste()
}

function closeFallbackPaste() {
  pasteFallbackOpen.value = false
  pasteFallbackText.value = ''
  // 焦点还给画布，键盘继续驱动远程桌面（预览态交给 applyInput 的 blur）
  if (!viewOnly.value) rfb?.focus()
}

function applyScale() {
  if (!rfb) return
  // 整块桌面缩进面板，一屏看全（默认也是唯一视图，不再提供 1:1 切换）。
  // clipViewport/dragViewport 关掉：那条路要求按住鼠标拖动平移，只读态下拖不动。
  rfb.scaleViewport = true
  rfb.clipViewport = false
  rfb.dragViewport = false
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
  // 只读态不抢焦点；接管态才把键盘交给画布
  if (!viewOnly.value) rfb?.focus()
}

function onDisconnect() {
  if (state.value === 'error') return
  state.value = 'disconnected'
  // 断连后兜底输入框发不出去，直接收掉，别留个能点但必然失败的框
  pasteFallbackOpen.value = false
  pasteFallbackText.value = ''
}

function onSecurityFailure(event: Event) {
  const detail = (event as Event & { detail?: { reason?: string } }).detail
  state.value = 'error'
  errorText.value = t('workspace.desktopAuthFailed', { reason: detail?.reason || '-' })
}

function connect() {
  teardown()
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
    console.warn('sandbox desktop connect failed', err)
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
  // 退化输入框只在接管态有意义，释放时一并收掉
  closeFallbackPaste()
  applyInput()
}

function toggleControl() {
  viewOnly.value ? takeControl() : releaseControl()
}

/**
 * 全屏：把面板铺满应用窗口（CSS 覆盖层，不用 Fullscreen API——WKWebView 对
 * `requestFullscreen` 支持不稳）。Esc 退出。
 */
function toggleFullscreen() {
  fullscreen.value = !fullscreen.value
  // 尺寸变了 noVNC 要重新适配
  void nextTick(() => applyScale())
}

function onKeydown(event: KeyboardEvent) {
  // Esc 优先退出接管（把键盘还给 agent），再退全屏。
  if (event.key === 'Escape' && !viewOnly.value) {
    event.stopPropagation()
    releaseControl()
    return
  }
  if (event.key === 'Escape' && fullscreen.value) {
    event.stopPropagation()
    fullscreen.value = false
    void nextTick(() => applyScale())
  }
}

onMounted(() => {
  connect()
  // 接管期间别让空闲回收把容器干掉（面板轮询本身不刷新活跃时间）
  void setSandboxDesktopActive(props.conversationId, true)
  window.addEventListener('keydown', onKeydown)
  // Cmd/Ctrl+V → 远端。挂在 window 上是为了画布没焦点时也能收到；处理函数自己
  // 判断接管态和输入框，非接管态完全不干预（页面其它输入框照常粘贴）。
  window.addEventListener('paste', onPaste)
  // 捕获阶段先拦 Cmd/Ctrl+V，否则会被 noVNC 的键盘处理器 preventDefault 掉（见函数注释）
  window.addEventListener('keydown', onPasteShortcut, true)
})

onBeforeUnmount(() => {
  teardown()
  window.removeEventListener('keydown', onKeydown)
  window.removeEventListener('paste', onPaste)
  window.removeEventListener('keydown', onPasteShortcut, true)
  if (copiedTimer) {
    clearTimeout(copiedTimer)
    copiedTimer = null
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
