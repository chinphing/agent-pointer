// @vitest-environment happy-dom
//
// Multi-question `ask_user` card: the runtime only gets the questions the user
// actually answered (`M1=值` entries), because partial submits are the norm on a
// 5-item confirmation card. Pinning that contract here, plus the prefill and the
// non-blocking fallback to a user message.
import { createApp, nextTick, reactive } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { ToolCall } from '../../types/chat'
import { i18n } from '../../i18n'
import { parseAskUserArgs, parseAskUserAnswers } from '../../lib/askUser'
import AskUserQuestions from './AskUserQuestions.vue'

const hoisted = vi.hoisted(() => ({
  submit: vi.fn(
    async (_conversationId: string, _id: string, _entries: string[], _files?: unknown[]) => {}
  ),
  sendUserMessage: vi.fn(async (_text: string) => {}),
  attachSeq: 0
}))

vi.mock('../../lib/api', () => ({
  submitAskUser: (conversationId: string, id: string, entries: string[], files?: unknown[]) =>
    hoisted.submit(conversationId, id, entries, files),
  // 每次上传给一个不同的路径，多个文件才不会共用同一个 key。
  saveChatAttachment: async () => `data:attachments/conv-1/att-${++hoisted.attachSeq}.pdf`
}))

vi.mock('../../stores/chat', () => ({
  useChatStore: () => ({
    sendUserMessage: hoisted.sendUserMessage,
    current: { id: 'conv-1' },
    newConversation: () => {}
  })
}))

// Uploads need a platform session and a runtime; the card only cares that both
// answer, so the browser path is used and the desktop bits stay out of the way.
vi.mock('../../stores/platformAuth', () => ({
  usePlatformAuthStore: () => ({ requireSession: async () => {} })
}))
vi.mock('../../lib/runtime', () => ({ isTauriRuntime: () => false }))
vi.mock('../../lib/tauri', () => ({ getLocalFileSize: async () => 0 }))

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

/**
 * happy-dom does not lay out, so `clientWidth` is always 0 and the card falls
 * back to the constant budget. Capture the observer callback so a test can hand
 * it a real width and prove the measurement path actually re-decides.
 */
function stubResizeObserver() {
  const original = globalThis.ResizeObserver
  // 组件会挂两个 observer（卡片宽度、intro 高度），回调都收着，`emit` 一起触发。
  const callbacks: ResizeObserverCallback[] = []
  class Stub {
    constructor(cb: ResizeObserverCallback) {
      callbacks.push(cb)
    }
    observe() {}
    unobserve() {}
    disconnect() {
      callbacks.length = 0
    }
  }
  globalThis.ResizeObserver = Stub as unknown as typeof ResizeObserver
  return {
    emit(width: number) {
      for (const cb of [...callbacks]) {
        cb([{ contentRect: { width } } as ResizeObserverEntry], {} as ResizeObserver)
      }
    },
    restore() {
      globalThis.ResizeObserver = original
    }
  }
}

/** The compact branch is the only one that constrains itself to 52% of the row. */
function isCompact(host: HTMLElement): boolean {
  return host.innerHTML.includes('max-w-[52%]')
}

function buttonByText(host: HTMLElement, text: string): HTMLButtonElement {
  const match = Array.from(host.querySelectorAll('button')).find(
    node => node.textContent?.trim() === text
  )
  if (!match) throw new Error(`button not found: ${text}`)
  return match as HTMLButtonElement
}

