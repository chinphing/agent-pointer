// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n, t } from '../../i18n'
import { applyUiLocale } from '../../lib/uiLocale'

import type { GitChange } from '../../lib/api'

const apiMocks = vi.hoisted(() => ({
  getWorkspaceGitStatus: vi.fn(async (): Promise<{
    changes: GitChange[]
    branch?: string
    error?: { code: string; message: string } | null
  }> => ({ changes: [] })),
  listWorkspaceDirectory: vi.fn(async () => [
    { name: 'README.md', path: 'README.md', kind: 'file', sizeBytes: 64 }
  ]),
  readWorkspaceFile: vi.fn(),
  revealInFinder: vi.fn(async () => undefined),
  searchWorkspaceEntries: vi.fn(async () => [
    { name: 'README.md', path: 'README.md', kind: 'file', sizeBytes: 64 }
  ]),
  getWorkspaceGitDiff: vi.fn(async (): Promise<{
    path: string
    mode: string
    diffLines: Array<{ type: 'unchanged' | 'del' | 'ins' | 'collapse'; text: string }>
    diffStats: { adds: number; dels: number }
  }> => ({
    path: '',
    mode: 'unstaged',
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  })),
  getTurnFileDiff: vi.fn(async (
    _conversationId: string,
    _turnId: string,
    _workspaceRoot: string,
    _path: string
  ): Promise<{
    path: string
    baselineMissing: boolean
    created: boolean
    diffLines: Array<{ type: 'unchanged' | 'del' | 'ins' | 'collapse'; text: string }>
    diffStats: { adds: number; dels: number }
  }> => ({
    path: '',
    baselineMissing: false,
    created: false,
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  }))
}))
/** 桌面端开关：`isTauriRuntime` 的替身，单测里按需打开（「显示文件位置」只在桌面端出现）。 */
const runtimeState = vi.hoisted(() => ({ tauri: false }))
const chatState = vi.hoisted(() => {
  const { reactive } = require('vue') as typeof import('vue')
  return reactive({
    generating: false,
    current: null as { id: string; messages: unknown[] } | null
  })
})

/**
 * 接管面板用到的桌面端点 / 活跃心跳。`getSandboxDesktop` 默认返回 null（面板不出现），
 * 单个用例里再按需覆盖。
 */
const desktopApi = vi.hoisted(() => ({
  getSandboxDesktop: vi.fn(
    async (): Promise<{ url: string; wsUrl: string | null; password: string | null } | null> => null
  ),
  setSandboxDesktopActive: vi.fn(async () => undefined),
  setSandboxDesktopSize: vi.fn(async () => undefined)
}))

/**
 * noVNC 实例：接管面板只在「挂载」时连一次，数实例就能判断面板是被重挂了、
 * 还是原地复用了旧实例（原地复用时 URL 不变 → 根本不会重连）。
 */
const rfbMock = vi.hoisted(() => {
  type Listener = (event: Event) => void
  const instances: MockRfb[] = []
  class MockRfb {
    listeners = new Map<string, Listener>()
    viewOnly = true
    focusOnClick = false
    scaleViewport = false
    clipViewport = true
    dragViewport = true
    disconnected = 0
    constructor(
      public target: HTMLElement,
      public url: string,
      public options?: Record<string, unknown>
    ) {
      instances.push(this)
    }
    addEventListener(type: string, listener: Listener) {
      this.listeners.set(type, listener)
    }
    removeEventListener(type: string) {
      this.listeners.delete(type)
    }
    emit(type: string) {
      this.listeners.get(type)?.(new Event(type))
    }
    disconnect() {
      this.disconnected += 1
    }
    focus() {}
    blur() {}
    clipboardPasteFrom() {}
    sendKey() {}
  }
  return { instances, MockRfb }
})

vi.mock('@novnc/novnc/lib/rfb.js', () => ({ default: rfbMock.MockRfb }))

vi.mock('../../lib/runtime', () => ({ isTauriRuntime: () => runtimeState.tauri }))
vi.mock('../../lib/api', () => ({
  deleteWorkspacePath: vi.fn(async () => undefined),
  getWorkspaceGitDiff: apiMocks.getWorkspaceGitDiff,
  getWorkspaceGitStatus: apiMocks.getWorkspaceGitStatus,
  getTurnFileDiff: apiMocks.getTurnFileDiff,
  listWorkspaceDirectory: apiMocks.listWorkspaceDirectory,
  openPathWithDefaultApp: vi.fn(),
  readWorkspaceFile: apiMocks.readWorkspaceFile,
  revealInFinder: apiMocks.revealInFinder,
  searchWorkspaceEntries: apiMocks.searchWorkspaceEntries,
  // 接管面板（`defineAsyncComponent`，只有进接管页才加载）
  getSandboxDesktop: desktopApi.getSandboxDesktop,
  setSandboxDesktopActive: desktopApi.setSandboxDesktopActive,
  setSandboxDesktopSize: desktopApi.setSandboxDesktopSize,
  getSandboxDesktopClipboard: vi.fn(async () => ''),
  setSandboxDesktopClipboard: vi.fn(async () => undefined)
}))

vi.mock('../../stores/chat', () => ({
  useChatStore: () => chatState
}))

const workspacePanelStoreMock = vi.hoisted(() => {
  const { reactive } = require('vue') as typeof import('vue')
  const store = reactive({
    pendingTurnDiff: null as unknown,
    pendingTurnChanges: null as unknown,
    pendingWorkspaceFile: null as unknown,
    consumePendingTurnDiff: () => null as unknown,
    consumePendingTurnChanges: vi.fn(() => null as unknown),
    consumePendingWorkspaceFile: vi.fn(() => null as unknown),
    setOpen: vi.fn(),
    toggleOpen: vi.fn(),
    readConversationTabs: vi.fn((_id: string): { activeView: string; docTabs: unknown[] } | null => null),
    saveConversationTabs: vi.fn(),
    setGitBranch: vi.fn(),
    gitBranchFor: vi.fn(() => '')
  })
  store.consumePendingWorkspaceFile = vi.fn(() => {
    const next = store.pendingWorkspaceFile
    store.pendingWorkspaceFile = null
    return next
  })
  return store
})

const consoleState = vi.hoisted(() => {
  const { reactive } = require('vue') as typeof import('vue')
  const state = reactive({
    tabs: [] as Array<{ id: string; workspaceRoot: string; conversationId: string; exited?: boolean }>,
    closedIds: [] as string[],
    close: async (id: string) => {
      state.closedIds.push(id)
      const index = state.tabs.findIndex(tab => tab.id === id)
      if (index >= 0) state.tabs.splice(index, 1)
    }
  })
  return state
})

vi.mock('../../stores/workspacePanel', () => ({
  useWorkspacePanelStore: () => workspacePanelStoreMock
}))

vi.mock('../../stores/console', () => ({
  useConsoleStore: () => consoleState
}))

import WorkspacePanel from './WorkspacePanel.vue'

