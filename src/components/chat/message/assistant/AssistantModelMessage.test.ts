// @vitest-environment happy-dom

import { createApp, h, nextTick, reactive, type App } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ChatMessage, ToolCall } from '../../../../types/chat'
import type { ResolvedAgentUi } from '../../../../lib/agentUi'
import { i18n } from '../../../../i18n'
import { applyUiLocale } from '../../../../lib/uiLocale'
import AssistantModelMessage from './AssistantModelMessage.vue'

const hoisted = vi.hoisted(() => {
  const messageUi = {
    showInComposer: false,
    showSidecarToolCalls: false,
    showNonSidecarToolCalls: true,
    showReasoning: false,
    showSubAgentTrace: true,
    showToolCalls: true,
    showToolCallResults: true,
    hideToolNames: [],
    showWorkspacePicker: false,
    showComputerMonitorPicker: false,
    showTaskBoardPanel: false,
    userSelectable: false,
    composerLabel: 'coder',
    avatar: ''
  } as ResolvedAgentUi
  return {
    messageUi,
    chat: null as unknown as {
      generating: boolean
      activeGeneratingMessageId: string | null
      taskBoards: unknown[]
      currentId: string | null
      current: { id: string; messages: ChatMessage[] } | null
      ensureScopedMessagesForTrace: () => Promise<void>
      ensureMessageAside: () => Promise<void>
      childBoardBindingForTrace: () => null
    }
  }
})

vi.mock('../../../../stores/chat', async () => {
  const { reactive, ref } = await import('vue')
  hoisted.chat = reactive({
    generating: ref(true),
    activeGeneratingMessageId: ref('host-1'),
    taskBoards: ref([]),
    currentId: 'c1',
    current: { id: 'c1', messages: [] },
    ensureScopedMessagesForTrace: async () => {},
    ensureMessageAside: async () => {},
    childBoardBindingForTrace: () => null
  }) as unknown as typeof hoisted.chat
  return { useChatStore: () => hoisted.chat }
})

vi.mock('../../../../stores/settings', () => ({
  useSettingsStore: () => ({
    settings: {
      debugMenusEnabled: false,
      rawContentViewEnabled: false,
      agentUiOverrides: {}
    }
  })
}))

vi.mock('../../../../stores/platformAuth', () => ({
  usePlatformAuthStore: () => ({ isStandalone: true })
}))

vi.mock('../../../../composables/useAgentUi', async () => {
  const { ref } = await import('vue')
  return {
    useAgentsCatalog: () => ref([]),
    uiForMessageAgent: () => hoisted.messageUi
  }
})

const mountedApps: App[] = []

function flush(): Promise<void> {
  return nextTick().then(() => nextTick())
}

function thinkingDots(root: HTMLElement): number {
  const match = root.textContent?.match(/思考中(\.+)/)
  return match ? match[1]!.length : 0
}

function mountToolRun(host: ChatMessage, toolCalls: ToolCall[]): HTMLElement {
  const root = document.createElement('div')
  document.body.append(root)
  const app = createApp({
    render: () =>
      h(AssistantModelMessage, {
        message: host,
        toolRunToolCalls: toolCalls
      })
  })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(root)
  return root
}

beforeEach(() => {
  applyUiLocale('zh-CN')
})

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
})

describe('AssistantModelMessage tool_run', () => {
  it('keeps thinking dots reactive when the live host message streams thoughts', async () => {
    const host = reactive<ChatMessage>({
      id: 'host-1',
      role: 'assistant',
      content: '',
      status: 'streaming',
      contentStreaming: true,
      thoughts: 'a'.repeat(100),
      createdAt: 1
    })
    const toolCalls: ToolCall[] = [
      { id: 't1', name: 'read_file', arguments: '{}', status: 'success' }
    ]
    const root = mountToolRun(host, toolCalls)
    await flush()

    expect(root.querySelector('.tool-call-group')).not.toBeNull()
    expect(root.textContent).toContain('操作 1 次')
    expect(thinkingDots(root)).toBe(1)

    host.thoughts = 'a'.repeat(250)
    await flush()

    expect(thinkingDots(root)).toBe(3)
  })
})