beforeEach(() => {
  hoisted.attachSeq = 0
})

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

  it('shows a tool-supplied placeholder on the free-form input', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            { id: 'Q1', title: '经费项目编号', kind: 'string', placeholder: '如：BZ2026001' }
          ]
        })
      })
    )
    await flush()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    expect(input.placeholder).toBe('如：BZ2026001')
  })

  it('draws the card from resolvedArguments when the call only carried a file', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({ file: '/tmp/pending.json' }),
        resolvedArguments: JSON.stringify(QUESTIONS)
      })
    )
    await flush()

    expect(host.textContent).toContain('经费项目')
    expect(host.textContent).toContain('每日标准')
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
    // 提交必须带上卡片所属会话：后端按「会话作用域 → 工具调用 id」存 waiter，
    // 少这个参数就找不到自己那条，别的会话取消时也护不住。
    expect(hoisted.submit.mock.calls[0]?.[0]).toBe('conv-1')
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['M1=科研启动', 'M2=100'])
  })

  it('prefills from an option index and from a boolean', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'M1',
              title: '开票类型',
              kind: 'enum',
              allow_other: false,
              options: [{ label: '专票' }, { label: '普票' }],
              default: 2
            },
            { id: 'M2', title: '确认', kind: 'boolean', default: true }
          ]
        })
      } as Partial<ToolCall>)
    )
    await flush()

    const picked = Array.from(host.querySelectorAll('button'))
      .filter(node => node.className.includes('bg-accent/10'))
      .map(node => node.textContent?.trim())
    expect(picked).toEqual(['普票', '是'])
  })

  it('localizes the boolean labels but keeps the machine value', async () => {
    i18n.global.locale.value = 'en'
    try {
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [{ id: 'M1', title: 'Confirm', kind: 'boolean', default: true }]
          })
        } as Partial<ToolCall>)
      )
      await flush()

      // The prefill is the machine value `是`; only the label follows the UI language.
      const yes = buttonByText(host, 'Yes')
      expect(yes.className).toContain('bg-accent/10')
      expect(buttonByText(host, 'No')).toBeTruthy()

      yes.click()
      await flush()
      expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['M1=是'])
    } finally {
      i18n.global.locale.value = 'zh-CN'
    }
  })

  it('confirms a prefilled lone single-select on a second click', async () => {
    // Without this the prefill would be unsubmittable: a lone single-select
    // hides the submit button, and clicking the picked row used to clear it.
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'M1',
              title: '补贴申请',
              kind: 'enum',
              options: [{ label: '申请' }, { label: '不申请' }],
              default: 1
            }
          ]
        })
      } as Partial<ToolCall>)
    )
    await flush()

    buttonByText(host, '申请').click()
    await flush()
    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['M1=申请'])
  })

  it('opens detail in a modal instead of expanding the row', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'M1',
              title: '补贴申请',
              kind: 'enum',
              options: [{ label: '申请' }, { label: '不申请' }],
              detail: '**医保内**自付部分不在本单报销范围内。'
            }
          ]
        })
      } as Partial<ToolCall>)
    )
    await flush()

    const modalBody = () => document.body.querySelector('.ask-detail-modal')
    expect(modalBody()).toBeNull()
    const toggle = buttonByText(host, '详情')
    // Text-only, and it stays on the title line instead of wrapping.
    expect(toggle.querySelector('svg')).toBeNull()
    expect(toggle.closest('.flex-wrap')).toBeNull()
    toggle.click()
    await flush()

    // Teleported to body: the row itself never grows a detail block.
    expect(host.querySelector('.ask-card-detail')).toBeNull()
    const dialog = document.body.querySelector('[role="dialog"]')
    expect(dialog?.textContent).toContain('补贴申请')
    expect(modalBody()?.textContent).toContain('医保内')

    // Escape closes it.
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    await flush()
    expect(modalBody()).toBeNull()

    // Reopen and close via the backdrop.
    toggle.click()
    await flush()
    ;(document.body.querySelector('[role="dialog"]') as HTMLElement).click()
    await flush()
    expect(modalBody()).toBeNull()
  })

  it('re-decides the row layout from the measured card width', async () => {
    const stub = stubResizeObserver()
    try {
      // Three 5-char options cost ~21.1em: fits the 26em fallback budget, but
      // not the ~18.5em a 440px card actually offers.
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [
              {
                id: 'M1',
                title: '审批路径',
                kind: 'enum',
                allow_other: false,
                options: [{ label: '退回补充材料' }, { label: '转上级审批' }, { label: '直接归档' }]
              }
            ]
          })
        } as Partial<ToolCall>)
      )
      await flush()
      // No measurement yet: the constant budget keeps it compact.
      expect(isCompact(host)).toBe(true)

      stub.emit(440)
      await flush()
      expect(isCompact(host)).toBe(false)

      // Widening the window puts it back on one line.
      stub.emit(672)
      await flush()
      expect(isCompact(host)).toBe(true)
    } finally {
      stub.restore()
    }
  })

  it('stacks a long two-option card with "other" at any realistic width', async () => {
    const stub = stubResizeObserver()
    try {
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [
              {
                id: 'G',
                title: '按上面方案执行？',
                kind: 'enum',
                allow_other: true,
                options: [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }]
              }
            ]
          })
        } as Partial<ToolCall>)
      )
      await flush()

      for (const width of [672, 600, 520, 440]) {
        stub.emit(width)
        await flush()
        // ~30.8em of chips + "other" never fits a 52% column at these widths.
        expect(isCompact(host)).toBe(false)
      }
    } finally {
      stub.restore()
    }
  })

  it('keeps the "other" input in the stacked layout too', async () => {
    // The stacked branch used to render only `options`, so a card that flipped
    // to it silently lost the free-text box that the compact row had.
    const stub = stubResizeObserver()
    try {
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [
              {
                id: 'G',
                title: '按上面方案执行？',
                kind: 'enum',
                allow_other: true,
                options: [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }]
              }
            ]
          })
        } as Partial<ToolCall>)
      )
      await flush()
      stub.emit(672)
      await flush()
      expect(isCompact(host)).toBe(false)
      // Both options render as rows AND the free-text box is still there.
      expect(host.querySelectorAll('button').length).toBeGreaterThanOrEqual(2)
      const input = host.querySelector('input[type="text"]') as HTMLInputElement | null
      expect(input).not.toBeNull()
      expect(input!.disabled).toBe(false)
      // A full-width box swallowed the whole row; "other" is a field, not a form.
      expect(input!.className).not.toContain('flex-1')
      expect(input!.className).toContain('w-48')
    } finally {
      stub.restore()
    }
  })

  it('submits a typed "other" answer from the stacked layout', async () => {
    const stub = stubResizeObserver()
    try {
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [
              {
                id: 'G',
                title: '按上面方案执行？',
                kind: 'enum',
                allow_other: true,
                options: [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }]
              }
            ]
          })
        } as Partial<ToolCall>)
      )
      await flush()
      stub.emit(672)
      await flush()

      const input = host.querySelector('input[type="text"]') as HTMLInputElement
      input.value = '先跑单元测试'
      input.dispatchEvent(new Event('input'))
      await flush()
      buttonByText(host, '提交').click()
      await flush()

      expect(hoisted.submit).toHaveBeenCalledTimes(1)
      expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['G=先跑单元测试'])
    } finally {
      stub.restore()
    }
  })

  it('accepts a typed "other" answer in a lone single-select question', async () => {
    // Picking an option in a lone single-select question submits immediately
    // (pre-existing behaviour), so "other" must be typed before any pick.
    const stub = stubResizeObserver()
    try {
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [
              {
                id: 'G',
                title: '按上面方案执行？',
                kind: 'enum',
                allow_other: true,
                options: [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }]
              }
            ]
          })
        } as Partial<ToolCall>)
      )
      await flush()
      stub.emit(672)
      await flush()

      const input = host.querySelector('input[type="text"]') as HTMLInputElement
      input.value = '改成明天'
      input.dispatchEvent(new Event('input'))
      await flush()

      buttonByText(host, '提交').click()
      await flush()
      expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['G=改成明天'])
    } finally {
      stub.restore()
    }
  })

  it('submits as soon as an option is picked in a lone single-select question', async () => {
    // Locked in so the "other" box above stays reachable: typing must not be
    // the only path that still needs a second click.
    const stub = stubResizeObserver()
    try {
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [
              {
                id: 'G',
                title: '按上面方案执行？',
                kind: 'enum',
                allow_other: true,
                options: [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }]
              }
            ]
          })
        } as Partial<ToolCall>)
      )
      await flush()
      stub.emit(672)
      await flush()

      buttonByText(host, '就这么办，我退出重开').click()
      await flush()
      expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['G=就这么办，我退出重开'])
    } finally {
      stub.restore()
    }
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

  it('ignores per-question description and keeps the card to title + options', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          intro: '根据**金额**自动推荐，可改。',
          questions: [
            {
              id: 'M1',
              title: '审批路径',
              description: '这段应该被忽略',
              kind: 'enum',
              options: [{ label: 'A' }, { label: 'B' }]
            },
            {
              id: 'M2',
              title: '补充说明',
              kind: 'string'
            }
          ]
        })
      } as Partial<ToolCall>)
    )
    await flush()

    // intro 承载说明，照常渲染 markdown。
    expect(host.innerHTML).toContain('<strong>金额</strong>')
    // 问题层的 description 不再是协议的一部分：传了也不渲染。
    expect(host.innerHTML).not.toContain('这段应该被忽略')
    // 卡片里只剩 id + 标题。
    expect(host.innerHTML).toContain('审批路径')
    expect(host.innerHTML).toContain('补充说明')
  })

  it('reads completed answers back from the tool result', () => {
    expect(
      parseAskUserAnswers(JSON.stringify({ answers: { M1: { label: '科研启动', value: 'BZ001' } } }))
    ).toEqual({ M1: { label: '科研启动', value: 'BZ001' } })
  })
})