const mountedApps: Array<ReturnType<typeof createApp>> = []

async function settle() {
  await Promise.resolve()
  await nextTick()
  await Promise.resolve()
  await nextTick()
}

/**
 * 等异步组件落地（`defineAsyncComponent` 要等动态 import 真正 resolve，跨宏任务）。
 * 用轮询而不是固定 tick 数，免得依赖打包器的解析时机。
 */
async function waitFor(check: () => boolean, rounds = 60) {
  for (let i = 0; i < rounds && !check(); i += 1) {
    await new Promise(resolve => setTimeout(resolve, 0))
    await nextTick()
  }
  expect(check()).toBe(true)
}

function resetTestState() {
  chatState.generating = false
  chatState.current = null
  consoleState.tabs.length = 0
  consoleState.closedIds.length = 0
}

/**
 * 变更审阅是虚拟滚动（@tanstack/vue-virtual 读 offsetHeight）：happy-dom 里所有元素尺寸都是 0，
 * 虚拟列表算不出可视窗口。这里给滚动容器 / 文件块 / 列表行补上固定高度，让窗口计算和真实浏览器一致。
 */
let reviewHeightSpy: ReturnType<typeof vi.spyOn> | null = null
function stubReviewViewport() {
  reviewHeightSpy = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function (this: HTMLElement) {
    if (
      this.classList.contains('workspace-review-stream')
      || this.classList.contains('workspace-review-list')
      || this.classList.contains('workspace-review-list-scroll')
    ) return 600
    if (this.classList.contains('review-row')) return 300
    if (this.classList.contains('change-row')) return 28
    return 0
  })
}

function mountPanel(props: Record<string, unknown>) {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(WorkspacePanel, props)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  // `clearAllMocks` 只清调用记录、不还原实现：默认值在这里重置，避免用例之间互相污染。
  desktopApi.getSandboxDesktop.mockResolvedValue(null)
  runtimeState.tauri = false
  rfbMock.instances.length = 0
  workspacePanelStoreMock.readConversationTabs.mockReturnValue(null)
  workspacePanelStoreMock.pendingTurnDiff = null
  workspacePanelStoreMock.pendingTurnChanges = null
  workspacePanelStoreMock.consumePendingTurnChanges.mockReturnValue(null)
  workspacePanelStoreMock.pendingWorkspaceFile = null
  apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [] })
  apiMocks.getWorkspaceGitDiff.mockResolvedValue({
    path: '',
    mode: 'unstaged',
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  })
  apiMocks.getTurnFileDiff.mockResolvedValue({
    path: '',
    baselineMissing: false,
    created: false,
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  })
  localStorage.removeItem('pointer.workspacePanel.width')
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  reviewHeightSpy?.mockRestore()
  reviewHeightSpy = null
  document.body.innerHTML = ''
  vi.clearAllMocks()
  resetTestState()
})

describe('WorkspacePanel refresh behavior', () => {
  it('publishes the branch to the shared store instead of rendering it in the workspace header', async () => {
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [], branch: 'main' })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()
    expect(workspacePanelStoreMock.setGitBranch).toHaveBeenCalledWith('/workspace', '', 'main')
    const header = host.querySelector('.workspace-header')
    expect(header?.textContent ?? '').not.toContain('main')
  })

  it('force-refreshes Git status when entering Changes, not when already there', async () => {
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [{ path: 'a.ts', status: 'modified', staged: false }]
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const changesTab = [...host.querySelectorAll<HTMLButtonElement>('.workspace-header-chip')]
      .find(btn => btn.textContent?.includes(t('workspace.changeCount', { count: 1 })))
    expect(changesTab).toBeTruthy()

    apiMocks.getWorkspaceGitStatus.mockClear()
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [
        { path: 'a.ts', status: 'modified', staged: false },
        { path: 'b.ts', status: 'added', staged: false }
      ]
    })
    changesTab!.click()
    await settle()
    expect(apiMocks.getWorkspaceGitStatus).toHaveBeenCalledWith('/workspace', undefined)
    expect(host.textContent).toContain('2')

    apiMocks.getWorkspaceGitStatus.mockClear()
    // Already on Changes — jumping to it again (view tab) should not re-fetch.
    host.querySelector<HTMLButtonElement>('.workspace-view-tab')!.click()
    await settle()
    expect(apiMocks.getWorkspaceGitStatus).not.toHaveBeenCalled()
  })

  it('silently refreshes the Git badge when the window regains focus', async () => {
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()
    apiMocks.getWorkspaceGitStatus.mockClear()

    // Bypass TTL from mount by waiting past 1.5s is slow in tests — fire focus
    // after advancing timers once the mount refresh window has elapsed.
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      vi.advanceTimersByTime(1_600)
      window.dispatchEvent(new Event('focus'))
      await settle()
      expect(apiMocks.getWorkspaceGitStatus).toHaveBeenCalledWith('/workspace', undefined)
    } finally {
      vi.useRealTimers()
    }
  })

  it('backs off the background Git refresh after a failure and resets after recovery', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    // 挂载时的强制刷新就失败：TTL 应从 1.5s 退到 3s。
    apiMocks.getWorkspaceGitStatus.mockRejectedValueOnce(new Error('workspace unavailable'))
    mountPanel({ workspaceRoot: '/workspace' })
    await settle()
    await settle()
    apiMocks.getWorkspaceGitStatus.mockClear()

    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      // 失败后退避到 3s：1.6s 的 focus 不该再发请求（死循环重试就是这么被掐掉的）。
      vi.advanceTimersByTime(1_600)
      window.dispatchEvent(new Event('focus'))
      await settle()
      expect(apiMocks.getWorkspaceGitStatus).not.toHaveBeenCalled()

      // 过了 3s 才重试；这次成功 → 立刻回到 1.5s 的正常节奏。
      vi.advanceTimersByTime(1_600)
      apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [] })
      window.dispatchEvent(new Event('focus'))
      await settle()
      expect(apiMocks.getWorkspaceGitStatus).toHaveBeenCalledTimes(1)

      vi.advanceTimersByTime(1_600)
      window.dispatchEvent(new Event('focus'))
      await settle()
      expect(apiMocks.getWorkspaceGitStatus).toHaveBeenCalledTimes(2)
    } finally {
      vi.useRealTimers()
      warn.mockRestore()
    }
  })

  it('reloads after conversationId arrives for an already-open workspace root', async () => {
    // Headless sandbox rejects workspace APIs without conversationId; hydration can
    // expose workspaceRoot first. When the id lands, reload must retry with it.
    const { reactive, h } = await import('vue')
    const props = reactive({
      workspaceRoot: '/workspace',
      conversationId: '',
      open: true
    })
    apiMocks.listWorkspaceDirectory.mockRejectedValueOnce(new Error('missing conversationId'))
    apiMocks.getWorkspaceGitStatus.mockRejectedValueOnce(new Error('missing conversationId'))

    const host = document.createElement('div')
    document.body.append(host)
    const app = createApp({ render: () => h(WorkspacePanel, props) })
    app.use(i18n)
    mountedApps.push(app)
    app.mount(host)
    await settle()

    apiMocks.listWorkspaceDirectory.mockClear()
    apiMocks.getWorkspaceGitStatus.mockClear()
    apiMocks.listWorkspaceDirectory.mockResolvedValue([
      { name: 'README.md', path: 'README.md', kind: 'file', sizeBytes: 64 }
    ])
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [] })

    props.conversationId = 'conversation-1'
    await settle()

    expect(apiMocks.listWorkspaceDirectory).toHaveBeenCalledWith('/workspace', undefined, 'conversation-1')
    expect(apiMocks.getWorkspaceGitStatus).toHaveBeenCalledWith('/workspace', 'conversation-1')
    expect(host.textContent).not.toContain(t('workspace.loadingWorkspace'))
  })

  it('refreshes the tree and Git badge after the current turn writes a file', async () => {
    chatState.current = {
      id: 'conversation-1',
      messages: [
        { id: 'turn-1', role: 'user', content: '更新文件' },
        {
          id: 'assistant-1',
          role: 'assistant',
          content: '',
          toolCalls: [{
            id: 'tool-1',
            name: 'file_write',
            status: 'success',
            arguments: '{"path":"src/new.ts"}',
            result: '{"success":true,"path":"src/new.ts"}'
          }]
        }
      ] as any
    }
    chatState.generating = true
    mountPanel({
      workspaceRoot: '/workspace',
      conversationId: 'conversation-1'
    })
    await settle()
    apiMocks.listWorkspaceDirectory.mockClear()
    apiMocks.getWorkspaceGitStatus.mockClear()

    chatState.generating = false
    await nextTick()
    await settle()

    expect(apiMocks.listWorkspaceDirectory).toHaveBeenCalledWith('/workspace', undefined, 'conversation-1')
    expect(apiMocks.getWorkspaceGitStatus).toHaveBeenCalledWith('/workspace', 'conversation-1')
  })
})

