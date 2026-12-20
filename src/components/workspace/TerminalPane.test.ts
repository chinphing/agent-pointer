// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const apiMocks = vi.hoisted(() => {
  const streamHandlers: Array<(event: unknown) => void> = []
  return {
    streamHandlers,
    createConsoleSession: vi.fn(async (input: { workspaceRoot: string; conversationId: string }) => ({
      id: 's-1',
      workspaceRoot: input.workspaceRoot,
      conversationId: input.conversationId,
      cwd: '/tmp',
      label: 'default'
    })),
    closeConsoleSession: vi.fn(async () => true),
    writeConsoleSession: vi.fn(async () => undefined),
    resizeConsoleSession: vi.fn(async () => undefined),
    onStream: vi.fn(async (handler: (event: unknown) => void) => {
      streamHandlers.push(handler)
      return () => undefined
    })
  }
})

const xtermMock = vi.hoisted(() => {
  class FakeTerminal {
    element = document.createElement('div')
    textarea = document.createElement('textarea')
    options: Record<string, unknown> = {}
    cols = 80
    rows = 24
    writes: string[] = []

    constructor() {
      this.element.appendChild(this.textarea)
      xtermMock.instances.push(this)
    }

    loadAddon() {}
    open(host: HTMLElement) {
      host.appendChild(this.element)
    }
    attachCustomKeyEventHandler() {}
    onData() {
      return { dispose() {} }
    }
    write(data: string) {
      this.writes.push(data)
    }
    focus() {}
    dispose() {}
  }
  return { FakeTerminal, instances: [] as FakeTerminal[] }
})

vi.mock('../../lib/api', () => apiMocks)
vi.mock('@xterm/xterm', () => ({ Terminal: xtermMock.FakeTerminal }))
vi.mock('@xterm/addon-fit', () => ({
  FitAddon: class {
    fit() {}
  }
}))

import TerminalPane, { cleanedSessionIds } from './TerminalPane.vue'
import { useConsoleStore } from '../../stores/console'

const settle = async () => {
  await nextTick()
  await Promise.resolve()
  await nextTick()
}

describe('TerminalPane output trimming', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    apiMocks.streamHandlers.length = 0
    xtermMock.instances.length = 0
    cleanedSessionIds.clear()
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
      cb(performance.now())
      return 1
    })
    vi.stubGlobal(
      'ResizeObserver',
      class {
        observe() {}
        disconnect() {}
      }
    )
  })

  afterEach(() => {
    document.body.innerHTML = ''
    cleanedSessionIds.clear()
  })

  it('keeps appending after the output window is trimmed without clearing the terminal', async () => {
    const store = useConsoleStore()
    await store.create('~/.pointer/workspaces/default', 'conv-1', 80, 24)
    const tab = store.tabs[0]!
    cleanedSessionIds.add(tab.id)

    const host = document.createElement('div')
    document.body.appendChild(host)
    const app = createApp(TerminalPane, {
      workspaceRoot: tab.workspaceRoot,
      conversationId: 'conv-1',
      tabId: tab.id,
      focused: true,
      visible: true
    })
    app.mount(host)
    await vi.waitFor(() => {
      expect(xtermMock.instances).toHaveLength(1)
    })
    await settle()

    const terminal = xtermMock.instances[0]!
    // 初始挂载/切会话时的清屏不算问题，之后的持续输出不应再清屏。
    terminal.writes.length = 0

    const handler = apiMocks.streamHandlers[0]!
    let expected = ''
    for (let i = 0; i < 400; i += 1) {
      const chunk = `line ${i} ${'x'.repeat(900)}\n`
      expected += chunk
      handler({ kind: 'console_output_delta', sessionId: tab.id, output: chunk })
      await nextTick()
    }

    const written = terminal.writes.join('')
    expect(tab.outputBaseOffset).toBeGreaterThan(0)
    expect(written).not.toContain('\x1b[3J')
    expect(written).toBe(expected)
    app.unmount()
  })
})