/**
 * An unpicked chip used to be plain text — no border, no fill — so it read as
 * part of the question label rather than as something you can click, and the
 * picked state only added `bg-accent/12`, which Tailwind never emits (the bare
 * opacity modifier only resolves on multiples of 5). Both halves of that are
 * now covered: unpicked chips carry an outline, picked chips switch it to the
 * accent colour and keep the same box so the row never reflows on click.
 */
describe('ask_user option affordance', () => {
  const chip = (host: HTMLElement, label: string) =>
    host.querySelector<HTMLButtonElement>(`button[title="${label}"]`)

  it('outlines unpicked chips and switches the outline to accent when picked', async () => {
    const host = mount(toolCall())
    await flush()

    const picked = chip(host, '科研启动')
    const other = chip(host, '论文版面')
    expect(picked).toBeTruthy()
    expect(other).toBeTruthy()

    expect(picked!.classList.contains('border-foreground/20')).toBe(true)
    expect(picked!.classList.contains('border-accent')).toBe(false)

    picked!.click()
    await flush()

    expect(picked!.classList.contains('border-accent')).toBe(true)
    expect(picked!.classList.contains('bg-accent/10')).toBe(true)
    expect(picked!.classList.contains('text-accent')).toBe(true)
    expect(picked!.classList.contains('border-foreground/20')).toBe(false)

    // The sibling keeps its unselected look — the state is per option.
    expect(other!.classList.contains('border-foreground/20')).toBe(true)
    expect(other!.classList.contains('border-accent')).toBe(false)

    // Same box in both states: `border` is on the base class list, so toggling
    // the colour cannot change the chip width and re-wrap the row.
    expect(picked!.classList.contains('border')).toBe(true)
    expect(other!.classList.contains('border')).toBe(true)
    expect(picked!.classList.contains('font-medium')).toBe(false)
  })

  it('moves the pick to the second chip instead of clearing both', async () => {
    const host = mount(toolCall())
    await flush()

    const first = chip(host, '科研启动')!
    const second = chip(host, '论文版面')!

    first.click()
    await flush()
    expect(first.classList.contains('border-accent')).toBe(true)

    second.click()
    await flush()
    expect(second.classList.contains('border-accent')).toBe(true)
    expect(first.classList.contains('border-accent')).toBe(false)
  })

  it('keeps both chips checked when a multi-select takes a second pick', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'M1',
              title: '要哪几项',
              kind: 'enum',
              multi_select: true,
              allow_other: false,
              options: [{ label: '甲' }, { label: '乙' }]
            }
          ]
        })
      } as Partial<ToolCall>)
    )
    await flush()

    const first = buttonByText(host, '甲')
    const second = buttonByText(host, '乙')

    first.click()
    await flush()
    expect(first.classList.contains('border-accent')).toBe(true)

    second.click()
    await flush()
    expect(first.classList.contains('border-accent')).toBe(true)
    expect(second.classList.contains('border-accent')).toBe(true)
  })

  it('uses a fill opacity Tailwind actually emits for the stacked layout', async () => {
    // Long labels force the stacked layout, which draws a radio instead of a
    // chip. Its selected row relies on the fill alone, so `bg-accent/12` —
    // silently dropped by the compiler — left the row looking untouched.
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'G',
              title: '按上面方案执行？',
              kind: 'enum',
              allow_other: false,
              options: [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }]
            }
          ]
        })
      } as Partial<ToolCall>)
    )
    await flush()

    const row = host.querySelector<HTMLButtonElement>('.ask-card-row button')
    expect(row).toBeTruthy()
    row!.click()
    await flush()

    expect(row!.className).toContain('bg-accent/10')
    expect(row!.className).not.toContain('bg-accent/12')
  })
})

/**
 * A lone single-select question answers itself: `pick()` calls `submit()` on
 * click, so the submit button, the `filled 0/1` counter and the "answer the rest
 * later" hint all describe a flow that never runs. They are dropped for that
 * shape only — a lone multi-select or input question still needs the button, and
 * typing into "other" brings it back, because free text goes through `setOther`
 * and never fires the auto-submit.
 */
