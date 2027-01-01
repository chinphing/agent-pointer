// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick, ref } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../i18n'
import { applyUiLocale } from '../lib/uiLocale'
import { useMarkdownWorkspaceLinks } from './useMarkdownWorkspaceLinks'

const chatState = vi.hoisted(() => ({
  current: null as { id: string; workspaceRoot?: string } | null
}))

const workspacePanelMock = vi.hoisted(() => ({
  openWorkspaceFile: vi.fn()
}))

const canOpenSettings = vi.hoisted(() => ({ value: true }))

vi.mock('../stores/chat', () => ({ useChatStore: () => chatState }))
vi.mock('../stores/workspacePanel', () => ({ useWorkspacePanelStore: () => workspacePanelMock }))
vi.mock('./useAppAdmin', () => ({ useCanOpenSettings: () => canOpenSettings }))

const mountedApps: Array<ReturnType<typeof createApp>> = []

const Host = defineComponent({
  setup() {
    const root = ref<HTMLElement | null>(null)
    useMarkdownWorkspaceLinks(root, () => 'v1')
    return () =>
      h('div', { ref: root }, [
        h('a', { href: 'pointer-file://src/main.ts' }, 'src/main.ts'),
        h('a', { href: 'pointer-file://src/main.ts#L42-L50' }, 'src/main.ts:42'),
        h('a', { href: 'https://example.com/docs' }, 'docs')
      ])
  }
})

beforeEach(() => {
  applyUiLocale('zh-CN')
  chatState.current = { id: 'conv-1', workspaceRoot: '/tmp/project' }
  canOpenSettings.value = true
  workspacePanelMock.openWorkspaceFile.mockClear()
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

async function mountHost(): Promise<HTMLElement> {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(Host)
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  await nextTick()
  return host
}

function anchors(host: HTMLElement): HTMLAnchorElement[] {
  return Array.from(host.querySelectorAll('a'))
}

describe('useMarkdownWorkspaceLinks', () => {
  it('opens pointer-file links in the workspace panel', async () => {
    const host = await mountHost()
    anchors(host)[0]!.click()
    expect(workspacePanelMock.openWorkspaceFile).toHaveBeenCalledWith({
      conversationId: 'conv-1',
      path: 'src/main.ts'
    })
  })

  it('passes line anchors on pointer-file links to the workspace panel', async () => {
    const host = await mountHost()
    anchors(host)[1]!.click()
    expect(workspacePanelMock.openWorkspaceFile).toHaveBeenCalledWith({
      conversationId: 'conv-1',
      path: 'src/main.ts',
      line: 42,
      endLine: 50
    })
  })

  it('leaves external links to the external-link handler', async () => {
    const host = await mountHost()
    anchors(host)[2]!.click()
    expect(workspacePanelMock.openWorkspaceFile).not.toHaveBeenCalled()
  })

  it('skips opening when the workspace panel is not available', async () => {
    canOpenSettings.value = false
    const host = await mountHost()
    anchors(host)[0]!.click()
    expect(workspacePanelMock.openWorkspaceFile).not.toHaveBeenCalled()
  })

  it('skips opening when the conversation has no workspace root', async () => {
    chatState.current = { id: 'conv-1' }
    const host = await mountHost()
    anchors(host)[0]!.click()
    expect(workspacePanelMock.openWorkspaceFile).not.toHaveBeenCalled()
  })
})
