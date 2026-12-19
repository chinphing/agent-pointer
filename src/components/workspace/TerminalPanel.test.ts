// @vitest-environment happy-dom

import { createApp, h, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { i18n } from '../../i18n'

const apiMocks = vi.hoisted(() => {
  let seq = 0
  const streamHandlers: Array<(event: unknown) => void> = []
  return {
    streamHandlers,
    createConsoleSession: vi.fn(async (input: { workspaceRoot: string; conversationId: string }) => {
      seq += 1
      return {
        id: `s-${seq}`,
        workspaceRoot: '/Users/me/.pointer/workspaces/default',
        conversationId: input.conversationId,
        label: 'default',
        cwd: '/Users/me/.pointer/workspaces/default'
      }
    }),
    closeConsoleSession: vi.fn(async () => true),
    writeConsoleSession: vi.fn(async () => undefined),
    resizeConsoleSession: vi.fn(async () => undefined),
    onStream: vi.fn(async (handler: (event: unknown) => void) => {
      streamHandlers.push(handler)
      return () => undefined
    })
  }
})

vi.mock('../../lib/api', () => apiMocks)

import TerminalPanel from './TerminalPanel.vue'
import { useConsoleStore } from '../../stores/console'

/** TerminalPane 会动态加载 xterm，单测里用空壳替代，只验证分组/tab 行为。 */
vi.mock('./TerminalSplitPane.vue', async () => {
  const { collectLeaves } = await import('../../lib/terminalLayout')
  return {
    default: {
      name: 'TerminalSplitPaneStub',
      props: ['node', 'workspaceRoot', 'conversationId', 'focusedPaneId', 'visible'],
      setup(props: { node: Parameters<typeof collectLeaves>[0] }) {
        return () =>
          h(
            'div',
            { class: 'split-stub' },
            collectLeaves(props.node)
              .map(leaf => leaf.tabId ?? 'empty')
              .join(',')
          )
      }
    }
  }
})

function mountPanel(props: { workspaceRoot: string; conversationId: string; active: boolean }) {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const app = createApp(TerminalPanel, props)
  app.use(i18n)
  app.mount(host)
  return { host, unmount: () => { app.unmount(); host.remove() } }
}

const settle = async () => {
  await nextTick()
  await Promise.resolve()
  await nextTick()
}

const WORKSPACE_ROOT = '~/.pointer/workspaces/default'

describe('TerminalPanel multi-terminal', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    apiMocks.streamHandlers.length = 0
  })
  afterEach(() => {
    document.body.innerHTML = ''
  })

  it('keeps tabs whose backend workspaceRoot differs from the passed (~) root and creates a new tab each click', async () => {
    const panel = mountPanel({ workspaceRoot: WORKSPACE_ROOT, conversationId: 'conv-1', active: true })
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    // 后端回传展开后的绝对路径时，tab 仍应归属当前工作区（否则 kill/restart 按钮禁用、新建被清理）
    const actions = [...panel.host.querySelectorAll<HTMLButtonElement>('.terminal-action')]
    const killBtn = actions[actions.length - 1]!
    expect(killBtn.disabled).toBe(false)

    panel.host.querySelector<HTMLButtonElement>('.console-new-tab')!.click()
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(2)

    panel.host.querySelector<HTMLButtonElement>('.console-new-tab')!.click()
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(3)
    expect(apiMocks.createConsoleSession.mock.calls.every(call => call[0].workspaceRoot === WORKSPACE_ROOT)).toBe(true)
    panel.unmount()
  })

  it('restarts the active session in place without creating a new tab', async () => {
    const panel = mountPanel({ workspaceRoot: WORKSPACE_ROOT, conversationId: 'conv-1', active: true })
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    const before = panel.host.querySelector('.split-stub')!.textContent

    const restartActions = [...panel.host.querySelectorAll<HTMLButtonElement>('.terminal-action')]
    const restartBtn = restartActions[restartActions.length - 2]!
    restartBtn.click()
    await settle()
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    const after = panel.host.querySelector('.split-stub')!.textContent
    expect(after).not.toBe(before)
    expect(after).toMatch(/^s-\d+$/)
    panel.unmount()
  })

  it('closes the focused pane via the kill button and collapses the split', async () => {
    const panel = mountPanel({ workspaceRoot: WORKSPACE_ROOT, conversationId: 'conv-1', active: true })
    await settle()
    await settle()
    panel.host.querySelector<HTMLButtonElement>('.terminal-action')!.click()
    await settle()
    await settle()
    expect(panel.host.querySelector('.split-stub')!.textContent!.split(',').length).toBe(2)

    const killActions = [...panel.host.querySelectorAll<HTMLButtonElement>('.terminal-action')]
    const killBtn = killActions[killActions.length - 1]!
    killBtn.click()
    await settle()
    await settle()
    expect(panel.host.querySelector('.split-stub')!.textContent!.split(',').length).toBe(1)
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    panel.unmount()
  })

  it('closes a tab when its X is clicked', async () => {
    const panel = mountPanel({ workspaceRoot: WORKSPACE_ROOT, conversationId: 'conv-1', active: true })
    await settle()
    await settle()
    panel.host.querySelector<HTMLButtonElement>('.console-new-tab')!.click()
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(2)

    const closeIcon = panel.host.querySelectorAll('.console-tab')[1]!.querySelector('svg')!
    closeIcon.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    panel.unmount()
  })

  it('splits the active tab into two panes without dropping the group', async () => {
    const panel = mountPanel({ workspaceRoot: WORKSPACE_ROOT, conversationId: 'conv-1', active: true })
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)

    const splitBtn = panel.host.querySelector<HTMLButtonElement>('.terminal-action')!
    splitBtn.click()
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    const stubs = [...panel.host.querySelectorAll('.split-stub')]
    expect(stubs.length).toBe(1)
    expect(stubs[0]!.textContent!.split(',').filter(Boolean).length).toBe(2)
    panel.unmount()
  })

  it('closes the tab when the shell exits (typing exit)', async () => {
    const panel = mountPanel({ workspaceRoot: WORKSPACE_ROOT, conversationId: 'conv-1', active: true })
    await settle()
    await settle()
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    const store = useConsoleStore()
    const sessionId = store.tabs[0]!.id

    const handler = apiMocks.streamHandlers[apiMocks.streamHandlers.length - 1]!
    handler({ kind: 'console_session_exited', sessionId, workspaceRoot: WORKSPACE_ROOT, cwd: '/tmp' })
    await settle()
    await settle()
    expect(store.tabs).toHaveLength(0)
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(0)
    expect(panel.host.querySelector('.console-create-first')).toBeTruthy()
    panel.unmount()
  })

  it('closes only the exited pane in a split and keeps the other pane alive', async () => {
    const panel = mountPanel({ workspaceRoot: WORKSPACE_ROOT, conversationId: 'conv-1', active: true })
    await settle()
    await settle()
    panel.host.querySelector<HTMLButtonElement>('.terminal-action')!.click()
    await settle()
    await settle()
    const store = useConsoleStore()
    expect(store.tabs).toHaveLength(2)
    const exitedId = store.tabs[1]!.id

    const handler = apiMocks.streamHandlers[apiMocks.streamHandlers.length - 1]!
    handler({ kind: 'console_session_exited', sessionId: exitedId, workspaceRoot: WORKSPACE_ROOT, cwd: '/tmp' })
    await settle()
    await settle()
    expect(store.tabs).toHaveLength(1)
    expect(panel.host.querySelectorAll('.console-tab').length).toBe(1)
    expect(panel.host.querySelector('.split-stub')!.textContent!.split(',').filter(Boolean).length).toBe(1)
    panel.unmount()
  })
})
