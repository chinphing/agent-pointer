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
  readWorkspaceFile: vi.fn()
}))
const chatState = vi.hoisted(() => {
  const { reactive } = require('vue') as typeof import('vue')
  return reactive({
    generating: false,
    current: null as { id: string; messages: unknown[] } | null
  })
})

vi.mock('../../lib/runtime', () => ({ isTauriRuntime: () => false }))
vi.mock('../../lib/api', () => ({
  deleteWorkspacePath: vi.fn(async () => undefined),
  getWorkspaceGitDiff: vi.fn(async () => ({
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
  revealInFinder: vi.fn()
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
