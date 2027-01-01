import type { AskUserOption, AskUserQuestion } from './askUser'

/**
 * Layout budget for the compact `ask_user` row: the question label sits on the
 * left, the controls on the right, and the controls only stay on that line
 * while the whole option set still fits the column they are given.
 *
 * The column width is measured at runtime (`controlEmFromCardWidth`) instead of
 * being pinned to a constant. A constant can only be right for one card width:
 * `26em` holds at 672px (`max-w-2xl`) but over-estimates by 7.6em at 440px, so
 * a narrow window used to claim "fits on one line" and then let `flex-wrap`
 * break the chips across two ragged lines.
 */

/** Every compact control renders at `text-[11.5px]`; that is our `em`. */
export const CHIP_FONT_PX = 11.5

/**
 * `px-2` on both sides of a chip = 16px, plus the 1px outline that makes an
 * unselected chip read as clickable = 18px. Budget 1.7em (19.55px) so the
 * border never flips a row from one line to two.
 */
const CHIP_PADDING_EM = 1.7

/** `gap-1.5` between chips = 6px. */
const GAP_EM = 0.5

/** `w-24` on the "other" input = 96px. It sits in the same flex row. */
const OTHER_INPUT_EM = 96 / CHIP_FONT_PX

/** `.ask-card-row` carries `px-4`, so 32px of the card width is padding. */
const ROW_PADDING_PX = 32

/** The control column is `max-w-[52%]` of the row's content width. */
const CONTROL_RATIO = 0.52

/** `gap-4` between the label column and the control column = 16px. */
const ROW_GAP_EM = 16 / CHIP_FONT_PX

/** Label typography / spacing, in the chip font's em. */
const TITLE_FONT_PX = 12.5
const DETAIL_FONT_PX = 11
const ID_FONT_PX = 10
const LABEL_GAP_PX = 8

/**
 * Fallback used before the first measurement lands (and in test environments
 * that do not lay out, where `clientWidth` stays 0). Matches the value this
 * component used before measuring was possible.
 */
export const DEFAULT_CONTROL_EM = 26

/**
 * Full-width CJK ranges. A CJK glyph is about twice an ASCII one, so an
 * aggregate character count would misjudge mixed-script labels. Dashes and
 * ellipsis (`—`, `…`) are full-width too; counting them as narrow left a
 * borderline title 1–2px over budget, and the detail toggle wrapped.
 */
const WIDE_CHAR =
  /[\u1100-\u11ff\u2010-\u2015\u2026\u2e80-\u9fff\ua960-\ua97f\uac00-\ud7ff\uf900-\ufaff\ufe30-\ufe4f\uff00-\uff60\uffe0-\uffe6]/

/** Rendered width of `text`, in `em` of the chip font. */
export function textEm(text: string): number {
  let total = 0
  for (const char of text) {
    total += WIDE_CHAR.test(char) ? 1 : 0.56
  }
  return total
}

/**
 * Width the whole option set needs, in `em`.
 *
 * `allowOther` must be included: the "other" input is a sibling in the same
 * flex row, but it is not part of `options[]`. Leaving it out made the check
 * under-count by ~8.9em (input + its gap) — enough to declare "one line" for a
 * set that then wrapped, which is exactly the ragged two-line layout this
 * guards against.
 */
export function chipCost(options: AskUserOption[], allowOther = false): number {
  if (options.length === 0) return 0
  const chips = options.reduce((sum, option) => sum + textEm(option.label) + CHIP_PADDING_EM, 0)
  const gaps = GAP_EM * (options.length - 1)
  const other = allowOther ? GAP_EM + OTHER_INPUT_EM : 0
  return chips + gaps + other
}

/**
 * Row content width in `em` for a measured card, or `null` when the card has
 * no usable width yet (first frame, hidden tab, layout-less test env).
 */
export function rowEmFromCardWidth(cardWidthPx: number): number | null {
  if (!Number.isFinite(cardWidthPx) || cardWidthPx <= 0) return null
  const rowWidth = Math.max(0, cardWidthPx - ROW_PADDING_PX)
  return rowWidth / CHIP_FONT_PX
}

/**
 * Control-column width in `em` for a measured card, or `null` when the card has
 * no usable width yet (first frame, hidden tab, layout-less test env).
 */
export function controlEmFromCardWidth(cardWidthPx: number): number | null {
  const rowEm = rowEmFromCardWidth(cardWidthPx)
  return rowEm === null ? null : rowEm * CONTROL_RATIO
}

export interface QuestionLabel {
  title: string
  id?: string | null
  detailLabel?: string | null
}

/**
 * Single-line width of the left label column (id + title + detail toggle), in
 * chip-font `em`. The label uses its own font sizes, so each part is scaled
 * from `textEm` (which is based on the 11.5px chip font).
 */
export function labelCostEm(label: QuestionLabel): number {
  const parts: number[] = []
  if (label.id) parts.push(textEm(label.id) * (ID_FONT_PX / CHIP_FONT_PX))
  parts.push(textEm(label.title) * (TITLE_FONT_PX / CHIP_FONT_PX))
  if (label.detailLabel) {
    parts.push(textEm(label.detailLabel) * (DETAIL_FONT_PX / CHIP_FONT_PX))
  }
  const gaps = (LABEL_GAP_PX / CHIP_FONT_PX) * Math.max(0, parts.length - 1)
  return parts.reduce((sum, part) => sum + part, 0) + gaps
}

export interface InlineContext {
  /** Available control-column width in `em`. */
  controlEm: number
  /** Row content width in `em`; enables the label-side budget check. */
  rowWidthEm?: number
  /** Width needed by the question label in `em` (see `labelCostEm`). */
  labelEm?: number
  /**
   * Labels of the recorded answers when the card is read-only, or `null` while
   * it is still editable. A read-only answer never truncates, so a long one
   * drops to its own row.
   */
  completedLabels: string[] | null
}

function labelFitsInline(ctx: InlineContext, controlCost: number): boolean {
  if (ctx.rowWidthEm === undefined || ctx.labelEm === undefined) return true
  return ctx.labelEm + ROW_GAP_EM + controlCost <= ctx.rowWidthEm
}

/** One line when the whole control set fits the column, otherwise stacked rows. */
export function isInlineQuestion(question: AskUserQuestion, ctx: InlineContext): boolean {
  if (ctx.completedLabels) {
    if (ctx.completedLabels.length === 0) return true
    const cost = ctx.completedLabels.reduce(
      (sum, label) => sum + textEm(label) + CHIP_PADDING_EM,
      0
    )
    if (cost > ctx.controlEm / 2) return false
    return labelFitsInline(ctx, cost)
  }
  if (question.kind !== 'enum' && question.kind !== 'boolean') return true
  const cost = chipCost(question.options, question.allowOther)
  if (cost > ctx.controlEm) return false
  return labelFitsInline(ctx, cost)
}