describe('ask_user lone-question chrome', () => {
  const solo = (question: Record<string, unknown>) =>
    toolCall({
      arguments: JSON.stringify({ timeout_secs: 0, questions: [question] })
    } as Partial<ToolCall>)

  const submitButton = (host: HTMLElement) =>
    Array.from(host.querySelectorAll('button')).find(node => node.textContent?.trim() === '提交')

  it('drops the counter, the id chip and the whole footer when a lone enum answers itself', async () => {
    const host = mount(
      solo({
        id: 'BASIC_FIELD_PENDING',
        title: '支出类型：请确认',
        kind: 'enum',
        options: [{ label: '差旅费' }, { label: '会议费' }]
      })
    )
    await flush()

    expect(host.textContent).not.toContain('已填')
    expect(host.textContent).not.toContain('BASIC_FIELD_PENDING')
    expect(host.textContent).not.toContain('未答的可以稍后再补')
    expect(submitButton(host)).toBeUndefined()
  })

  it('keeps the submit button when a lone enum is prefilled from default', async () => {
    const host = mount(
      solo({
        id: 'PAYER',
        title: '付款方式',
        kind: 'enum',
        options: [{ label: '公务卡' }, { label: '个人垫付' }],
        default: '公务卡'
      })
    )
    await flush()

    const button = submitButton(host)
    expect(button).toBeTruthy()
    button!.click()
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['PAYER=公务卡'])
  })

  it('keeps the submit button when a lone boolean is prefilled from default', async () => {
    const host = mount(
      solo({
        id: 'CONFIRM',
        title: '确认继续？',
        kind: 'boolean',
        default: true
      })
    )
    await flush()

    const button = submitButton(host)
    expect(button).toBeTruthy()
    button!.click()
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['CONFIRM=是'])
  })

  it('keeps the button for a lone input question, which cannot submit itself', async () => {
    const host = mount(
      solo({ id: 'DAILY_LIMIT', title: '每日标准', kind: 'number', unit: '元/天' })
    )
    await flush()

    expect(host.textContent).not.toContain('已填')
    expect(host.textContent).not.toContain('未答的可以稍后再补')
    // Typing never fires `pick`, so this button is the only way out.
    expect(submitButton(host)).toBeTruthy()
  })

  it('keeps the button for a lone multi-select question', async () => {
    const host = mount(
      solo({
        id: 'PICK_MANY',
        title: '选择要报销的单据',
        kind: 'enum',
        multi_select: true,
        options: [{ label: '发票 A' }, { label: '发票 B' }]
      })
    )
    await flush()

    expect(submitButton(host)).toBeTruthy()
  })

  it('brings the button back once "other" holds text', async () => {
    const host = mount(
      solo({
        id: 'G',
        title: '按上面方案执行？',
        kind: 'enum',
        allow_other: true,
        options: [{ label: '就这么办' }, { label: '先别改' }]
      })
    )
    await flush()

    // Nothing typed yet: picking an option is the whole interaction.
    expect(submitButton(host)).toBeUndefined()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    input.value = '改成明天'
    input.dispatchEvent(new Event('input'))
    await flush()

    expect(submitButton(host)).toBeTruthy()
  })

  it('keeps the multi-question counter and id chips', async () => {
    const host = mount(toolCall())
    await flush()

    expect(host.textContent).toContain('已填 1/3')
    expect(host.textContent).toContain('M1')
    expect(host.textContent).toContain('未答的可以稍后再补')
    expect(submitButton(host)).toBeTruthy()
  })

  it('keeps the timeout hint but drops the button on a lone enum', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          timeout_secs: 0,
          questions: [
            {
              id: 'G',
              title: '按上面方案执行？',
              kind: 'enum',
              options: [{ label: '就这么办' }, { label: '先别改' }]
            }
          ]
        }),
        result: JSON.stringify({ timed_out: true })
      } as Partial<ToolCall>)
    )
    await flush()

    // The hint is the only thing telling the user what a pick will do now.
    expect(host.textContent).toContain('已超时')
    expect(submitButton(host)).toBeUndefined()
  })
})

describe('ask_user enter to submit', () => {
  const solo = (question: Record<string, unknown>) =>
    toolCall({
      arguments: JSON.stringify({ timeout_secs: 0, questions: [question] })
    } as Partial<ToolCall>)

  const pressEnter = (input: HTMLElement) => {
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
  }

  const typeInto = async (input: HTMLInputElement, value: string) => {
    input.value = value
    input.dispatchEvent(new Event('input'))
    await flush()
  }

  it('submits a lone text question on Enter', async () => {
    const host = mount(solo({ id: 'NOTE', title: '备注', kind: 'text' }))
    await flush()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    await typeInto(input, '明天')
    pressEnter(input)
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['NOTE=明天'])
  })

  it('submits a lone number question on Enter', async () => {
    const host = mount(solo({ id: 'DAILY_LIMIT', title: '每日标准', kind: 'number' }))
    await flush()

    const input = host.querySelector('input[type="number"]') as HTMLInputElement
    await typeInto(input, '120')
    pressEnter(input)
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['DAILY_LIMIT=120'])
  })

  it('submits a lone date question on Enter', async () => {
    const host = mount(solo({ id: 'DAY', title: '日期', kind: 'date' }))
    await flush()

    const input = host.querySelector('input[type="date"]') as HTMLInputElement
    await typeInto(input, '2027-01-03')
    pressEnter(input)
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['DAY=2027-01-03'])
  })

  it('submits a lone enum "other" answer on Enter', async () => {
    const host = mount(
      solo({
        id: 'G',
        title: '按上面方案执行？',
        kind: 'enum',
        allow_other: true,
        options: [{ label: '就这么办' }, { label: '先别改' }]
      })
    )
    await flush()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    await typeInto(input, '改成明天')
    pressEnter(input)
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual(['G=改成明天'])
  })

  it('ignores Enter on an empty lone input', async () => {
    const host = mount(solo({ id: 'NOTE', title: '备注', kind: 'text' }))
    await flush()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    pressEnter(input)
    await flush()

    expect(hoisted.submit).not.toHaveBeenCalled()
  })

  it('ignores Enter while an IME is composing', async () => {
    const host = mount(solo({ id: 'NOTE', title: '备注', kind: 'text' }))
    await flush()

    const input = host.querySelector('input[type="text"]') as HTMLInputElement
    await typeInto(input, '测试')
    input.dispatchEvent(new Event('compositionstart'))
    pressEnter(input)
    await flush()
    expect(hoisted.submit).not.toHaveBeenCalled()

    // Some IMEs deliver the confirming Enter right after compositionend.
    input.dispatchEvent(new Event('compositionend'))
    pressEnter(input)
    await flush()
    expect(hoisted.submit).not.toHaveBeenCalled()
  })

  it('ignores Enter in a multi-question card', async () => {
    const host = mount(toolCall())
    await flush()

    const input = host.querySelector('input[type="number"]') as HTMLInputElement
    await typeInto(input, '120')
    pressEnter(input)
    await flush()

    expect(hoisted.submit).not.toHaveBeenCalled()
  })
})

