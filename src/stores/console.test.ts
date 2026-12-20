// @vitest-environment happy-dom

import { createPinia, setActivePinia } from 'pinia'
import { beforeEach, describe, expect, it, vi } from 'vitest'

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

vi.mock('../lib/api', () => apiMocks)

import { useConsoleStore } from './console'

describe('workspace console output window', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    apiMocks.streamHandlers.length = 0
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
      cb(performance.now())
      return 1
    })
  })

  it('keeps a monotonic absolute offset after trimming old output', async () => {
    const store = useConsoleStore()
    await store.create('~/.pointer/workspaces/default', 'conv-1', 80, 24)
    const handler = apiMocks.streamHandlers[0]!
    const sessionId = store.tabs[0]!.id

    let total = 0
    const feed = (text: string) => {
      total += text.length
      handler({ kind: 'console_output_delta', sessionId, output: text })
    }

    feed(`${'a'.repeat(1000)}\n`)
    expect(store.tabs[0]!.outputBaseOffset).toBe(0)
    expect(store.tabs[0]!.output.length).toBe(total)

    // 超过 256k 后旧内容会被丢弃，但绝对偏移必须继续单调递增。
    for (let i = 0; i < 400; i += 1) {
      feed(`${'line ' + i + ' '}${'x'.repeat(900)}\n`)
    }

    const tab = store.tabs[0]!
    expect(tab.outputBaseOffset).toBeGreaterThan(0)
    expect(tab.output.length).toBeLessThanOrEqual(256_000)
    expect(tab.outputBaseOffset + tab.output.length).toBe(total)
    expect(tab.output.endsWith('\n')).toBe(true)
  })
})
