import { describe, expect, it } from 'vitest'
import {
  askUserQuestionIsDrawable,
  parseAskUserAnswers,
  parseAskUserArgs,
  parseAskUserSelection,
  parseAskUserSummary
} from './askUser'

describe('askUser parsing', () => {
  it('folds the legacy single question into the one shape', () => {
    const args = parseAskUserArgs(JSON.stringify({
      question: 'Choose targets',
      options: [{ label: 'App' }, { label: 'Web' }],
      multi_select: true
    }))
    expect(args?.questions).toHaveLength(1)
    expect(args?.questions[0]).toEqual({
      id: 'Q1',
      title: 'Choose targets',
      kind: 'enum',
      options: [
        { label: 'App', value: undefined },
        { label: 'Web', value: undefined }
      ],
      multiSelect: true,
      allowOther: false
    })
  })

  it('coerces stringified options and ignores trailing junk', () => {
    const options = JSON.stringify([{ label: '允许' }, { label: '仅步骤' }])
    const args = parseAskUserArgs(JSON.stringify({
      question: '是否允许桌面控制？',
      options: `${options}]`
    }))
    expect(args?.questions[0]?.options.map(option => option.label)).toEqual(['允许', '仅步骤'])
  })

  it('reads a display summary when arguments are empty', () => {
    // 旧记录的 summary 形如 `1. 仅步骤 - 不操作桌面`：` - ` 之后那段没有归属了，切掉。
    const summary = parseAskUserSummary('是否允许桌面控制？\n1. 允许\n2. 仅步骤 - 不操作桌面')
    expect(summary?.questions[0]?.title).toBe('是否允许桌面控制？')
    expect(summary?.questions[0]?.options).toEqual([
      { label: '允许' },
      { label: '仅步骤' }
    ])
    expect(parseAskUserSummary('只有问题')).toBeNull()
  })

  it('parses the card shape with title, intro, outro and option values', () => {
    const args = parseAskUserArgs(JSON.stringify({
      title: '差旅报销有 4 项待确认',
      intro: '## 汇总',
      outro: '凭证补好后重跑',
      questions: [
        {
          id: 'M1',
          title: '经费项目',
          kind: 'enum',
          options: [
            { label: '科研启动', value: 'BZ001' },
            { label: '论文版面', value: 'BZ002' }
          ]
        },
        { title: '每日标准', kind: 'number', unit: '元/天', default: '100' }
      ]
    }))
    expect(args?.title).toBe('差旅报销有 4 项待确认')
    expect(args?.intro).toBe('## 汇总')
    expect(args?.outro).toBe('凭证补好后重跑')
    expect(args?.questions[0]?.options[0]?.value).toBe('BZ001')
    expect(args?.questions[1]?.id).toBe('Q2')
    expect(args?.questions[1]?.allowOther).toBe(false)
  })

  it('keeps enum list-only unless the caller opts in', () => {
    const base = {
      id: 'M1',
      title: 't',
      kind: 'enum',
      options: [{ label: 'A' }, { label: 'B' }]
    }
    const withoutFlag = parseAskUserArgs(JSON.stringify({ questions: [base] }))
    expect(withoutFlag?.questions[0]?.allowOther).toBe(false)
    const optedIn = parseAskUserArgs(JSON.stringify({
      questions: [{ ...base, allow_other: true }]
    }))
    expect(optedIn?.questions[0]?.allowOther).toBe(true)
  })

  it('reads completed answers as label + value pairs', () => {
    expect(parseAskUserAnswers(JSON.stringify({
      answers: { M1: { label: '科研启动', value: 'BZ001' }, M3: { label: '不申请', value: '不申请' } },
      unanswered: ['M4']
    }))).toEqual({
      M1: { label: '科研启动', value: 'BZ001' },
      M3: { label: '不申请', value: '不申请' }
    })
    expect(parseAskUserAnswers('not json')).toEqual({})
  })

  it('reads multi-select answers as a list', () => {
    expect(parseAskUserAnswers(JSON.stringify({
      answers: { M2: [{ label: 'A', value: 'a' }, { label: 'B', value: 'b' }] }
    }))).toEqual({ M2: [{ label: 'A', value: 'a' }, { label: 'B', value: 'b' }] })
  })

  it('rejects malformed questions', () => {
    expect(parseAskUserArgs('{bad')).toBeNull()
    expect(parseAskUserArgs(JSON.stringify({ question: 'Choose', options: [{ label: 'Only' }] }))).toBeNull()
  })

  it('is drawable only when a question or the summary parses', () => {
    expect(askUserQuestionIsDrawable({ arguments: JSON.stringify({
      questions: [{ id: 'M1', title: 't', kind: 'string' }]
    }) })).toBe(true)
    expect(askUserQuestionIsDrawable({ arguments: '' })).toBe(false)
  })

  it('reads the legacy selection result', () => {
    expect(parseAskUserSelection(JSON.stringify({ selected: ['A', 1] }))).toEqual(['A'])
  })
})