describe('WorkspacePanel reveal action', () => {
  /**
   * 「显示文件位置」在 Tauri 命令线程里跑——那里没有会话绑定。面板必须把会话 id 和
   * 工作区根一起传下去，后端才能重放该会话的环境（否则 local 档位报「执行环境未绑定」）。
   */
  it('passes the conversation id and workspace root so the command can bind its env', async () => {
    runtimeState.tauri = true
    const host = mountPanel({ workspaceRoot: '/w', conversationId: 'c1' })
    await settle()
    await waitFor(() => !!host.querySelector('[data-workspace-tree-path="README.md"]'))

    const node = host.querySelector('[data-workspace-tree-path="README.md"]')!
    node.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    await settle()

    // 菜单 teleport 到 body，不能只在挂载容器里找。
    const reveal = [...document.body.querySelectorAll('button')].find(button =>
      button.textContent?.includes(t('workspace.revealInFinder'))
    )
    expect(reveal).toBeTruthy()
    reveal!.click()
    await settle()

    expect(apiMocks.revealInFinder).toHaveBeenCalledWith('/w/README.md', 'c1', '/w')
  })
})

describe('Workspace view pill + collapsed rail', () => {
  it('hides the collapsed rail when only Files is reachable, shows Files with changes', async () => {
    // 无变更/终端/桌面且停在 files：展开按钮本身就能回到 files，胶囊不渲染
    const closed = mountPanel({ workspaceRoot: '/workspace', open: false })
    await settle()
    expect(closed.querySelector('[data-workspace-rail]')).toBeNull()
    expect(closed.querySelector('.workspace-panel-body')).toBeNull()

    // 有变更 → 胶囊出现（Files + Changes），点 Files 仍是一步展开到文件视图
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [{ path: 'a.ts', status: 'M.', staged: false }]
    })
    const withChanges = mountPanel({ workspaceRoot: '/workspace', open: false })
    await settle()
    const rail = withChanges.querySelector('[data-workspace-rail]')
    expect(rail).toBeTruthy()
    const labels = [...rail!.querySelectorAll<HTMLButtonElement>('.workspace-rail-btn')]
      .map(btn => btn.getAttribute('aria-label'))
    expect(labels).toEqual([t('workspace.filesTab'), t('workspace.changesTab')])

    rail!.querySelector<HTMLButtonElement>('.workspace-rail-btn')!.click()
    await settle()
    expect(workspacePanelStoreMock.setOpen).toHaveBeenCalledWith(true)
  })

  it('keeps the collapsed Files entry when the last active view is not files', async () => {
    // 上次停在 changes：展开按钮会回到 changes，胶囊里的 Files 提供一步回文件树
    workspacePanelStoreMock.readConversationTabs.mockImplementation((id: string) =>
      id === 'conv-1' ? { activeView: 'changes', viewTabs: ['files', 'changes'], docTabs: [] } : null
    )
    const closed = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-1', open: false })
    await settle()
    const rail = closed.querySelector('[data-workspace-rail]')
    expect(rail).toBeTruthy()
    const labels = [...rail!.querySelectorAll<HTMLButtonElement>('.workspace-rail-btn')]
      .map(btn => btn.getAttribute('aria-label'))
    expect(labels).toEqual([t('workspace.filesTab')])
  })

  it('rail terminal badge counts only live workspace sessions and refreshes on exit/close', async () => {
    consoleState.tabs.push({ id: 't1', workspaceRoot: '/workspace', conversationId: '' })
    const host = mountPanel({ workspaceRoot: '/workspace', open: false })
    await settle()
    const terminalBtn = () =>
      [...host.querySelectorAll<HTMLButtonElement>('.workspace-rail-btn')]
        .find(btn => btn.getAttribute('aria-label') === t('workspace.debugTerminal'))
    expect(terminalBtn()?.querySelector('.workspace-rail-badge')?.textContent).toBe('1')

    // shell 自己退出（exited）→ 不再计入数字，胶囊上终端图标消失
    consoleState.tabs[0]!.exited = true
    await settle()
    expect(terminalBtn()).toBeUndefined()

    // 恢复存活 → 数字回来；关掉 tab → 数字消失
    consoleState.tabs[0]!.exited = false
    await settle()
    expect(terminalBtn()?.querySelector('.workspace-rail-badge')?.textContent).toBe('1')
    consoleState.tabs.splice(0, 1)
    await settle()
    expect(terminalBtn()).toBeUndefined()
  })

  it('closing the terminal view tab also closes the workspace console sessions', async () => {
    consoleState.tabs.push({ id: 't1', workspaceRoot: '/workspace', conversationId: '' })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()
    host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
    await settle()
    const terminalItem = [...host.querySelectorAll<HTMLButtonElement>('.workspace-launcher-item')]
      .find(el => el.textContent?.includes(t('workspace.launcherTerminal')))!
    terminalItem.click()
    await settle()

    const terminalTab = [...host.querySelectorAll<HTMLButtonElement>('.workspace-view-tab')]
      .find(tab => tab.textContent?.includes(t('workspace.debugTerminal')))!
    terminalTab.querySelector<SVGElement>('.tab-close')!.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await settle()
    expect(consoleState.closedIds).toContain('t1')
    expect(consoleState.tabs).toHaveLength(0)
    expect([...host.querySelectorAll<HTMLButtonElement>('.workspace-view-tab')]
      .some(tab => tab.textContent?.includes(t('workspace.debugTerminal')))).toBe(false)
  })

  it('keeps Changes and Terminal as separate view tabs opened from the + launcher', async () => {
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [{ path: 'a.ts', status: '.M', staged: false }]
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const openFromLauncher = async (label: string) => {
      host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
      await settle()
      const item = [...host.querySelectorAll<HTMLButtonElement>('.workspace-launcher-item')]
        .find(el => el.textContent?.includes(label))!
      item.click()
      await settle()
    }
    const viewTabLabels = () => [...host.querySelectorAll<HTMLButtonElement>('.workspace-view-tab')]
      .map(tab => tab.textContent?.trim() ?? '')

    await openFromLauncher(t('workspace.launcherChanges'))
    await openFromLauncher(t('workspace.launcherTerminal'))

    const labels = viewTabLabels()
    expect(labels.length).toBe(3)
    expect(labels.some(label => label.includes(t('workspace.changesTab')))).toBe(true)
    expect(labels.some(label => label.includes(t('workspace.debugTerminal')))).toBe(true)

    const changesTab = [...host.querySelectorAll<HTMLButtonElement>('.workspace-view-tab')]
      .find(tab => tab.textContent?.includes(t('workspace.changesTab')))!
    changesTab.click()
    await settle()
    expect(host.querySelector('.workspace-segments')).toBeTruthy()

    // Closing the active Changes tab hands focus to its neighbour and removes it.
    const closeBtn = [...host.querySelectorAll<HTMLButtonElement>('.workspace-view-tab')]
      .find(tab => tab.textContent?.includes(t('workspace.changesTab')))!
      .querySelector<SVGElement>('.tab-close')!
    closeBtn.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await settle()
    expect(viewTabLabels().some(label => label.includes(t('workspace.changesTab')))).toBe(false)
    expect(host.querySelector('.workspace-view-tab.is-active')?.textContent).toContain('workspace')
  })

  it('hides the rail when open and switches views through the pill / changes chip', async () => {
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [{ path: 'a.ts', status: 'M.', staged: true }]
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    expect(host.querySelector('[data-workspace-rail]')).toBeNull()
    const pill = () => host.querySelector<HTMLButtonElement>('.workspace-view-tab')!
    expect(pill().classList.contains('is-active')).toBe(true)
    expect(pill().textContent).toContain('workspace')

    const chip = [...host.querySelectorAll<HTMLButtonElement>('.workspace-header-chip')]
      .find(btn => btn.textContent?.includes(t('workspace.changeCount', { count: 1 })))!
    chip.click()
    await settle()
    expect(host.querySelector('.workspace-segments')).toBeTruthy()
    expect(host.querySelector('.workspace-view-tab.is-active')?.textContent)
      .toContain(t('workspace.changesTab'))
    expect(host.querySelector('.workspace-view-tab-badge')?.textContent).toBe('1')

    // Clicking the pill returns to the current view (no collapse).
    pill().click()
    await settle()
    expect(host.querySelector('.workspace-segments')).toBeTruthy()
  })

  it('falls back to Files when changes clear while viewing Changes', async () => {
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [{ path: 'a.ts', status: 'M.', staged: true }]
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const chip = [...host.querySelectorAll<HTMLButtonElement>('.workspace-header-chip')]
      .find(btn => btn.textContent?.includes(t('workspace.changeCount', { count: 1 })))!
    chip.click()
    await settle()
    expect(host.querySelector('.workspace-view-tab.is-active')?.textContent)
      .toContain(t('workspace.changesTab'))

    apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [] })
    vi.useFakeTimers({ shouldAdvanceTime: true })
    try {
      vi.advanceTimersByTime(1_600)
      window.dispatchEvent(new Event('focus'))
      await settle()
    } finally {
      vi.useRealTimers()
    }
    expect(host.querySelector('.workspace-view-tab.is-active')?.textContent)
      .not.toContain(t('workspace.changesTab'))
  })
})

