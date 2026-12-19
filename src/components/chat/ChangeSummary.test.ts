// @vitest-environment happy-dom

import { createApp, h, nextTick, type App } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'
import ChangeSummary from './ChangeSummary.vue'
import type { FileChangeSummary } from '../../lib/toolCallDisplay'

const hoisted = vi.hoisted(() => ({
  openTurnChanges: vi.fn(),
  openTurnDiff: vi.fn(),
  canOpenWorkspace: { value: true },
  chat: null as unknown as {
    current: {
      id: string
      workspaceRoot: string
      messages: unknown[]
    } | null
  }
}))

vi.mock('../../stores/chat', () => ({
  useChatStore: () => hoisted.chat
}))

vi.mock('../../stores/workspacePanel', () => ({
  useWorkspacePanelStore: () => ({
    openTurnChanges: hoisted.openTurnChanges,
    openTurnDiff: hoisted.openTurnDiff
  })
}))

vi.mock('../../composables/useAppAdmin', () => ({
  useCanOpenSettings: () => hoisted.canOpenWorkspace
}))

const files: FileChangeSummary[] = [
  { path: '/workspace/src/a.ts', relPath: 'src/a.ts', fileName: 'a.ts', kind: 'edit', adds: 1, dels: 0, diffs: [] },
  { path: '/workspace/src/b.ts', relPath: 'src/b.ts', fileName: 'b.ts', kind: 'edit', adds: 0, dels: 2, diffs: [] }
]

function turnMessages(turnIds: string[]): unknown[] {
  const out: unknown[] = []
  for (const id of turnIds) {
    out.push({ id, role: 'user', content: '改一下' })
    out.push({
      id: `${id}-assistant`,
      role: 'assistant',
      content: '',
      toolCalls: [{
        id: `${id}-tool`,
        name: 'file_edit',
        status: 'success',
        arguments: '{"path":"/workspace/src/a.ts"}',
        result: '{"success":true,"path":"/workspace/src/a.ts"}'
      }]
    })
  }
  return out
}

const mountedApps: App[] = []

function mount(props: { turnId: string; files: FileChangeSummary[]; expanded: boolean }): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp({ render: () => h(ChangeSummary, { ...props, onToggle: () => {} }) })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

beforeEach(() => {
  hoisted.openTurnChanges.mockClear()
  hoisted.openTurnDiff.mockClear()
  hoisted.canOpenWorkspace.value = true
  hoisted.chat = {
    current: {
      id: 'conv-1',
      workspaceRoot: '/workspace',
      messages: turnMessages(['turn-1', 'turn-2'])
    }
  }
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('ChangeSummary', () => {
  it('最后一条轮次的摘要头上有「查看本轮完整改动」图标入口，点击打开变更视图本轮段', async () => {
    const host = mount({ turnId: 'turn-2', files, expanded: true })
    const entry = host.querySelector<HTMLButtonElement>('.change-summary-open-turn')
    expect(entry?.getAttribute('aria-label')).toBe('查看本轮完整改动')
    expect(entry?.getAttribute('title')).toBe('查看本轮完整改动')

    entry!.click()
    await nextTick()

    expect(hoisted.openTurnChanges).toHaveBeenCalledWith({ conversationId: 'conv-1' })
    expect(hoisted.openTurnDiff).not.toHaveBeenCalled()
  })

  it('旧轮次的摘要不给入口，仍可点单个文件看该轮 diff', async () => {
    const host = mount({ turnId: 'turn-1', files, expanded: true })
    expect(host.querySelector('.change-summary-open-turn')).toBeNull()

    host.querySelector<HTMLButtonElement>('.change-summary-file')!.click()
    await nextTick()

    expect(hoisted.openTurnDiff).toHaveBeenCalledWith({
      conversationId: 'conv-1',
      turnId: 'turn-1',
      path: '/workspace/src/a.ts'
    })
  })
})
