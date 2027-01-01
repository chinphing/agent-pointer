import { describe, expect, it } from 'vitest'
import type { AskUserQuestion } from './askUser'
import {
  DEFAULT_CONTROL_EM,
  chipCost,
  controlEmFromCardWidth,
  isInlineQuestion,
  labelCostEm,
  rowEmFromCardWidth,
  textEm
} from './askUserLayout'

function question(overrides: Partial<AskUserQuestion> = {}): AskUserQuestion {
  return {
    id: 'M1',
    title: '审批路径',
    kind: 'enum',
    options: [],
    multiSelect: false,
    allowOther: true,
    ...overrides
  }
}

describe('textEm', () => {
  it('counts a CJK glyph as twice an ASCII one', () => {
    expect(textEm('abc')).toBeCloseTo(1.68, 2)
    expect(textEm('中文')).toBe(2)
    expect(textEm('A中')).toBeCloseTo(1.56, 2)
  })

  it('is zero for empty text', () => {
    expect(textEm('')).toBe(0)
  })

  it('counts full-width dashes and ellipsis as CJK width', () => {
    expect(textEm('—')).toBe(1)
    expect(textEm('…')).toBe(1)
    expect(textEm('–')).toBe(1)
  })
})

describe('chipCost', () => {
  it('sums chip text, padding and the gaps between chips', () => {
    // 2 + 1.7 + 2 + 1.7 + 0.5 gap
    expect(chipCost([{ label: '允许' }, { label: '步骤' }])).toBeCloseTo(7.9, 2)
  })

  it('is zero with no options', () => {
    expect(chipCost([])).toBe(0)
  })

  it('adds the "other" input and its gap when allowOther is on', () => {
    const options = [{ label: '允许' }, { label: '步骤' }]
    const withOther = chipCost(options, true)
    expect(withOther).toBeCloseTo(7.9 + 0.5 + 96 / 11.5, 2)
    // The input is the difference between "fits" and "wraps" for real cards.
    expect(withOther - chipCost(options, false)).toBeGreaterThan(8)
  })
})

describe('controlEmFromCardWidth', () => {
  it('derives the column from the measured card, not a constant', () => {
    // (672 - 32) * 0.52 / 11.5
    expect(controlEmFromCardWidth(672)).toBeCloseTo(28.94, 2)
  })

  it('shrinks with the card so a narrow window stops over-promising', () => {
    expect(controlEmFromCardWidth(440)!).toBeCloseTo(18.45, 2)
    expect(controlEmFromCardWidth(440)!).toBeLessThan(controlEmFromCardWidth(672)!)
  })

  it('returns null when there is no usable width yet', () => {
    expect(controlEmFromCardWidth(0)).toBeNull()
    expect(controlEmFromCardWidth(-10)).toBeNull()
    expect(controlEmFromCardWidth(Number.NaN)).toBeNull()
    // Narrower than the row padding: nothing left to lay out in.
    expect(controlEmFromCardWidth(20)).toBe(0)
  })

  it('derives the full row width from the measured card', () => {
    expect(rowEmFromCardWidth(672)).toBeCloseTo(640 / 11.5, 2)
    expect(rowEmFromCardWidth(0)).toBeNull()
  })
})

describe('labelCostEm', () => {
  it('scales the title from its 12.5px font into chip em', () => {
    expect(labelCostEm({ title: '中文' })).toBeCloseTo((2 * 12.5) / 11.5, 2)
  })

  it('includes id, detail and their gaps', () => {
    const cost = labelCostEm({ id: 'Q1', title: '中文', detailLabel: '详情' })
    expect(cost).toBeCloseTo(
      textEm('Q1') * (10 / 11.5) + (2 * 12.5) / 11.5 + (2 * 11) / 11.5 + (2 * 8) / 11.5,
      2
    )
  })
})