describe('WorkspacePanel Markdown references', () => {
  it('opens a relative Markdown reference in a workspace preview tab', async () => {
    apiMocks.readWorkspaceFile.mockImplementation(async (_root: string, path: string) => ({
      path,
      content: path === 'README.md'
        ? '- **用户**：[`docs/user/getting-started.md`](docs/user/getting-started.md)'
        : '# Getting started',
      sizeBytes: 64,
      truncated: false,
      binary: false
    }))
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const readmeRow = [...host.querySelectorAll<HTMLElement>('[role="button"], button')]
      .find(element => element.textContent?.includes('README.md'))
    readmeRow?.click()
    await settle()
    const reference = host.querySelector<HTMLAnchorElement>('a[href="docs/user/getting-started.md"]')
    expect(reference).not.toBeNull()
    reference?.click()
    await settle()

    expect(apiMocks.readWorkspaceFile)
      .toHaveBeenLastCalledWith('/workspace', 'docs/user/getting-started.md', undefined)
    expect(host.textContent).toContain('Getting started')
  })

  it('keeps the current preview when a Markdown reference target is unavailable', async () => {
    apiMocks.readWorkspaceFile.mockImplementation(async (_root: string, path: string) => {
      if (path === 'README.md') {
        return {
          path,
          content: '[Missing document](docs/missing.md)',
          sizeBytes: 64,
          truncated: false,
          binary: false
        }
      }
      throw new Error('File not found')
    })
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const readmeRow = [...host.querySelectorAll<HTMLElement>('[role="button"], button')]
      .find(element => element.textContent?.includes('README.md'))
    readmeRow?.click()
    await settle()
    host.querySelector<HTMLAnchorElement>('a[href="docs/missing.md"]')?.click()
    await settle()

    expect(apiMocks.readWorkspaceFile)
      .toHaveBeenLastCalledWith('/workspace', 'docs/missing.md', undefined)
    expect(host.querySelectorAll('.workspace-preview-tab')).toHaveLength(1)
    expect(host.querySelector('.workspace-preview-tab.is-active')?.textContent).toContain('README.md')
    expect(warn).toHaveBeenCalledWith(
      '[WorkspacePanel] Markdown reference target is unavailable',
      expect.objectContaining({ path: 'docs/missing.md' })
    )
    warn.mockRestore()
  })

  it('reuses the open tab and moves the highlight when a pointer-file line request repeats', async () => {
    apiMocks.readWorkspaceFile.mockImplementation(async (_root: string, path: string) => ({
      path,
      content: 'line1\nline2\nline3\nline4\nline5',
      sizeBytes: 30,
      truncated: false,
      binary: false
    }))
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    workspacePanelStoreMock.pendingWorkspaceFile = { conversationId: '', path: 'src/main.ts', line: 2 }
    await settle()
    workspacePanelStoreMock.pendingWorkspaceFile = { conversationId: '', path: 'src/main.ts', line: 4 }
    await settle()

    expect(host.querySelectorAll('.workspace-preview-tab')).toHaveLength(1)
    expect(apiMocks.readWorkspaceFile).toHaveBeenCalledTimes(1)
    const highlighted = host.querySelectorAll('.file-preview-row.is-target-line')
    expect(highlighted).toHaveLength(1)
    expect(highlighted[0]?.getAttribute('data-line')).toBe('4')
  })

  it('clears the line highlight after switching to another file and back', async () => {
    apiMocks.readWorkspaceFile.mockImplementation(async (_root: string, path: string) => ({
      path,
      content: 'line1\nline2\nline3\nline4\nline5',
      sizeBytes: 30,
      truncated: false,
      binary: false
    }))
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    workspacePanelStoreMock.pendingWorkspaceFile = { conversationId: '', path: 'src/main.ts', line: 4 }
    await settle()
    expect(host.querySelectorAll('.file-preview-row.is-target-line')).toHaveLength(1)

    // 切到别的文件：旧文件的高亮随之清掉（tab 还挂着，只是不亮）。
    workspacePanelStoreMock.pendingWorkspaceFile = { conversationId: '', path: 'src/other.ts' }
    await settle()
    expect(host.querySelectorAll('.file-preview-row.is-target-line')).toHaveLength(0)

    // 再切回原文件也不会重新亮起来。
    const mainTab = [...host.querySelectorAll<HTMLButtonElement>('.workspace-preview-tab')]
      .find(tab => tab.textContent?.includes('main.ts'))!
    mainTab.click()
    await settle()
    expect(host.querySelectorAll('.file-preview-row.is-target-line')).toHaveLength(0)
  })

  it('covers the panel while dragging the resize handle', async () => {
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const panel = host.querySelector('.workspace-panel')
    const handle = host.querySelector('.workspace-resize-handle')
    expect(panel).toBeTruthy()
    expect(handle).toBeTruthy()
    expect(panel?.classList.contains('is-resizing')).toBe(false)

    handle?.dispatchEvent(new MouseEvent('mousedown', { button: 0, clientX: 800, bubbles: true }))
    await settle()
    expect(panel?.classList.contains('is-resizing')).toBe(true)

    window.dispatchEvent(new MouseEvent('mouseup', { button: 0, clientX: 760, bubbles: true }))
    await settle()
    expect(panel?.classList.contains('is-resizing')).toBe(false)
  })

  it('stays mounted on narrow viewports: overlays the chat while open, keeps the rail when collapsed', async () => {
    const openHost = mountPanel({ workspaceRoot: '/workspace', open: true })
    await settle()
    const openPanel = openHost.querySelector('.workspace-panel')
    expect(openPanel?.classList.contains('hidden')).toBe(false)
    expect(openPanel?.classList.contains('max-lg:absolute')).toBe(true)

    consoleState.tabs.push({ id: 't1', workspaceRoot: '/workspace', conversationId: '' })
    const closedHost = mountPanel({ workspaceRoot: '/workspace', open: false })
    await settle()
    const closedPanel = closedHost.querySelector('.workspace-panel')
    expect(closedPanel?.classList.contains('hidden')).toBe(false)
    expect(closedPanel?.classList.contains('max-lg:absolute')).toBe(false)
    // 收起态脱离文档流、从顶栏（h-10）下方开始，不占顶栏宽度
    expect(closedPanel?.classList.contains('absolute')).toBe(true)
    expect(closedPanel?.classList.contains('top-10')).toBe(true)
    expect(closedHost.querySelector('.workspace-rail')).toBeTruthy()
  })
})

