import { describe, expect, it } from 'vitest'
import { parseMarkdown } from './markdownConfig'

describe('markdown paragraph hierarchy', () => {
  it('marks a lone bold paragraph as a section title', () => {
    const html = parseMarkdown('**簇 A：住宿费入行口径**')
    expect(html).toContain('<p class="md-section-title"><strong>簇 A：住宿费入行口径</strong></p>')
  })

  it('splits **lead** — body onto its own lead line', () => {
    const html = parseMarkdown('**A1. 842668 曾燕** — 归档住宿=900')
    expect(html).toContain('<span class="md-lead"><strong>A1. 842668 曾燕</strong></span>')
    expect(html).toContain('— 归档住宿=900')
    expect(html).not.toContain('md-section-title')
  })

  it('keeps an inline bold label on the same line', () => {
    const html = parseMarkdown('**口径提醒：** 所有金额差 = detail_1')
    expect(html).toContain('<p><strong>口径提醒：</strong> 所有金额差 = detail_1</p>')
    expect(html).not.toContain('md-lead')
    expect(html).not.toContain('md-section-title')
  })

  it('keeps a colon-only tail with its bold title', () => {
    // `**调整情况**：` 后面没有正文（正文在下面的列表里）。`.md-lead` 是
    // `display: block`，按 lead 渲染会把冒号挤到单独一行。
    const html = parseMarkdown('**调整情况**：\n- ✅ 补贴天数已改为2天')
    expect(html).toContain('<p class="md-section-title"><strong>调整情况</strong>：</p>')
    expect(html).not.toContain('md-lead')
  })

  it('keeps a dash-only tail with its bold title', () => {
    const html = parseMarkdown('**备注** —\n- 明细见附件')
    expect(html).toContain('md-section-title')
    expect(html).not.toContain('md-lead')
  })

  it('still splits a lead that has body text', () => {
    const html = parseMarkdown('**结论**：这是一段正文')
    expect(html).toContain('<span class="md-lead"><strong>结论</strong></span>')
    expect(html).not.toContain('md-section-title')
  })

  it('does not lift mid-sentence bold', () => {
    const html = parseMarkdown('短回复里的 **中间加粗** 不应拆行。')
    expect(html).toContain('<p>短回复里的 <strong>中间加粗</strong> 不应拆行。</p>')
    expect(html).not.toContain('md-lead')
  })
})
