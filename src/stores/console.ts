import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import {
  closeConsoleSession,
  createConsoleSession,
  onStream,
  resizeConsoleSession,
  writeConsoleSession,
  type ConsoleSessionInfo
} from '../lib/api'
import type { StreamEvent } from '../types/chat'

const MAX_PENDING_OUTPUT_CHARS = 256_000

export type WorkspaceConsoleTab = ConsoleSessionInfo & {
  output: string
  /** `output[0]` 在整条会话输出流中的绝对字符偏移（输出被截断时递增）。 */
  outputBaseOffset: number
  exited: boolean
  error: string
}

export const useConsoleStore = defineStore('workspaceConsole', () => {
  const tabs = ref<WorkspaceConsoleTab[]>([])
  const activeSessionId = ref('')
  const activeTab = computed(() => tabs.value.find(tab => tab.id === activeSessionId.value) ?? null)
  let unlisten: (() => void) | null = null
  /** Per-session write chain so keystrokes stay in order (invoke/HTTP races). */
  const writeChains = new Map<string, Promise<void>>()
  /** Coalesce PTY floods (vim redraw) into one Vue update per animation frame. */
  const pendingOutput = new Map<string, string>()
  let outputFlushScheduled = false
  let outputFlushHandle: number | null = null

  function trimOutput(buffer: string): string {
    if (buffer.length <= MAX_PENDING_OUTPUT_CHARS) return buffer
    // Prefer cutting on a newline so mid-CSI / alternate-screen frames survive more often.
    const sliced = buffer.slice(-MAX_PENDING_OUTPUT_CHARS)
    const nl = sliced.indexOf('\n')
    return nl >= 0 && nl < 1024 ? sliced.slice(nl + 1) : sliced
  }

  function flushPendingOutput() {
    outputFlushScheduled = false
    outputFlushHandle = null
    if (pendingOutput.size === 0) return
    const batch = Array.from(pendingOutput.entries())
    pendingOutput.clear()
    for (const [sessionId, text] of batch) {
      if (!text) continue
      const tab = tabs.value.find(item => item.id === sessionId)
      if (!tab) continue
      const combined = `${tab.output}${text}`
      const next = trimOutput(combined)
      tab.outputBaseOffset += combined.length - next.length
      tab.output = next
    }
  }

  function scheduleOutputFlush() {
    if (outputFlushScheduled) return
    outputFlushScheduled = true
    const raf =
      typeof requestAnimationFrame === 'function'
        ? requestAnimationFrame
        : (cb: FrameRequestCallback) => setTimeout(() => cb(performance.now()), 16) as unknown as number
    outputFlushHandle = raf(() => {
      flushPendingOutput()
    })
  }

  function appendOutput(sessionId: string, text: string) {
    if (!text) return
    pendingOutput.set(sessionId, `${pendingOutput.get(sessionId) ?? ''}${text}`)
    scheduleOutputFlush()
  }

  function handleStream(event: StreamEvent) {
    if (event.kind === 'console_output_delta') {
      appendOutput(event.sessionId, event.output)
      return
    }
    if (event.kind === 'console_session_exited') {
      // shell 自己退出（如输入 exit）= 终端关掉：摘掉 tab，面板/角标随之清理。
      flushPendingOutput()
      removeTab(event.sessionId)
    }
  }

  /** 从 tabs 摘掉一条会话并修正激活会话（幂等：已被摘掉时什么都不做）。 */
  function removeTab(sessionId: string) {
    const index = tabs.value.findIndex(item => item.id === sessionId)
    if (index < 0) return
    pendingOutput.delete(sessionId)
    writeChains.delete(sessionId)
    tabs.value = tabs.value.filter(item => item.id !== sessionId)
    if (activeSessionId.value === sessionId) {
      activeSessionId.value = tabs.value[index]?.id ?? tabs.value[index - 1]?.id ?? ''
    }
  }

  async function ensureStream() {
    if (!unlisten) unlisten = await onStream(handleStream, 'global')
  }

  async function create(workspaceRoot: string, conversationId: string, cols: number, rows: number, cwd?: string) {
    await ensureStream()
    const info = await createConsoleSession({ workspaceRoot, conversationId, cwd, cols, rows })
    // 后端会把 `~/...` 展开成绝对路径回传；tab 归属统一用调用方传入的原始根路径，
    // 否则面板按 `tab.workspaceRoot === props.workspaceRoot` 过滤永远匹配不上（多终端/分屏全失效）。
    const tab: WorkspaceConsoleTab = {
      ...info,
      workspaceRoot,
      output: '',
      outputBaseOffset: 0,
      exited: false,
      error: ''
    }
    tabs.value.push(tab)
    activeSessionId.value = tab.id
    return tab
  }

  function select(sessionId: string) {
    flushPendingOutput()
    if (tabs.value.some(tab => tab.id === sessionId)) activeSessionId.value = sessionId
  }

  async function write(sessionId: string, data: string) {
    const prev = writeChains.get(sessionId) ?? Promise.resolve()
    const next = prev
      .catch(() => {
        /* keep chain alive after a prior write failure */
      })
      .then(async () => {
        await writeConsoleSession(sessionId, data)
      })
    writeChains.set(sessionId, next)
    try {
      await next
    } finally {
      if (writeChains.get(sessionId) === next) writeChains.delete(sessionId)
    }
  }

  async function resize(sessionId: string, cols: number, rows: number) {
    await resizeConsoleSession(sessionId, cols, rows)
  }

  async function close(sessionId: string) {
    const tab = tabs.value.find(item => item.id === sessionId)
    if (!tab) return
    pendingOutput.delete(sessionId)
    writeChains.delete(sessionId)
    try {
      await closeConsoleSession(sessionId)
    } catch (err) {
      // 后端关闭失败也要把 tab 摘掉，否则角标/终端面板永远挂着一条死会话。
      console.warn('[console] close session failed', err)
    }
    removeTab(sessionId)
  }

  async function closeWorkspace(workspaceRoot: string) {
    const ids = tabs.value
      .filter(tab => tab.workspaceRoot === workspaceRoot)
      .map(tab => tab.id)
    for (const id of ids) await close(id)
  }

  function dispose() {
    if (outputFlushHandle != null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(outputFlushHandle)
    }
    outputFlushHandle = null
    outputFlushScheduled = false
    pendingOutput.clear()
    writeChains.clear()
    unlisten?.()
    unlisten = null
  }

  return { tabs, activeSessionId, activeTab, create, select, write, resize, close, closeWorkspace, dispose }
})