describe('WorkspacePanel desktop reconnect', () => {
  const endpoint = {
    url: 'http://127.0.0.1:6080',
    wsUrl: 'ws://127.0.0.1:6080/websockify',
    password: null
  }

  it('端点不变时点重连也重挂面板：换一个 RFB 实例、用同一个 URL 重新连', async () => {
    desktopApi.getSandboxDesktop.mockResolvedValue(endpoint)
    const host = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-1' })
    await settle()

    // 端点有了才出现接管页入口（＋ 菜单）
    host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
    await settle()
    const desktopTab = [...host.querySelectorAll<HTMLButtonElement>('.workspace-launcher-item')]
      .find(item => item.textContent?.includes(t('workspace.launcherDesktop')))
    expect(desktopTab).toBeTruthy()
    desktopTab!.click()
    await waitFor(() => rfbMock.instances.length === 1)

    const firstScreen = host.querySelector('.desktop-screen')
    expect(firstScreen).toBeTruthy()
    expect(rfbMock.instances[0].url).toBe(endpoint.wsUrl)

    // 对端断开（端口没变），点重连
    rfbMock.instances[0].emit('disconnect')
    await settle()
    const reconnectBtn = host.querySelector<HTMLButtonElement>(
      `[title="${t('workspace.desktopReconnect')}"]`
    )
    expect(reconnectBtn).toBeTruthy()
    reconnectBtn!.click()

    // 关键：URL 没变也必须重新建连——旧实例被 teardown，新实例拿同一个地址再连一次
    await waitFor(() => rfbMock.instances.length === 2)
    expect(rfbMock.instances[0].disconnected).toBe(1)
    expect(rfbMock.instances[1].url).toBe(endpoint.wsUrl)
    // 面板确实换了实例（重挂），不是原地复用
    expect(host.querySelector('.desktop-screen')).not.toBe(firstScreen)
  })
})

