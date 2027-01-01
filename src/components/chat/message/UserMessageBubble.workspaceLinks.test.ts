// @vitest-environment happy-dom

import { createApp, nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../../i18n'
import { applyUiLocale } from '../../../lib/uiLocale'
import type { ChatMessage } from '../../../types/chat'
import UserMessageBubble from './UserMessageBubble.vue'

const hoisted = vi.hoisted(() => ({
  chatState: {
    current: { id: 'c1', workspaceRoot: '/tmp/project' } as {
      id: string
      workspaceRoot?: string
    } | null,
    currentId: 'c1' as string | null,
    showUiToast: vi.fn()
  },
  workspacePanelMock: { openWorkspaceFile: vi.fn() }
}))

vi.mock('../../../stores/chat', () => ({
  useChatStore: () => hoisted.chatState
}))

vi.mock('../../../stores/workspacePanel', () => ({
  useWorkspacePanelStore: () => hoisted.workspacePanelMock
}))

vi.mock('../../../composables/useAppAdmin', () => ({
  useCanOpenSettings: () => ({ value: true })
}))

vi.mock('../../../stores/skills', () => ({
  useSkillsStore: () => ({ skills: [], available: [] })
}))

vi.mock('../../../stores/messageMilestones', () => ({
  useMessageMilestoneStore: () => ({
    isMilestone: () => false,
    isPending: () => false,
    setMilestone: vi.fn(async () => {})
  })
}))

vi.mock('../../../lib/runtime', () => ({ isTauriRuntime: () => true }))

vi.mock('../../../lib/tauri', () => ({
  getChatMediaLocalPath: vi.fn(async () => {
    throw new Error('no local file in test')
  })
}))

vi.mock('../../../lib/clipboardText', () => ({
  writeClipboardText: vi.fn(async () => true)
}))

vi.mock('../../../lib/api', () => ({
  previewChatMedia: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  previewMediaRef: vi.fn(async () => {
    throw new Error('no preview in test')
  }),
  revealInFinder: vi.fn(async () => {}),
  openPathWithDefaultApp: vi.fn(async () => {}),
  openChatMedia: vi.fn(async () => {}),
  downloadChatMedia: vi.fn(async () => {}),
  downloadChatMediaRef: vi.fn(async () => {})
}))

const mountedApps: Array<ReturnType<typeof createApp>> = []

function mountUserBubble(message: ChatMessage): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(UserMessageBubble, { message })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

async function flush() {
  for (let i = 0; i < 4; i += 1) await nextTick()
}

beforeEach(() => {
  applyUiLocale('zh-CN')
  hoisted.chatState.current = { id: 'c1', workspaceRoot: '/tmp/project' }
  hoisted.chatState.currentId = 'c1'
  hoisted.workspacePanelMock.openWorkspaceFile.mockClear()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

describe('UserMessageBubble workspace links', () => {
  it('opens pointer-file links in the workspace panel', async () => {
    const host = mountUserBubble({
      id: 'u1',
      role: 'user',
      content: '[src/main.ts](pointer-file://src/main.ts#L42-L50)',
      status: 'done',
      createdAt: 1
    })
    await flush()

    const anchor = host.querySelector<HTMLAnchorElement>('a[href^="pointer-file://"]')
    expect(anchor).not.toBeNull()
    anchor!.click()

    expect(hoisted.workspacePanelMock.openWorkspaceFile).toHaveBeenCalledWith({
      conversationId: 'c1',
      path: 'src/main.ts',
      line: 42,
      endLine: 50
    })
  })
})
