// @vitest-environment happy-dom

import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { createApp, nextTick, type App } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'
import { applyUiLocale } from '../../lib/uiLocale'

const chatMock = vi.hoisted(() => ({
  current: null as null | {
    id: string
    workspaceRoot: string
    projectId?: string
    pendingProjectId?: string
    messages: unknown[]
  },
  projects: [] as Array<{ id: string; name: string; workspaceRoot: string; isDefault?: boolean; isArchived?: boolean }>,
  projectById: (_id?: string) => undefined,
  worktreeInfoForConversation: (_id?: string) => null,
  refreshWorktreeInfo: vi.fn(async () => undefined),
  startWorktreeConversation: vi.fn(async () => undefined),
  showUiToast: vi.fn(),
  setConversationProject: vi.fn(() => true),
  refreshProjects: vi.fn(async () => undefined),
  setConversationAgent: vi.fn(),
  setConversationWorkspace: vi.fn(),
  newConversation: vi.fn(() => ({ id: 'c-new', workspaceRoot: '', messages: [] })),
  creatingProject: false,
  worktreeCreating: false
}))

vi.mock('../../stores/chat', () => ({ useChatStore: () => chatMock }))
vi.mock('../../lib/webBranding', () => ({ resolveBrandName: () => 'Pointer' }))
vi.mock('../../lib/api', () => ({
  createProject: vi.fn(),
  getConversationSummons: vi.fn(),
  setConversationSummons: vi.fn()
}))
vi.mock('../layout/WindowDragRegion.vue', () => ({
  default: { name: 'WindowDragRegion', template: '<div class="drag-region"><slot /></div>' }
}))
vi.mock('../skills/SkillDirectoryPicker.vue', () => ({
  default: { name: 'SkillDirectoryPicker', template: '<div />' }
}))
vi.mock('../workspace/WorkspaceChooserDialog.vue', () => ({
  default: { name: 'WorkspaceChooserDialog', template: '<div />' }
}))

import ChatTopBar from './ChatTopBar.vue'
import { useWorkspacePanelStore } from '../../stores/workspacePanel'

const mountedApps: App[] = []

function mountTopBar(props: Record<string, unknown> = {}): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(ChatTopBar, props)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

const settle = async () => {
  await Promise.resolve()
  await nextTick()
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  chatMock.current = { id: 'c1', workspaceRoot: '/ws', messages: [] }
  chatMock.projects = []
  vi.clearAllMocks()
  setActivePinia(createPinia())
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('ChatTopBar branch chip', () => {
  it('shows the branch chip from the shared workspacePanel store', async () => {
    useWorkspacePanelStore().setGitBranch('/ws', 'c1', 'main')
    const host = mountTopBar()
    await settle()
    const chip = host.querySelector<HTMLElement>('.chat-topbar-branch-chip')
    expect(chip).toBeTruthy()
    expect(chip!.textContent?.trim()).toBe('main')
    expect(chip!.getAttribute('title')).toBe('当前分支：main')
  })

  it('hides the branch chip when the workspace has no branch', async () => {
    const host = mountTopBar()
    await settle()
    expect(host.querySelector('.chat-topbar-branch-chip')).toBeNull()
  })

  it('ignores branches cached for another workspace / conversation', async () => {
    useWorkspacePanelStore().setGitBranch('/other', 'c1', 'feature/x')
    useWorkspacePanelStore().setGitBranch('/ws', 'c2', 'dev')
    const host = mountTopBar()
    await settle()
    expect(host.querySelector('.chat-topbar-branch-chip')).toBeNull()
  })

  it('reacts when the branch is updated or cleared', async () => {
    const store = useWorkspacePanelStore()
    const host = mountTopBar()
    await settle()
    store.setGitBranch('/ws', 'c1', 'release/1.0')
    await settle()
    expect(host.querySelector('.chat-topbar-branch-chip')?.textContent?.trim()).toBe('release/1.0')
    store.setGitBranch('/ws', 'c1', '')
    await settle()
    expect(host.querySelector('.chat-topbar-branch-chip')).toBeNull()
  })
})

describe('workspacePanel store git branch cache', () => {
  it('keeps branches scoped per workspace + conversation', () => {
    setActivePinia(createPinia())
    const store = useWorkspacePanelStore()
    store.setGitBranch('/ws', 'c1', ' main ')
    store.setGitBranch('/ws', 'c2', 'dev')
    expect(store.gitBranchFor('/ws', 'c1')).toBe('main')
    expect(store.gitBranchFor('/ws', 'c2')).toBe('dev')
    expect(store.gitBranchFor('/ws', 'c3')).toBe('')
    expect(store.gitBranchFor('', 'c1')).toBe('')
    store.setGitBranch('/ws', 'c1', '')
    expect(store.gitBranchFor('/ws', 'c1')).toBe('')
    expect(store.gitBranchFor('/ws', 'c2')).toBe('dev')
  })
})

describe('ChatTopBar skill directory select', () => {
  it('clears the conversation expert summon after switching to coder', () => {
    const src = readFileSync(resolve(process.cwd(), 'src/components/chat/ChatTopBar.vue'), 'utf8')
    const start = src.indexOf('async function onSkillDirectorySelect')
    const end = src.indexOf('const workspaceChooserOpen', start)
    const body = src.slice(start, end)
    const switchAt = body.indexOf("chat.setConversationAgent('coder')")
    const clearAt = body.indexOf('await clearConversationSummonExpert(chat.current?.id)')
    expect(body).toContain('if (ok && !projectLocked.value) {')
    expect(switchAt).toBeGreaterThan(-1)
    expect(clearAt).toBeGreaterThan(switchAt)
  })
})