describe('WorkspacePanel launcher', () => {
  it('opens from ＋ with fixed-view entries and searches files', async () => {
    apiMocks.readWorkspaceFile.mockResolvedValue({
      path: 'README.md',
      content: '# Hello',
      sizeBytes: 7,
      truncated: false,
      binary: false
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
    await settle()
    const launcher = host.querySelector('.workspace-launcher')
    expect(launcher).toBeTruthy()
    expect(launcher!.textContent).toContain(t('workspace.launcherFiles'))
    expect(launcher!.textContent).toContain(t('workspace.launcherChanges'))
    expect(launcher!.textContent).toContain(t('workspace.launcherTerminal'))

    const input = launcher!.querySelector<HTMLInputElement>('input')!
    input.value = 'README'
    input.dispatchEvent(new Event('input'))
    await new Promise(resolve => setTimeout(resolve, 550))
    await settle()
    expect(apiMocks.searchWorkspaceEntries).toHaveBeenCalledWith('/workspace', 'README', 30, undefined)

    const hit = [...launcher!.querySelectorAll<HTMLButtonElement>('.workspace-launcher-item')]
      .find(item => item.textContent?.includes('README.md'))!
    hit.click()
    await settle()
    expect(host.querySelector('.workspace-launcher')).toBeNull()
    expect(apiMocks.readWorkspaceFile).toHaveBeenCalledWith('/workspace', 'README.md', undefined)
    expect(host.querySelector('.workspace-preview-tab.is-active')?.textContent).toContain('README.md')
  })

  it('keeps the file name visible in narrow search results by truncating the directory first', async () => {
    apiMocks.searchWorkspaceEntries.mockResolvedValueOnce([
      { name: 'message-turn-very-long-name.md', path: 'docs/ui/message-turn-very-long-name.md', kind: 'file', sizeBytes: 64 }
    ])
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()
    host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
    await settle()
    const input = host.querySelector<HTMLInputElement>('.workspace-launcher input')!
    input.value = 'message'
    input.dispatchEvent(new Event('input'))
    await new Promise(resolve => setTimeout(resolve, 550))
    await settle()
    const item = host.querySelector<HTMLButtonElement>('.workspace-launcher .workspace-launcher-item')!
    expect(item.querySelector('span[title]')?.getAttribute('title')).toBe('docs/ui/message-turn-very-long-name.md')
    // 前置 LRM 防止 direction: rtl 下开头的点号/字符被 bidi 重排到行尾
    const texts = [...item.querySelectorAll('span')].map(span => span.textContent)
    expect(texts).toContain('\u200Edocs/ui')
    expect(texts).toContain('\u200Emessage-turn-very-long-name.md')
  })
})

describe('WorkspacePanel changes segments', () => {
  it('groups turn / unstaged / staged into one continuous diff stream', async () => {
    stubReviewViewport()
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [
        { path: 'staged.ts', status: 'M.', staged: true },
        { path: 'work.ts', status: '.M', staged: false }
      ]
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const changesBtn = [...host.querySelectorAll<HTMLButtonElement>('.workspace-header-chip')]
      .find(btn => btn.textContent?.includes(t('workspace.changeCount', { count: 2 })))!
    changesBtn.click()
    await settle()

    const segments = [...host.querySelectorAll<HTMLButtonElement>('.workspace-segment')]
    expect(segments.map(seg => seg.textContent?.trim())).toEqual([
      `${t('workspace.changesSegmentTurn')}0`,
      `${t('workspace.changesSegmentUnstaged')}1`,
      `${t('workspace.changesSegmentStaged')}1`
    ])

    segments[1].click()
    await settle()
    const blocks = [...host.querySelectorAll<HTMLElement>('.workspace-review-stream .review-file')]
    expect(blocks.map(block => block.textContent)).toEqual([expect.stringContaining('work.ts')])
    expect(apiMocks.getWorkspaceGitDiff).toHaveBeenCalledWith('/workspace', 'work.ts', '.M', undefined)

    // 点文件头里的「在标签中打开」才开 diff 标签
    blocks[0].querySelector<HTMLButtonElement>('.workspace-icon-btn')!.click()
    await settle()
    expect(host.querySelector('.workspace-preview-tab.is-active')?.textContent).toContain('work.ts')

    segments[2].click()
    await settle()
    const stagedBlocks = [...host.querySelectorAll<HTMLElement>('.workspace-review-stream .review-file')]
    expect(stagedBlocks.map(block => block.textContent)).toEqual([expect.stringContaining('staged.ts')])
  })

  it('keeps turn changes reachable when the workspace is not a git repository', async () => {
    stubReviewViewport()
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [],
      error: { code: 'not_repository', message: 'not a git repository' }
    })
    apiMocks.getTurnFileDiff.mockResolvedValue({
      path: 'src/new.ts',
      baselineMissing: false,
      created: true,
      diffLines: [{ type: 'ins', text: 'x' }],
      diffStats: { adds: 1, dels: 0 }
    })
    chatState.current = {
      id: 'conv-nogit',
      messages: [
        { id: 'turn-1', role: 'user', content: '生成文件' },
        {
          id: 'assistant-1',
          role: 'assistant',
          content: '',
          toolCalls: [{
            id: 'tool-1',
            name: 'file_write',
            status: 'success',
            arguments: '{"path":"src/new.ts"}',
            result: '{"success":true,"path":"src/new.ts"}'
          }]
        }
      ] as any
    }
    const host = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-nogit' })
    await settle()

    host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
    await settle()
    const turnItem = [...host.querySelectorAll<HTMLButtonElement>('.workspace-launcher-item')]
      .find(item => item.textContent?.includes(t('workspace.launcherTurnChanges', { count: 1 })))!
    expect(turnItem).toBeTruthy()
    turnItem.click()
    await settle()

    const blocks = [...host.querySelectorAll<HTMLElement>('.workspace-review-stream .review-file')]
    expect(blocks.map(block => block.textContent)).toEqual([expect.stringContaining('src/new.ts')])
    expect(apiMocks.getTurnFileDiff).toHaveBeenCalled()
    blocks[0].querySelector<HTMLButtonElement>('.workspace-icon-btn')!.click()
    await settle()
    expect(host.querySelector('.workspace-preview-tab.is-active')?.textContent).toContain('new.ts')

    // 未暂存/已暂存段才显示 git 错误与初始化入口
    const segments = [...host.querySelectorAll<HTMLButtonElement>('.workspace-segment')]
    segments[1].click()
    await settle()
    expect(host.textContent).toContain(t('workspace.notGitRepo'))
    expect(host.textContent).toContain(t('workspace.initGit'))
  })

  it('drops reverted turn files once their live diff is empty', async () => {
    stubReviewViewport()
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [] })
    apiMocks.getTurnFileDiff.mockImplementation(async (
      _conversationId: string,
      _turnId: string,
      _workspaceRoot: string,
      path: string
    ) => ({
      path,
      baselineMissing: false,
      created: false,
      diffLines: path === 'src/kept.ts'
        ? [{ type: 'ins', text: 'x' }]
        : [{ type: 'unchanged', text: 'same' }],
      diffStats: path === 'src/kept.ts' ? { adds: 1, dels: 0 } : { adds: 0, dels: 0 }
    }))
    chatState.current = {
      id: 'conv-revert',
      messages: [
        { id: 'turn-1', role: 'user', content: '改两个文件' },
        {
          id: 'assistant-1',
          role: 'assistant',
          content: '',
          toolCalls: [
            {
              id: 'tool-1',
              name: 'file_edit',
              status: 'success',
              arguments: '{"path":"src/kept.ts"}',
              result: '{"success":true,"path":"src/kept.ts"}'
            },
            {
              id: 'tool-2',
              name: 'file_edit',
              status: 'success',
              arguments: '{"path":"src/back.ts"}',
              result: '{"success":true,"path":"src/back.ts"}'
            }
          ]
        }
      ] as any
    }
    const host = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-revert' })
    await settle()

    host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
    await settle()
    const turnItem = [...host.querySelectorAll<HTMLButtonElement>('.workspace-launcher-item')]
      .find(item => item.textContent?.includes(t('workspace.launcherTurnChanges', { count: 2 })))!
    expect(turnItem).toBeTruthy()
    turnItem.click()
    await settle()
    await waitFor(() => {
      const first = host.querySelector<HTMLButtonElement>('.workspace-segment')
      return first?.textContent?.trim() === `${t('workspace.changesSegmentTurn')}1`
    })

    const segments = [...host.querySelectorAll<HTMLButtonElement>('.workspace-segment')]
    expect(segments[0].textContent?.trim()).toBe(`${t('workspace.changesSegmentTurn')}1`)
    const blocks = [...host.querySelectorAll<HTMLElement>('.workspace-review-stream .review-file')]
    expect(blocks.map(block => block.textContent)).toEqual([expect.stringContaining('src/kept.ts')])
    expect(blocks.some(block => block.textContent?.includes('src/back.ts'))).toBe(false)

    // 剩下的文件也在别处被撤回：重新校验后本轮改动归零
    apiMocks.getTurnFileDiff.mockResolvedValue({
      path: '',
      baselineMissing: false,
      created: false,
      diffLines: [],
      diffStats: { adds: 0, dels: 0 }
    })
    window.dispatchEvent(new Event('focus'))
    await settle()
    await waitFor(() => {
      const first = host.querySelector<HTMLButtonElement>('.workspace-segment')
      return first?.textContent?.trim() === `${t('workspace.changesSegmentTurn')}0`
    })
    expect(host.querySelectorAll('.workspace-review-stream .review-file').length).toBe(0)
  })

  it('keeps outside change entries git-only when only turn changes exist', async () => {
    stubReviewViewport()
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [] })
    apiMocks.getTurnFileDiff.mockResolvedValue({
      path: 'src/a.ts',
      baselineMissing: false,
      created: false,
      diffLines: [{ type: 'del', text: 'x' }],
      diffStats: { adds: 0, dels: 2 }
    })
    chatState.current = {
      id: 'conv-turn-only',
      messages: [
        { id: 'turn-1', role: 'user', content: '撤销全部更改' },
        {
          id: 'assistant-1',
          role: 'assistant',
          content: '',
          toolCalls: [{
            id: 'tool-1',
            name: 'file_edit',
            status: 'success',
            arguments: '{"path":"src/a.ts"}',
            result: '{"success":true,"path":"src/a.ts"}'
          }]
        }
      ] as any
    }

    // 外面（chip / 徽标 / 收起态胶囊）只算 git 未提交变更：git 干净时不显示
    const host = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-turn-only' })
    await settle()
    expect(host.querySelector('.workspace-header-chip')).toBeNull()
    const closed = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-turn-only', open: false })
    await settle()
    expect(closed.querySelector('[data-workspace-rail]')).toBeNull()

    // 面板里仍能看本轮改动
    host.querySelector<HTMLButtonElement>('.workspace-tab-add')!.click()
    await settle()
    const turnItem = [...host.querySelectorAll<HTMLButtonElement>('.workspace-launcher-item')]
      .find(item => item.textContent?.includes(t('workspace.launcherTurnChanges', { count: 1 })))!
    expect(turnItem).toBeTruthy()
  })

  it('opens the changes view on the turn segment when a pendingTurnChanges request arrives', async () => {
    stubReviewViewport()
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes: [] })
    apiMocks.getTurnFileDiff.mockResolvedValue({
      path: 'src/a.ts',
      baselineMissing: false,
      created: false,
      diffLines: [{ type: 'ins', text: 'x' }],
      diffStats: { adds: 1, dels: 0 }
    })
    chatState.current = {
      id: 'conv-turn-req',
      messages: [
        { id: 'turn-1', role: 'user', content: '改一下' },
        {
          id: 'assistant-1',
          role: 'assistant',
          content: '',
          toolCalls: [{
            id: 'tool-1',
            name: 'file_edit',
            status: 'success',
            arguments: '{"path":"src/a.ts"}',
            result: '{"success":true,"path":"src/a.ts"}'
          }]
        }
      ] as any
    }
    const host = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-turn-req' })
    await settle()

    const request = { conversationId: 'conv-turn-req' }
    workspacePanelStoreMock.consumePendingTurnChanges.mockReturnValue(request)
    workspacePanelStoreMock.pendingTurnChanges = request
    await settle()
    await waitFor(() => !!host.querySelector('.workspace-segment.is-active'))

    expect(workspacePanelStoreMock.consumePendingTurnChanges).toHaveBeenCalled()
    expect(host.querySelector('.workspace-view-tab.is-active')?.textContent).toContain(
      t('workspace.changesTab')
    )
    expect(host.querySelector('.workspace-segment.is-active')?.textContent).toContain(
      t('workspace.changesSegmentTurn')
    )
    expect(host.querySelectorAll('.workspace-review-stream .review-file').length).toBe(1)
  })

  it('places the new-tab button right after the tab strip, before the right-side chips', async () => {
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()
    const strip = host.querySelector('.workspace-tab-strip')!
    const add = host.querySelector('.workspace-tab-add')!
    expect(strip.nextElementSibling).toBe(add)
    // 加号与右侧状态 chip 之间有弹性占位，chip 仍贴右
    expect(add.nextElementSibling?.classList.contains('flex-1')).toBe(true)
  })

  it('splits the review into a file list + continuous diff stream on wide panels', async () => {
    stubReviewViewport()
    localStorage.setItem('pointer.workspacePanel.width', '700')
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [
        { path: 'a.ts', status: '.M', staged: false },
        { path: 'b.ts', status: '.M', staged: false }
      ]
    })
    apiMocks.getWorkspaceGitDiff.mockResolvedValue({
      path: 'a.ts',
      mode: 'unstaged',
      diffLines: [{ type: 'ins', text: 'const a = 1' }],
      diffStats: { adds: 1, dels: 0 }
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const changesBtn = [...host.querySelectorAll<HTMLButtonElement>('.workspace-header-chip')]
      .find(btn => btn.textContent?.includes(t('workspace.changeCount', { count: 2 })))!
    changesBtn.click()
    await settle()
    const segments = [...host.querySelectorAll<HTMLButtonElement>('.workspace-segment')]
    segments[1].click()
    await settle()

    const rows = [...host.querySelectorAll<HTMLButtonElement>('.workspace-review-list .change-row')]
    expect(rows.map(row => row.textContent)).toEqual([
      expect.stringContaining('a.ts'),
      expect.stringContaining('b.ts')
    ])
    // 连续流：同一滚动容器里两个文件块，默认拉前两个文件的 Diff
    expect(host.querySelectorAll('.workspace-review-stream .review-file').length).toBe(2)
    await waitFor(() => host.querySelectorAll('.workspace-review-stream .diff-view-embedded').length === 2)
    expect(apiMocks.getWorkspaceGitDiff).toHaveBeenCalledTimes(2)

    // 行内 +/− 统计（合计汇总行已去掉）
    const statsRows = [...host.querySelectorAll<HTMLButtonElement>('.workspace-review-list .change-row')]
    expect(statsRows[0].textContent).toContain('+1')
    expect(statsRows[1].textContent).toContain('+1')
    expect(host.querySelector('.workspace-review-summary')).toBeNull()

    // 分段条收进左列，右侧 Diff 流直接到顶（右上角不留空白）
    const leftColumn = host.querySelector<HTMLElement>('.workspace-review-list')!
    const stream = host.querySelector<HTMLElement>('.workspace-review-stream')!
    expect(leftColumn.querySelector('.workspace-segments')).not.toBeNull()
    expect(stream.contains(leftColumn)).toBe(false)
    expect(stream.parentElement).toBe(leftColumn.parentElement)

    // 点左列表只联动滚动/高亮，不新开标签
    rows[1].click()
    await settle()
    expect(host.querySelector('.workspace-preview-tab.is-active')).toBeNull()
    const freshRows = [...host.querySelectorAll<HTMLButtonElement>('.workspace-review-list .change-row')]
    expect(freshRows[1].classList.contains('is-selected')).toBe(true)
  })

  it('only renders the visible window when a segment has hundreds of files', async () => {
    stubReviewViewport()
    localStorage.setItem('pointer.workspacePanel.width', '700')
    const changes = Array.from({ length: 120 }, (_, index) => ({
      path: `src/file-${String(index).padStart(3, '0')}.ts`,
      status: '.M',
      staged: false
    }))
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({ changes })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const changesBtn = [...host.querySelectorAll<HTMLButtonElement>('.workspace-header-chip')]
      .find(btn => btn.textContent?.includes(t('workspace.changeCount', { count: 120 })))!
    changesBtn.click()
    await settle()
    const segments = [...host.querySelectorAll<HTMLButtonElement>('.workspace-segment')]
    segments[1].click()
    await settle()

    const stream = host.querySelector<HTMLDivElement>('.workspace-review-stream')!
    const list = host.querySelector<HTMLDivElement>('.workspace-review-list')!
    await waitFor(() => stream.querySelectorAll('.review-row').length > 0)
    // 120 个文件，只渲染视口附近几块 + 少量 overscan，左侧列表同理
    expect(stream.querySelectorAll('.review-row').length).toBeLessThan(12)
    expect(list.querySelectorAll('.change-row').length).toBeLessThan(50)
    expect(apiMocks.getWorkspaceGitDiff.mock.calls.length).toBeLessThan(12)

    // 滚到后段：渲染窗口跟着换，依然不是全量渲染
    stream.scrollTop = 300 * 80
    stream.dispatchEvent(new Event('scroll'))
    await waitFor(() => stream.querySelectorAll('.review-row').length > 0
      && [...stream.querySelectorAll('.review-row')].some(row => row.textContent?.includes('file-08')))
    expect(stream.querySelectorAll('.review-row').length).toBeLessThan(12)
    expect(stream.textContent).not.toContain('file-000.ts')
  })
})