/**
 * `bodyRef` used to be declared but never bound, so every markdown plugin
 * (`useMarkdownCodeCopy` / charts / svgs / mermaid / links) received `null` and
 * silently did nothing: an intro with a fenced block rendered bare `<pre>` with
 * no copy button and no chrome. It now sits on the wrapper, which also covers
 * the outro — hence the tick source covers both blocks.
 */
describe('ask_user intro/outro markdown chrome', () => {
  const withMarkdown = (extra: Record<string, unknown>) =>
    toolCall({ arguments: JSON.stringify({ ...QUESTIONS, ...extra }) })

  it('wires intro markdown into the shared code-block chrome', async () => {
    const host = mount(withMarkdown({ intro: '看这段：\n\n```js\nconst a = 1\n```\n' }))
    await flush()

    const intro = host.querySelector('.ask-card-md')
    expect(intro).toBeTruthy()
    expect(intro?.classList.contains('md-body')).toBe(true)
    expect(intro?.querySelector('.code-block')).toBeTruthy()
    // The copy button is injected by useMarkdownCodeCopy — its presence is the
    // proof that the ref resolved to a real element.
    expect(intro?.querySelector('.code-copy-btn')).toBeTruthy()
  })

  it('covers the outro too, not just the intro', async () => {
    const host = mount(withMarkdown({ outro: '收尾：\n\n```sh\nls -la\n```\n' }))
    await flush()

    const blocks = host.querySelectorAll('.ask-card-md')
    expect(blocks).toHaveLength(1)
    expect(blocks[0]?.classList.contains('md-body')).toBe(true)
    expect(blocks[0]?.querySelector('.code-copy-btn')).toBeTruthy()
  })

  it('re-attaches when only the outro text changes', async () => {
    const call = reactive(withMarkdown({}))
    const host = mount(call)
    await flush()
    expect(host.querySelector('.code-copy-btn')).toBeNull()

    call.arguments = JSON.stringify({
      ...QUESTIONS,
      outro: '```sh\nls\n```\n'
    })
    await flush()
    await flush()

    expect(host.querySelector('.code-copy-btn')).toBeTruthy()
  })
})

/**
 * A rules-heavy `intro` used to push the questions off screen. Collapsed it now
 * shows the **tail** with a top mask, because the closing lines are the ones
 * that matter. happy-dom does not lay out, so the overflow is stubbed on the
 * element; the re-measure is triggered through the markdown tick, which is the
 * same path real content growth takes.
 */
describe('ask_user intro collapse', () => {
  const withIntro = (intro: string) =>
    toolCall({ arguments: JSON.stringify({ ...QUESTIONS, intro }) })

  // 固定切法：头 3 块、尾 5 块，块高不参与判断。
  const longIntro = (n: number) =>
    Array.from({ length: n }, (_, i) => `第 ${i + 1} 段。`).join('\n\n')

  it('leaves a short intro alone', async () => {
    const host = mount(withIntro('回滚窗口 30 分钟。'))
    await flush()

    expect(host.querySelector('.ask-card-md')).toBeTruthy()
    expect(host.querySelector('.ask-intro-toggle')).toBeNull()
    expect(host.querySelector('.ask-intro-clamped')).toBeNull()
  })

  it('collapses a long intro to its head and tail', async () => {
    const host = mount(withIntro(longIntro(20)))
    await flush()

    expect(host.querySelector('.ask-intro-clamped')).toBeTruthy()
    const head = host.querySelector('.ask-intro-head') as HTMLElement
    const tail = host.querySelector('.ask-intro-tail') as HTMLElement
    // 头 5 块：第 1–5 段。
    expect(head.textContent).toContain('第 1 段')
    expect(head.textContent).toContain('第 5 段')
    expect(head.textContent).not.toContain('第 6 段')
    // 尾 5 块：第 16–20 段。
    expect(tail.textContent).toContain('第 16 段')
    expect(tail.textContent).toContain('第 20 段')
    expect(tail.textContent).not.toContain('第 15 段')
    // 中间被收缩的那几块根本不渲染。
    expect(host.querySelector('.ask-intro-fold')?.textContent).not.toContain('第 8 段')
    expect(host.querySelector('.ask-intro-toggle')?.textContent).toContain('展开内容')
  })

  /** 全是表格：块类型不影响切分，头 3 张、尾 5 张。 */
  it('collapses an intro made only of tables', async () => {
    const table = (n: number) =>
      `| 列一 | 列二 |\n| --- | --- |\n| 第 ${n} 张 | 值 |\n| 第 ${n} 张 | 值 |\n| 第 ${n} 张 | 值 |`
    const host = mount(withIntro([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12].map(table).join('\n\n')))
    await flush()

    expect(host.querySelector('.ask-intro-toggle')).toBeTruthy()
    expect(host.querySelector('.ask-intro-clamped')).toBeTruthy()
    expect(host.querySelector('.ask-intro-head')?.textContent).toContain('第 1 张')
    expect(host.querySelector('.ask-intro-tail')?.textContent).toContain('第 12 张')
  })

  /** 标题 + 列表 + 引用 + 代码块混排，块数过 8 就折。 */
  it('collapses a mixed intro of headings, lists and code', async () => {
    const intro = [
      '首段前提。',
      '## 一、测试目的',
      '这一段说明测试目的。',
      '## 二、观察点清单',
      '1. 第一点\n2. 第二点\n3. 第三点\n4. 第四点\n5. 第五点',
      '## 三、混排元素',
      '这一段说明混排。',
      '- 圆点一\n- 圆点二\n- 圆点三',
      '> 引用块。',
      '```text\n第一行缩进内容\n第二行缩进内容\n```',
      '## 四、补充',
      '补充说明。'
    ].join('\n\n')
    const host = mount(withIntro(intro))
    await flush()

    expect(host.querySelector('.ask-intro-toggle')).toBeTruthy()
    expect(host.querySelector('.ask-intro-clamped')).toBeTruthy()
    // 代码块是最底部的一块，必须完整留在 tail 里，不能被切半截。
    const tail = host.querySelector('.ask-intro-tail') as HTMLElement
    expect(tail.textContent).toContain('引用块')
  })

  it('expands to the whole intro and keeps a way back', async () => {
    const host = mount(withIntro(longIntro(20)))
    await flush()

    ;(host.querySelector('.ask-intro-toggle') as HTMLElement).click()
    await flush()

    const fold = host.querySelector('.ask-intro-fold') as HTMLElement
    expect(fold.classList.contains('is-expanded')).toBe(true)
    // 展开后回到完整内容，头尾容器不再存在。
    expect(host.querySelector('.ask-intro-head')).toBeNull()
    expect(host.querySelector('.ask-intro-tail')).toBeNull()
    expect(fold.textContent).toContain('第 8 段')
    expect(fold.textContent).toContain('第 20 段')

    const after = host.querySelector('.ask-intro-toggle') as HTMLElement
    expect(after.textContent).toContain('收起内容')
    // 展开后没有遮罩可坐，按钮要回到文档流，否则压住正文第一行。
    expect(after.classList.contains('is-expanded')).toBe(true)
  })

  it('does not split a single-paragraph intro', async () => {
    const host = mount(withIntro('只有一段说明。'))
    await flush()

    expect(host.querySelector('.ask-intro-toggle')).toBeNull()
    expect(host.querySelector('.ask-intro-fold')?.textContent).toContain('只有一段说明')
  })
})

