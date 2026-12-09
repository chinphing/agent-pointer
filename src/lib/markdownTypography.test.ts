import { describe, expect, it } from 'vitest'
import { parseMarkdown } from './markdownConfig'

describe('markdown paragraph hierarchy', () => {
  it('marks a bold-only paragraph as a section title', () => {
    const html = parseMarkdown('**簇 A：住宿费入行口径**')
    expect(html).toContain('<p class="md-section-title"><strong>簇 A：住宿费入行口径</strong></p>')
  })

  it('keeps bold + dash body inline (bold is emphasis, not a heading)', () => {
    const html = parseMarkdown('**A1. 842668 曾燕** — 归档住宿=900')
    expect(html).toContain('<p><strong>A1. 842668 曾燕</strong> — 归档住宿=900</p>')
    expect(html).not.toContain('md-section-title')
  })

  it('keeps a trailing colon on the same line as its bold title', () => {
    // `**调整情况**：` 后面没有正文（正文在下面的列表里）——冒号必须留在同一行。
    const html = parseMarkdown('**调整情况**：\n- ✅ 补贴天数已改为2天')
    expect(html).toContain('<p><strong>调整情况</strong>：</p>')
    expect(html).not.toContain('md-section-title')
  })

  it('keeps bold + body inline when the colon has text after it', () => {
    const html = parseMarkdown('**结论**：这是一段正文')
    expect(html).toContain('<p><strong>结论</strong>：这是一段正文</p>')
    expect(html).not.toContain('md-section-title')
  })

  it('keeps an inline bold label on the same line', () => {
    const html = parseMarkdown('**口径提醒：** 所有金额差 = detail_1')
    expect(html).toContain('<p><strong>口径提醒：</strong> 所有金额差 = detail_1</p>')
    expect(html).not.toContain('md-section-title')
  })

  it('does not lift mid-sentence bold', () => {
    const html = parseMarkdown('短回复里的 **中间加粗** 不应拆行。')
    expect(html).toContain('<p>短回复里的 <strong>中间加粗</strong> 不应拆行。</p>')
    expect(html).not.toContain('md-section-title')
  })

  it('does not treat bold + plain text as a title', () => {
    const html = parseMarkdown('**结论** 无冒号也保持行内')
    expect(html).toContain('<p><strong>结论</strong> 无冒号也保持行内</p>')
    expect(html).not.toContain('md-section-title')
  })
})