describe('isInlineQuestion', () => {
  const measured = controlEmFromCardWidth(672)!

  it('drops a real two-option card to stacked rows once "other" is counted', () => {
    // The card from the bug report: 21.9em of chips looks like it fits 26em,
    // but the "other" input pushes the real need to ~30.8em against ~28.9em.
    const q = question({
      options: [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }]
    })
    expect(chipCost(q.options, false)).toBeLessThan(DEFAULT_CONTROL_EM)
    expect(isInlineQuestion(q, { controlEm: measured, completedLabels: null })).toBe(false)
  })

  it('keeps short options on one line', () => {
    const q = question({ options: [{ label: '允许' }, { label: '仅步骤' }] })
    expect(isInlineQuestion(q, { controlEm: measured, completedLabels: null })).toBe(true)
  })

  it('stacks four short options that no longer fit', () => {
    const q = question({
      options: [
        { label: '上传材料' },
        { label: '补充信息' },
        { label: '选项决策' },
        { label: '提醒' }
      ]
    })
    expect(isInlineQuestion(q, { controlEm: measured, completedLabels: null })).toBe(false)
  })

  it('gives a narrow card a stricter budget than a wide one', () => {
    const q = question({ options: [{ label: '允许' }, { label: '仅步骤' }] })
    const wide = isInlineQuestion(q, { controlEm: controlEmFromCardWidth(672)!, completedLabels: null })
    const narrow = isInlineQuestion(q, { controlEm: controlEmFromCardWidth(360)!, completedLabels: null })
    expect(wide).toBe(true)
    expect(narrow).toBe(false)
  })

  it('stacks the controls when a long title + detail would be squeezed', () => {
    const q = question({
      title: '住宿发票：石嘉伟、彭钊、李康、庄国兵 2026-12-16—2026-12-20',
      detail: '查看明细',
      options: [{ label: '上传住宿发票' }, { label: '没有发票的原因' }]
    })
    // Regression: counting `—` as narrow made this exact card look 0.1em
    // short of the limit, so it stayed inline and wrapped「详情」onto line 2.
    expect(
      isInlineQuestion(q, {
        controlEm: controlEmFromCardWidth(672)!,
        rowWidthEm: rowEmFromCardWidth(672)!,
        labelEm: labelCostEm({ id: 'Q1', title: q.title, detailLabel: '详情' }),
        completedLabels: null
      })
    ).toBe(false)
  })

  it('keeps short title + short options inline when both columns fit', () => {
    const q = question({
      title: '补贴申请',
      options: [{ label: '申请' }, { label: '不申请' }]
    })
    expect(
      isInlineQuestion(q, {
        controlEm: controlEmFromCardWidth(672)!,
        rowWidthEm: rowEmFromCardWidth(672)!,
        labelEm: labelCostEm({ id: 'Q1', title: q.title, detailLabel: '详情' }),
        completedLabels: null
      })
    ).toBe(true)
  })

  it('always inlines non-enum kinds, which have a single fixed control', () => {
    for (const kind of ['boolean', 'string', 'number', 'date'] as const) {
      expect(isInlineQuestion(question({ kind }), { controlEm: 4, completedLabels: null })).toBe(true)
    }
  })

  it('measures recorded answers instead of options when read-only', () => {
    const q = question({ options: [{ label: '允许' }, { label: '仅步骤' }] })
    // Empty answer list keeps the row compact.
    expect(isInlineQuestion(q, { controlEm: measured, completedLabels: [] })).toBe(true)
    // A long recorded answer drops to its own row.
    expect(
      isInlineQuestion(q, { controlEm: measured, completedLabels: ['仅保存签字意见，不送审，退回补材料后重新提交'] })
    ).toBe(false)
  })

  it('leaves no case where the claim is "fits" but the row wraps', () => {
    // Every combination must agree with a direct pixel comparison.
    const sets = [
      [{ label: 'A' }, { label: 'B' }],
      [{ label: '允许' }, { label: '仅步骤' }],
      [{ label: '就这么办，我退出重开' }, { label: '先别改，我再想想' }],
      [{ label: 'Postgres（共享服务器）' }, { label: 'SQLite（本地文件）' }]
    ]
    for (const width of [672, 600, 520, 440]) {
      const em = controlEmFromCardWidth(width)!
      for (const options of sets) {
        for (const allowOther of [false, true]) {
          const q = question({ options, allowOther })
          const inline = isInlineQuestion(q, { controlEm: em, completedLabels: null })
          const needed = chipCost(options, allowOther)
          // One line is only claimed when the chips truly fit the column.
          if (inline) expect(needed).toBeLessThanOrEqual(em)
        }
      }
    }
  })
})