/**
 * Attachments belong to one question, not to the card. Two entries exist:
 * an option that opens the picker (`opens_upload`), and a paperclip for
 * questions with no such option. Never both — one question, one entry.
 */
describe('ask_user attachments', () => {
  const UPLOAD = {
    questions: [
      {
        id: 'Q1',
        title: '差旅费 · 缺高铁票',
        kind: 'enum',
        options: [
          { label: '上传材料', value: 'upload', opens_upload: true },
          { label: '已知晓', value: 'ack' }
        ]
      },
      {
        id: 'Q2',
        title: '会议费 · 缺会议通知',
        kind: 'enum',
        options: [
          { label: '上传材料', value: 'upload', opens_upload: true },
          { label: '已知晓', value: 'ack' }
        ]
      }
    ]
  }

  function paperclipCount(host: HTMLElement): number {
    const byTitle = host.querySelectorAll('button[title="添加文件"]').length
    const byText = Array.from(host.querySelectorAll('button')).filter(
      node => node.textContent?.trim() === '添加文件'
    ).length
    return byTitle + byText
  }

  /** Resolve the (mocked) browser picker with one file. */
  async function pickFile(host: HTMLElement, name: string) {
    const input = host.querySelector('input[type="file"]') as HTMLInputElement
    Object.defineProperty(input, 'files', {
      value: [new File(['x'], name, { type: 'application/pdf' })],
      configurable: true
    })
    input.dispatchEvent(new Event('change'))
    for (let i = 0; i < 8; i += 1) await nextTick()
  }

  it('opens the picker from the option, then submits the file with that question', async () => {
    const host = mount(toolCall({ arguments: JSON.stringify(UPLOAD) }))
    await flush()

    buttonByText(host, '上传材料').click()
    await flush()
    await pickFile(host, '车票-0513.pdf')

    expect(host.textContent).toContain('车票-0513.pdf')
    expect(host.querySelector('.ask-att-row')).not.toBeNull()

    buttonByText(host, '提交').click()
    await flush()

    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    const [, , entries, files] = hoisted.submit.mock.calls[0]!
    expect(entries).toEqual(['Q1=upload'])
    expect(files).toEqual([
      {
        question_id: 'Q1',
        name: '车票-0513.pdf',
        size_bytes: 1,
        ref_uri: 'pointer-media://data:attachments/conv-1/att-1.pdf',
        // Inferred at upload the way the composer does it, so the backend can
        // echo these back without re-reading the stored file.
        attachment_id: undefined,
        kind: 'document',
        mime_type: 'application/pdf',
        storage_rel_path: 'data:attachments/conv-1/att-1.pdf'
      }
    ])
  })

  it('draws the file on the option that opened the picker, not at the bottom', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '支付凭证缺发票：2 笔刷卡缺发票，请处理方式',
              kind: 'enum',
              options: [
                { label: '补发票', value: 'upload', opens_upload: true },
                { label: '只报有票部分，缺的本次不报', value: 'partial' },
                { label: '整笔本次不报', value: 'none' },
                { label: '缺发票那部分怎么处理', value: 'other' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    buttonByText(host, '补发票').click()
    await flush()
    await pickFile(host, '发票-0513.pdf')

    const inline = host.querySelector('.ask-att-inline')
    expect(inline).not.toBeNull()
    expect(inline!.textContent).toContain('发票-0513.pdf')
    // 挂在「补发票」这一行后面，而不是整题末尾那一行。
    expect(buttonByText(host, '补发票').parentElement!.contains(inline!)).toBe(true)
    expect(host.querySelector('.ask-att-row')).toBeNull()

    // 改选一个不带上传的选项后，材料仍钉在「补发票」那一行，并说明不会提交。
    buttonByText(host, '整笔本次不报').click()
    await flush()
    const pinned = host.querySelector('.ask-att-inline')
    expect(pinned).not.toBeNull()
    expect(buttonByText(host, '补发票').parentElement!.contains(pinned!)).toBe(true)
    expect(host.querySelector('.ask-att-row')).toBeNull()
    expect(host.textContent).toContain('发票-0513.pdf')
  })

  it('drops the files of a question that was switched off its upload option', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '差旅费 · 缺高铁票',
              kind: 'enum',
              options: [
                { label: '补车票', value: 'upload', opens_upload: true },
                { label: '已知晓', value: 'ack' }
              ]
            },
            {
              id: 'Q2',
              title: '会议费 · 缺会议通知',
              kind: 'enum',
              options: [
                { label: '补通知', value: 'upload', opens_upload: true },
                { label: '稍后处理', value: 'later' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    buttonByText(host, '补车票').click()
    await flush()
    await pickFile(host, '车票-0513.pdf')
    buttonByText(host, '补通知').click()
    await flush()
    await pickFile(host, '会议通知.pdf')

    expect(host.textContent).toContain('车票-0513.pdf')

    // Q1 改选「已知晓」：材料还在卡片上，但已经不随本次提交走。
    buttonByText(host, '已知晓').click()
    await flush()

    expect(host.textContent).toContain('车票-0513.pdf')

    buttonByText(host, '提交').click()
    await flush()

    const [, , entries, files] = hoisted.submit.mock.calls[0]!
    expect(entries).toEqual(['Q1=ack', 'Q2=upload'])
    expect((files as { name: string }[]).map(file => file.name)).toEqual(['会议通知.pdf'])
  })

  it('selects the upload option again without reopening the picker', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '支付凭证缺发票：2 笔刷卡缺发票，请处理方式',
              kind: 'enum',
              options: [
                { label: '补发票', value: 'upload', opens_upload: true },
                { label: '只报有票部分，缺的本次不报', value: 'partial' },
                { label: '整笔本次不报', value: 'none' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    buttonByText(host, '补发票').click()
    await flush()
    await pickFile(host, '发票-0513.pdf')
    expect(host.textContent).toContain('发票-0513.pdf')

    buttonByText(host, '只报有票部分，缺的本次不报').click()
    await flush()

    // 选回「补发票」：材料跟着回来，且不再开一次选择器——否则取消一次就选不中。
    buttonByText(host, '补发票').click()
    await flush()
    expect(host.textContent).not.toContain('选择文件…')
    expect(host.querySelector('.ask-att-inline')!.textContent).toContain('发票-0513.pdf')

    buttonByText(host, '提交').click()
    await flush()

    const [, , entries, files] = hoisted.submit.mock.calls[0]!
    expect(entries).toEqual(['Q1=upload'])
    expect((files as { name: string }[]).map(file => file.name)).toEqual(['发票-0513.pdf'])
  })

  it('keeps three files on the row and folds the rest into +N', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '支付凭证缺发票：2 笔刷卡缺发票，请处理方式',
              kind: 'enum',
              options: [
                { label: '补发票', value: 'upload', opens_upload: true },
                { label: '只报有票部分，缺的本次不报', value: 'partial' },
                { label: '整笔本次不报', value: 'none' },
                { label: '缺发票那部分怎么处理', value: 'other' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    // 每轮都从选项重新开一次选择器：传完一个之后标签会回到选项文案。
    for (const name of ['a.pdf', 'b.pdf', 'c.pdf', 'd.pdf', 'e.pdf', 'f.pdf']) {
      buttonByText(host, '补发票').click()
      await flush()
      await pickFile(host, name)
    }

    // 一行只摆 3 个（均分），第 4 个起收进 `+3`。
    const inline = host.querySelector('.ask-att-inline')!
    expect(inline.querySelectorAll('.ask-att-chip:not(.ask-att-more)').length).toBe(3)
    expect(inline.textContent).toContain('c.pdf')
    expect(inline.textContent).not.toContain('d.pdf')

    buttonByText(host, '+3').click()
    await flush()

    const menu = host.querySelector('.ask-att-menu')!
    expect(menu.textContent).toContain('f.pdf')
    expect(menu.textContent).not.toContain('a.pdf')
  })

  it('keeps the option unselected while the picker is open', async () => {
    const host = mount(toolCall({ arguments: JSON.stringify(UPLOAD) }))
    await flush()

    buttonByText(host, '上传材料').click()
    await flush()

    // The waiting state replaces the label, so a second click is not invited.
    expect(host.textContent).toContain('选择文件…')
    const submit = buttonByText(host, '提交')
    expect(submit.disabled).toBe(true)
  })

  it('clears the option again when the last file is removed', async () => {
    const host = mount(toolCall({ arguments: JSON.stringify(UPLOAD) }))
    await flush()

    buttonByText(host, '上传材料').click()
    await flush()
    await pickFile(host, '车票-0513.pdf')

    const remove = host.querySelector('button[title="移除"]') as HTMLButtonElement
    remove.click()
    await flush()

    expect(host.textContent).not.toContain('车票-0513.pdf')
    expect(buttonByText(host, '提交').disabled).toBe(true)
  })

  it('shows a paperclip only where no option opens the picker', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '差旅费',
              kind: 'enum',
              options: [
                { label: '上传材料', value: 'upload', opens_upload: true },
                { label: '已知晓', value: 'ack' }
              ]
            },
            {
              id: 'Q2',
              title: '发票 · 抬头与公司不符',
              kind: 'enum',
              allow_upload: true,
              options: [
                { label: '已重开', value: 'reissued' },
                { label: '已知晓', value: 'ack' }
              ]
            },
            {
              id: 'Q3',
              title: '会议费',
              kind: 'enum',
              options: [
                { label: '已重开', value: 'reissued' },
                { label: '已知晓', value: 'ack' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    expect(paperclipCount(host)).toBe(1)
  })

  /**
   * A lone single-select question normally submits on pick, so it has no button.
   * An upload option only opens the picker — keep the button, or the file can
   * never be sent.
   */
  it('keeps a submit button on a lone question that takes files', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '差旅审批表：还没登记，请上传',
              kind: 'enum',
              options: [
                { label: '上传审批表', value: 'upload', opens_upload: true },
                { label: '稍后处理', value: 'later' },
                { label: '本笔无需审批表', value: 'none' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    buttonByText(host, '上传审批表').click()
    await flush()
    await pickFile(host, '32x32.png')

    const submit = buttonByText(host, '提交')
    expect(submit.disabled).toBe(false)

    submit.click()
    await flush()

    const [, , entries, files] = hoisted.submit.mock.calls[0]!
    expect(entries).toEqual(['Q1=upload'])
    expect(files).toHaveLength(1)
  })

  /** 回形针那条路同样不提交，所以也要有按钮。 */
  it('keeps the button when a lone question only has a paperclip', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '差旅审批表',
              kind: 'enum',
              allow_upload: true,
              options: [
                { label: '稍后处理', value: 'later' },
                { label: '本笔无需审批表', value: 'none' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    expect(paperclipCount(host)).toBe(1)
    expect(buttonByText(host, '提交').disabled).toBe(true)
  })

  /** 没有上传能力的单题保持原样：点选项就提交，不额外给按钮。 */
  it('still hides the button on a lone question without uploads', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify({
          questions: [
            {
              id: 'Q1',
              title: '目标环境',
              kind: 'enum',
              options: [
                { label: '预发', value: 'staging' },
                { label: '生产', value: 'prod' }
              ]
            }
          ]
        })
      })
    )
    await flush()

    buttonByText(host, '预发').click()
    await flush()

    expect(Array.from(host.querySelectorAll('button')).some(n => n.textContent?.trim() === '提交')).toBe(false)
    expect(hoisted.submit).toHaveBeenCalledTimes(1)
  })

  /** 新形状：文件跟答案在同一个对象里，不用去顶层 files 找。 */
  it('renders files carried inside the answer entry', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify(UPLOAD),
        result: JSON.stringify({
          answers: {
            Q1: {
              label: '上传材料',
              value: 'upload',
              files: [
                {
                  attachmentId: 'att-1',
                  kind: 'document',
                  fileName: '车票-0513.pdf',
                  mimeType: 'application/pdf',
                  sizeBytes: 980,
                  ref: 'pointer-media://data:attachments/conv-1/att-1.pdf',
                  localPath: '/tmp/conv-1/att-1.pdf'
                }
              ]
            }
          },
          unanswered: ['Q2']
        })
      })
    )
    await flush()

    expect(host.textContent).toContain('车票-0513.pdf')
    expect(host.querySelector('button[title="移除"]')).toBeNull()
  })

  it('renders stored files read-only once the ask is answered', async () => {
    const host = mount(
      toolCall({
        arguments: JSON.stringify(UPLOAD),
        result: JSON.stringify({
          answers: { Q1: { label: '上传材料', value: 'upload' } },
          files: {
            Q1: [
              {
                name: '车票-0513.pdf',
                size_bytes: 980,
                ref: 'pointer-media://data:attachments/conv-1/att-1.pdf'
              }
            ]
          },
          unanswered: ['Q2']
        })
      })
    )
    await flush()

    expect(host.textContent).toContain('车票-0513.pdf')
    expect(host.querySelector('button[title="移除"]')).toBeNull()
    expect(host.querySelector('button[title="添加文件"]')).toBeNull()
  })
})

