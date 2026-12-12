// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n, t } from '../../i18n'
import { applyUiLocale } from '../../lib/uiLocale'

import type { GitChange } from '../../lib/api'

const apiMocks = vi.hoisted(() => ({
  getWorkspaceGitStatus: vi.fn(async (): Promise<{ changes: GitChange[] }> => ({ changes: [] })),
  listWorkspaceDirectory: vi.fn(async () => [
    { name: 'README.md', path: 'README.md', kind: 'file', sizeBytes: 64 }
  ]),
  readWorkspaceFile: vi.fn(),
  revealInFinder: vi.fn(async () => undefined)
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
  deleteWorkspacePath: vi.fn(async () => undefined),  getWorkspaceGitDiff: vi.fn(async () => ({
    path: '',
    mode: 'unstaged',
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  })),
  getWorkspaceGitStatus: apiMocks.getWorkspaceGitStatus,
  getTurnFileDiff: vi.fn(async () => ({
    path: '',
    baselineMissing: false,
    created: false,
    diffLines: [],
    diffStats: { adds: 0, dels: 0 }
  })),
  listWorkspaceDirectory: apiMocks.listWorkspaceDirectory,
  openPathWithDefaultApp: vi.fn(),
  readWorkspaceFile: apiMocks.readWorkspaceFile,
  revealInFinder: apiMocks.revealInFinder,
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

vi.mock('../../stores/workspacePanel', () => ({
  useWorkspacePanelStore: () => ({
    pendingTurnDiff: null,
    consumePendingTurnDiff: () => null
  })
}))

vi.mock('../../stores/console', () => ({
  useConsoleStore: () => ({
    tabs: []
  })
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
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  vi.clearAllMocks()
  resetTestState()
})

describe('WorkspacePanel refresh behavior', () => {
  it('force-refreshes Git status when entering Changes, not when already there', async () => {
    apiMocks.getWorkspaceGitStatus.mockResolvedValue({
      changes: [{ path: 'a.ts', status: 'modified', staged: false }]
    })
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const changesTab = [...host.querySelectorAll<HTMLButtonElement>('.workspace-tab-icon')]
      .find(tab => tab.getAttribute('aria-label') === t('workspace.changesTab'))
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
    // Already on Changes — clicking again should not re-fetch.
    changesTab!.click()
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

describe('WorkspacePanel terminal tab', () => {
  it('places the Terminal tab before Files and Changes', async () => {
    const host = mountPanel({ workspaceRoot: '/workspace' })
    await settle()

    const tabs = [...host.querySelectorAll<HTMLButtonElement>('.workspace-tab-icon')]
    expect(tabs.slice(0, 3).map(tab => tab.getAttribute('aria-label'))).toEqual([
      t('workspace.filesTab'),
      t('workspace.changesTab'),
      t('workspace.debugTerminal')
    ])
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

    // 端点有了才出现接管页标签
    const desktopTab = [...host.querySelectorAll<HTMLButtonElement>('.workspace-tab-icon')]
      .find(tab => tab.getAttribute('aria-label') === t('workspace.desktopTab'))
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