describe('WorkspacePanel per-conversation tabs', () => {
  it('restores the saved active view and doc tabs for a conversation', async () => {
    apiMocks.readWorkspaceFile.mockResolvedValue({
      path: 'a.ts',
      content: 'const a = 1',
      sizeBytes: 11,
      truncated: false,
      binary: false
    })
    workspacePanelStoreMock.readConversationTabs.mockImplementation((id: string) =>
      id === 'conv-1'
        ? {
            activeView: 'doc-file',
            docTabs: [{ id: 'doc-file', kind: 'file', path: 'a.ts', title: 'a.ts' }]
          }
        : null
    )
    const host = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-1' })
    await settle()

    expect(workspacePanelStoreMock.readConversationTabs).toHaveBeenCalledWith('conv-1')
    expect(apiMocks.readWorkspaceFile).toHaveBeenCalledWith('/workspace', 'a.ts', 'conv-1')
    expect(host.querySelector('.workspace-preview-tab.is-active')?.textContent).toContain('a.ts')
  })

  it('persists tabs for the previous conversation when switching away', async () => {
    apiMocks.readWorkspaceFile.mockResolvedValue({
      path: 'README.md',
      content: '# Hello',
      sizeBytes: 7,
      truncated: false,
      binary: false
    })
    const host = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-1' })
    await settle()
    const readmeRow = [...host.querySelectorAll<HTMLElement>('[role="button"], button')]
      .find(element => element.textContent?.includes('README.md'))
    readmeRow?.click()
    await settle()

    workspacePanelStoreMock.saveConversationTabs.mockClear()
    chatState.current = { id: 'conv-2', messages: [] }
    // Re-mount with the new conversation id (props are reactive in app; here simulate switch).
    const host2 = mountPanel({ workspaceRoot: '/workspace', conversationId: 'conv-2' })
    await settle()
    expect(host2.querySelector('.workspace-preview-tab')).toBeNull()
  })
})

