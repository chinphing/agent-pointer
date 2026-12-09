// @vitest-environment happy-dom
//
// Multi-question `ask_user` card: the runtime only gets the questions the user
// actually answered (`M1=值` entries), because partial submits are the norm on a
// 5-item confirmation card. Pinning that contract here, plus the prefill and the
// non-blocking fallback to a user message.
import { createApp, nextTick, reactive } from 'vue'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { ToolCall } from '../../types/chat'
import { i18n } from '../../i18n'
import { parseAskUserArgs, parseAskUserAnswers } from '../../lib/askUser'
import AskUserQuestions from './AskUserQuestions.vue'

const hoisted = vi.hoisted(() => ({
  submit: vi.fn(async (_id: string, _entries: string[]) => {}),
  sendUserMessage: vi.fn(async (_text: string) => {})
}))

vi.mock('../../lib/api', () => ({
  submitAskUser: (id: string, entries: string[]) => hoisted.submit(id, entries)
}))

vi.mock('../../stores/chat', () => ({
  useChatStore: () => ({ sendUserMessage: hoisted.sendUserMessage })
}))

const QUESTIONS = {
  timeout_secs: 0,
  questions: [
    {
      id: 'M1',
      title: '经费项目',
      kind: 'enum',
      options: [{ label: '科研启动' }, { label: '论文版面' }]
    },
    { id: 'M2', title: '每日标准', kind: 'number', unit: '元/天', default: '100' },
    { id: 'M3', title: '补贴申请', kind: 'boolean' }
  ]
}

function toolCall(overrides: Partial<ToolCall> = {}): ToolCall {
  return {
    id: 'tc-1',
    name: 'ask_user',
    arguments: JSON.stringify(QUESTIONS),
    status: 'success',
    result: undefined,
    ...overrides
  } as ToolCall
}

const mountedApps: Array<ReturnType<typeof createApp>> = []

function mount(call: ToolCall) {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(AskUserQuestions, { toolCall: reactive(call) })
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

async function flush() {
  for (let i = 0; i < 4; i += 1) await nextTick()
}

function buttonByText(host: HTMLElement, text: string): HTMLButtonElement {
  const match = Array.from(host.querySelectorAll('button')).find(
    node => node.textContent?.trim() === text
  )
  if (!match) throw new Error(`button not found: ${text}`)
  return match as HTMLButtonElement
}

afterEach(() => {
  for (const app of mountedApps.splice(0)) app.unmount()
  document.body.innerHTML = ''
  hoisted.submit.mockClear()
  hoisted.sendUserMessage.mockClear()
})

describe('ask_user multi-question card', () => {
  it('parses questions and folds the legacy shape into one question', () => {
    const args = parseAskUserArgs(JSON.stringify(QUESTIONS))
    expect(args?.questions.map(q => q.id)).toEqual(['M1', 'M2', 'M3'])
    expect(args?.questions[1]?.unit).toBe('元/天')
    expect(args?.title).toBeUndefined()

    const legacy = parseAskUserArgs(
      JSON.stringify({ question: '选？', options: [{ label: 'A' }, { label: 'B' }] })
    )
    expect(legacy?.questions).toHaveLength(1)
    expect(legacy?.questions[0]?.id).toBe('Q1')
    expect(legacy?.questions[0]?.options).toHaveLength(2)
  })

  it('prefills defaults and submits only answered questions', async () => {
    const host = mount(toolCall())
    await flush()

    const numberInput = host.querySelector('input[type="number"]') as HTMLInputElement
    expect(numberInput.value).toBe('100')

    buttonByText(host, '科研启动').click()
    await flush()
    buttonByText(host, '提交').click()
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[1]).toEqual(['M1=科研启动', 'M2=100'])
  })

  it('falls back to a user message when no waiter is registered', async () => {
    hoisted.submit.mockRejectedValueOnce(new Error('未找到待选择的 ask_user 请求'))
    const host = mount(toolCall())
    await flush()

    buttonByText(host, '科研启动').click()
    await flush()
    buttonByText(host, '提交').click()
    await flush()

    expect(hoisted.sendUserMessage).toHaveBeenCalledTimes(1)
    const sent = hoisted.sendUserMessage.mock.calls[0]?.[0] ?? ''
    expect(sent).toContain('经费项目：科研启动')
    expect(sent).toContain('每日标准：100')
  })

  it('renders markdown in a question description', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'M1',
              title: '审批路径',
              description: '根据**金额**自动推荐，可改。',
              kind: 'enum',
              options: [{ label: 'A' }, { label: 'B' }]
            },
            {
              id: 'M2',
              title: '补充说明',
              description: '注意：\n- 小于 2000 走默认\n- 超 2000 需 `院长` 审批',
              kind: 'string'
            }
          ]
        })
      } as Partial<ToolCall>)
    )
    await flush()

    // A long note drops below the header; a short one stays inline — both render markdown.
    expect(host.innerHTML).toContain('<strong>金额</strong>')
    expect(host.innerHTML).toContain('<li>小于 2000 走默认</li>')
    expect(host.innerHTML).toContain('<code>院长</code>')
    expect(host.innerHTML).not.toContain('**金额**')
  })

  it('reads completed answers back from the tool result', () => {
    expect(
      parseAskUserAnswers(JSON.stringify({ answers: { M1: { label: '科研启动', value: 'BZ001' } } }))
    ).toEqual({ M1: { label: '科研启动', value: 'BZ001' } })
  })
})
