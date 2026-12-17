import { describe, expect, it } from 'vitest'
import {
  askUserAcceptsFiles,
  askUserHasUploadOption,
  askUserQuestionIsDrawable,
  defaultText,
  defaultValues,
  parseAskUserAnswers,
  parseAskUserArgs,
  parseAskUserSelection,
  parseAskUserSummary,
  type AskUserQuestion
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
      allowOther: true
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

  it('honours allow_other: false', () => {
    const args = parseAskUserArgs(JSON.stringify({
      questions: [
        {
          id: 'M1',
          title: 't',
          kind: 'enum',
          allow_other: false,
          options: [{ label: 'A' }, { label: 'B' }]
        }
      ]
    }))
    expect(args?.questions[0]?.allowOther).toBe(false)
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

describe('askUser default prefill', () => {
  const q = (patch: Partial<AskUserQuestion>): AskUserQuestion => ({
    id: 'M1',
    title: 't',
    kind: 'enum',
    options: [],
    multiSelect: false,
    allowOther: true,
    ...patch
  })
  const types = [{ label: '专票', value: 'VAT' }, { label: '普票' }]

  it('takes a 1-based option index', () => {
    expect(defaultValues(q({ options: types, default: 2 }))).toEqual(['普票'])
    expect(defaultValues(q({ options: types, default: 1 }))).toEqual(['VAT'])
  })

  it('resolves a label or machine value to its answer value', () => {
    expect(defaultValues(q({ options: types, default: '专票' }))).toEqual(['VAT'])
    expect(defaultValues(q({ options: types, default: 'VAT' }))).toEqual(['VAT'])
  })

  // An option literally named `2` must not be shadowed by its own position.
  it('prefers a real option over the index reading of the same text', () => {
    const numbered = [{ label: '1' }, { label: '2' }]
    expect(defaultValues(q({ options: numbered, default: '2' }))).toEqual(['2'])
    expect(defaultValues(q({ options: numbered, default: 2 }))).toEqual(['2'])
  })

  it('drops an out-of-range index instead of failing the card', () => {
    expect(defaultValues(q({ options: types, default: 9 }))).toEqual([])
    expect(defaultValues(q({ options: types, default: 0 }))).toEqual([])
  })

  it('fills every picked item for a multi-select, de-duplicated', () => {
    const options = [{ label: '发票' }, { label: '行程单' }, { label: '水单' }]
    expect(defaultValues(q({ options, multiSelect: true, default: [3, '发票', '发票'] }))).toEqual([
      '水单',
      '发票'
    ])
    // Single select only ever keeps the first hit.
    expect(defaultValues(q({ options, default: [2, 3] }))).toEqual(['行程单'])
  })

  it('prefills the non-enum controls', () => {
    expect(defaultValues(q({ kind: 'boolean', default: true }))).toEqual(['是'])
    expect(defaultValues(q({ kind: 'boolean', default: 'false' }))).toEqual(['否'])
    expect(defaultValues(q({ kind: 'boolean', default: '随便' }))).toEqual([])
    expect(defaultValues(q({ kind: 'number', default: 100 }))).toEqual(['100'])
    expect(defaultValues(q({ kind: 'date', default: '2026-01-01' }))).toEqual(['2026-01-01'])
    expect(defaultValues(q({ kind: 'string', default: '  备注  ' }))).toEqual(['备注'])
    expect(defaultText(q({ kind: 'number', default: 100 }))).toBe('100')
  })

  it('carries detail through the parser', () => {
    const args = parseAskUserArgs(
      JSON.stringify({
        questions: [{ id: 'M1', title: 't', kind: 'string', detail: '  见附件  ' }]
      })
    )
    expect(args?.questions[0]?.detail).toBe('见附件')
  })

  it('carries placeholder through the parser', () => {
    const args = parseAskUserArgs(
      JSON.stringify({
        questions: [{ id: 'M1', title: 't', kind: 'string', placeholder: '  如：BZ2026001  ' }]
      })
    )
    expect(args?.questions[0]?.placeholder).toBe('如：BZ2026001')
  })

  it('carries the upload flags through the parser', () => {
    const args = parseAskUserArgs(
      JSON.stringify({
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
            title: '发票',
            kind: 'enum',
            allow_upload: true,
            options: [{ label: '已重开' }, { label: '已知晓' }]
          }
        ]
      })
    )
    expect(args?.questions[0]?.options[0]?.opensUpload).toBe(true)
    expect(
      args?.questions[0]?.options[1]?.opensUpload,
      '未声明就不带这个字段，省得每份载荷都多一个 false'
    ).toBeUndefined()
    expect(args?.questions[0]?.allowUpload).toBe(false)
    expect(args?.questions[1]?.allowUpload).toBe(true)
  })
})

describe('askUser upload capability', () => {
  const question = (row: Partial<AskUserQuestion>): AskUserQuestion =>
    ({
      id: 'Q1',
      title: 't',
      kind: 'enum',
      multiSelect: false,
      options: [],
      ...row
    }) as AskUserQuestion

  it('is off when nothing mentions files', () => {
    const q = question({ options: [{ label: 'A', value: 'a' }] })
    expect(askUserAcceptsFiles(q)).toBe(false)
    expect(askUserHasUploadOption(q)).toBe(false)
  })

  it('is on for the paperclip, without an upload option', () => {
    const q = question({ allowUpload: true, options: [{ label: 'A', value: 'a' }] })
    expect(askUserAcceptsFiles(q)).toBe(true)
    expect(askUserHasUploadOption(q)).toBe(false)
  })

  it('is on for an upload option, without allow_upload', () => {
    const q = question({ options: [{ label: '上传', value: 'up', opensUpload: true }] })
    expect(askUserAcceptsFiles(q)).toBe(true)
    expect(askUserHasUploadOption(q)).toBe(true)
  })

  it('treats both entries as one capability', () => {
    const q = question({
      allowUpload: true,
      options: [{ label: '上传', value: 'up', opensUpload: true }]
    })
    expect(askUserAcceptsFiles(q)).toBe(true)
    expect(askUserHasUploadOption(q)).toBe(true)
  })
})

describe('askUser answers with files', () => {
  it('reads multi-select picks stored as arrays', () => {
    const out = parseAskUserAnswers(
      JSON.stringify({
        answers: {
          Q1: { label: ['发票', '行程单'], value: ['inv', 'trip'], files: [{ name: 'a.pdf' }] }
        }
      })
    )
    expect(out.Q1).toEqual([
      { label: '发票', value: 'inv' },
      { label: '行程单', value: 'trip' }
    ])
  })

  it('keeps a single answer a single object even when files ride along', () => {
    const out = parseAskUserAnswers(
      JSON.stringify({
        answers: { Q1: { label: '上传材料', value: 'upload', files: [{ name: 'a.pdf' }] } }
      })
    )
    expect(out.Q1).toEqual({ label: '上传材料', value: 'upload' })
  })

  it('still reads the older top-level files map', () => {
    const out = parseAskUserAnswers(
      JSON.stringify({ answers: { Q1: { label: 'A', value: 'a' } }, files: { Q1: [] } })
    )
    expect(out.Q1).toEqual({ label: 'A', value: 'a' })
  })
})

describe('askUser option fields', () => {
  it('parses option fields with F-prefixed default ids', () => {
    const args = parseAskUserArgs(
      JSON.stringify({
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
                  { title: '是否派车', kind: 'boolean', default: false },
                  { title: '备注', kind: 'string' }
                ]
              },
              { label: '不申请', value: 'none' }
            ]
          }
        ]
      })
    )
    const fields = args?.questions[0]?.options[0]?.fields
    expect(fields).toHaveLength(3)
    expect(fields?.[0]).toMatchObject({
      id: 'days',
      title: '申请天数',
      kind: 'number',
      unit: '天',
      default: 5
    })
    expect(fields?.[1]?.id).toBe('F2')
    expect(fields?.[1]?.kind).toBe('boolean')
    expect(fields?.[2]?.id).toBe('F3')
    expect(args?.questions[0]?.options[1]?.fields).toBeUndefined()
  })

  it('reads attached field answers inside an answer entry', () => {
    const out = parseAskUserAnswers(
      JSON.stringify({
        answers: {
          Q1: {
            label: '申请补贴',
            value: 'apply_subsidy',
            fields: {
              days: { label: '5 天', value: '5', unit: '天' },
              dispatch: { label: '否', value: '否' }
            }
          }
        }
      })
    )
    expect(out.Q1).toEqual({
      label: '申请补贴',
      value: 'apply_subsidy',
      fields: {
        days: { label: '5 天', value: '5' },
        dispatch: { label: '否', value: '否' }
      }
    })
  })
})