describe('ask_user option fields', () => {
  const FIELD_QUESTIONS = {
    questions: [
      {
        id: 'Q1',
        title: '差旅补贴与用车',
        kind: 'enum',
        options: [
          {
            label: '申请补贴',
            value: 'apply_subsidy',
            fields: [
              { id: 'days', title: '申请天数', kind: 'number', unit: '天', default: 5 },
              { id: 'dispatch', title: '是否派车', kind: 'boolean', default: false }
            ]
          },
          { label: '不申请', value: 'none' }
        ]
      }
    ]
  }

  function fieldCall(overrides: Partial<ToolCall> = {}): ToolCall {
    return toolCall({ arguments: JSON.stringify(FIELD_QUESTIONS), result: undefined, ...overrides })
  }

  it('opens the attached fields with defaults instead of auto-submitting', async () => {
    const host = mount(fieldCall())
    await flush()
    expect(host.textContent).not.toContain('申请天数')

    buttonByText(host, '申请补贴').click()
    await flush()

    expect(hoisted.submit).not.toHaveBeenCalled()
    expect(host.textContent).toContain('申请天数')
    expect(host.textContent).toContain('是否派车')
    const days = host.querySelector('input[type="number"]') as HTMLInputElement
    expect(days.value).toBe('5')
    expect(host.textContent).toContain('天')

    days.value = '3'
    days.dispatchEvent(new Event('input'))
    await flush()
    buttonByText(host, '否').click()
    await flush()
    buttonByText(host, '是').click()
    await flush()

    buttonByText(host, '提交').click()
    await flush()
    expect(hoisted.submit).toHaveBeenCalledTimes(1)
    expect(hoisted.submit.mock.calls[0]?.[2]).toEqual([
      'Q1=apply_subsidy',
      'Q1.days=3',
      'Q1.dispatch=是'
    ])
  })

  it('drops the fields and re-prefills them when the option changes', async () => {
    const host = mount(fieldCall())
    await flush()
    buttonByText(host, '申请补贴').click()
    await flush()
    const days = host.querySelector('input[type="number"]') as HTMLInputElement
    days.value = '2'
    days.dispatchEvent(new Event('input'))
    await flush()

    buttonByText(host, '不申请').click()
    await flush()
    expect(host.textContent).not.toContain('申请天数')

    buttonByText(host, '申请补贴').click()
    await flush()
    const again = host.querySelector('input[type="number"]') as HTMLInputElement
    expect(again.value).toBe('5')
  })

  it('sits the fields directly under the picked option in the stacked layout', async () => {
    const stub = stubResizeObserver()
    try {
      const host = mount(
        toolCall({
          arguments: JSON.stringify({
            questions: [
              {
                id: 'Q1',
                title: '导出方式选哪种？',
                kind: 'enum',
                allow_other: false,
                options: [
                  {
                    label: '导出全部内容到本地文件并打包',
                    value: 'all',
                    fields: [
                      { id: 'limit', title: '导出条数', kind: 'number', unit: '条', default: 100 }
                    ]
                  },
                  { label: '只预览不导出任何内容', value: 'preview' }
                ]
              }
            ]
          }),
          result: undefined
        })
      )
      await flush()
      stub.emit(440)
      await flush()
      expect(isCompact(host)).toBe(false)

      buttonByText(host, '导出全部内容到本地文件并打包').click()
      await flush()
      const html = host.innerHTML
      const picked = html.indexOf('导出全部内容到本地文件并打包')
      const field = html.indexOf('导出条数')
      const other = html.indexOf('只预览不导出任何内容')
      expect(field).toBeGreaterThan(picked)
      expect(field).toBeLessThan(other)
    } finally {
      stub.restore()
    }
  })

  it('echoes the answered fields on a completed card', async () => {
    const host = mount(
      fieldCall({
        result: JSON.stringify({
          answers: {
            Q1: {
              label: '申请补贴',
              value: 'apply_subsidy',
              fields: {
                days: { label: '3 天', value: '3', unit: '天' },
                dispatch: { label: '否', value: '否' }
              }
            }
          },
          unanswered: []
        })
      })
    )
    await flush()
    expect(host.textContent).toContain('申请补贴')
    expect(host.textContent).toContain('申请天数：3 天')
    expect(host.textContent).toContain('是否派车：否')
    expect(host.querySelector('input[type="number"]')).toBeNull()
  })
})