describe('WorkspacePanel shortcuts', () => {
  function press(init: KeyboardEventInit) {
    // Dispatch on document so both the document-level (Esc) and window-capture listeners see it.
    document.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }))
  }

  it('handles ⌘⇧B toggle, ⌘P launcher, ⌘E changes and ⌘J terminal', async () => {
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [{ path: 'a.ts', status: '.M', staged: false }]
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    press({ key: 'b', metaKey: true, shiftKey: true })
    expect(workspacePanelStoreMock.toggleOpen).toHaveBeenCalledTimes(1)

    press({ key: 'p', metaKey: true })
    await settle()
    expect(host.querySelector('.workspace-launcher')).toBeTruthy()
    press({ key: 'Escape' })
    await settle()
    expect(host.querySelector('.workspace-launcher')).toBeNull()

    press({ key: 'e', metaKey: true })
    await settle()
    expect(host.querySelector('.workspace-view-tab.is-active')?.textContent)
      .toContain(t('workspace.changesTab'))

    press({ key: 'j', metaKey: true })
    await settle()
    // Terminal view is active (TerminalPanel is async; its rail icon appears once a session exists).
    const filesPane = host.querySelector<HTMLElement>('.workspace-scroll-area[tabindex="-1"]')
    expect(filesPane?.style.display).toBe('none')
  })

  it('closes the active doc tab with ⌘W', async () => {
    apiMocks.readWorkspaceFile.mockResolvedValue({
      path: 'README.md',
      content: '# Hello',
      sizeBytes: 7,
      truncated: false,
      binary: false
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()
    const readmeRow = [...host.querySelectorAll<HTMLElement>('[role="button"], button')]
      .find(element => element.textContent?.includes('README.md'))
    readmeRow?.click()
    await settle()
    expect(host.querySelectorAll('.workspace-preview-tab')).toHaveLength(1)

    press({ key: 'w', metaKey: true })
    await settle()
    expect(host.querySelectorAll('.workspace-preview-tab')).toHaveLength(0)
  })
})
