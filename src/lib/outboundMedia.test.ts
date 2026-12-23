import { describe, expect, it } from 'vitest'
import {
  extractOutboundMediaPaths,
  splitAttachmentIdQuery,
  stripOutboundMediaMarkers
} from './outboundMedia'

describe('outboundMedia attachmentId', () => {
  it('splits attachmentId query', () => {
    expect(splitAttachmentIdQuery('/tmp/a.xlsx?attachmentId=abc123abc123')).toEqual({
      path: '/tmp/a.xlsx',
      attachmentId: 'abc123abc123'
    })
  })

  it('strips MEDIA lines including attachmentId for display', () => {
    const text = [
      'v2 线索池已导出：',
      '',
      'MEDIA:Tanzania_音响客户线索池_v2.xlsx?attachmentId=9f2f0b9a8b7c'
    ].join('\n')
    expect(stripOutboundMediaMarkers(text)).toBe('v2 线索池已导出：')
  })

  it('extracts path without query', () => {
    expect(
      extractOutboundMediaPaths('MEDIA:/tmp/a.xlsx?attachmentId=abc123abc123')
    ).toEqual(['/tmp/a.xlsx'])
  })
})

describe('outboundMedia 带空格路径的剥离', () => {
  // 真实会话里的一条 assistant 文本：模型把 MEDIA 写在围栏开行上。
  const REAL_FENCED_TAIL = [
    '```MEDIA:/Users/starliu/Library/Application Support/PointerApp/session-sandboxes/1530c681-176d-40ca-84b4-a90a34312628/pointer-digital-employee.html',
    '```',
    '',
    '```MEDIA:/Users/starliu/Library/Application Support/PointerApp/session-sandboxes/1530c681-176d-40ca-84b4-a90a34312628/Pointer数字员工座.pdf',
    '``` [attachment document 150827e448b7_pointer-digital-employee.html] [attachment document d406e58e3f98_Pointer数字员工座.pdf]'
  ]

  it('drops a whole MEDIA line whose path has spaces', () => {
    const out = stripOutboundMediaMarkers(
      '已生成。\nMEDIA:/Users/a/Library/Application Support/PointerApp/a.html'
    )
    expect(out).toBe('已生成。')
    expect(out).not.toContain('Support')
  })

  it('drops a fence-wrapped MEDIA line without leaving an empty code block', () => {
    expect(stripOutboundMediaMarkers(REAL_FENCED_TAIL.join('\n'))).toBe('')
  })

  it('keeps the prose around the real fenced tail', () => {
    const out = stripOutboundMediaMarkers(['已生成两页样例。', '', ...REAL_FENCED_TAIL].join('\n'))
    expect(out).toBe('已生成两页样例。')
    expect(out).not.toContain('```')
    expect(out).not.toContain('Support')
  })

  it('drops a MEDIA line inside a multi-line fence', () => {
    const out = stripOutboundMediaMarkers(
      ['已生成。', '```', 'MEDIA:/Users/a/Library/Application Support/PointerApp/a.html', '```'].join(
        '\n'
      )
    )
    expect(out).toBe('已生成。')
    expect(out).not.toContain('```')
  })

  it('strips an inline MEDIA path with spaces and keeps the prose before it', () => {
    const out = stripOutboundMediaMarkers(
      '已生成：MEDIA:/Users/a/Library/Application Support/PointerApp/a.html'
    )
    expect(out).toBe('已生成：')
    expect(out).not.toContain('Support')
    expect(out).not.toContain('MEDIA:')
  })

  it('parses an inline path with extraction rules, so no path fragment is left behind', () => {
    // 无引号带空格路径只能整行取到结尾——抽取与剥离共用这一条规则。
    const line = '已生成：MEDIA:/Users/a/Library/Application Support/PointerApp/a.html 请查收'
    expect(extractOutboundMediaPaths(line)).toEqual([
      '/Users/a/Library/Application Support/PointerApp/a.html 请查收'
    ])
    const out = stripOutboundMediaMarkers(line)
    expect(out).toBe('已生成：')
    expect(out).not.toContain('Support')
  })

  it('strips backtick-quoted and bare pointer-media paths with spaces', () => {
    expect(
      stripOutboundMediaMarkers('MEDIA:`/Users/a/Library/Application Support/PointerApp/a.html`')
    ).toBe('')
    expect(
      stripOutboundMediaMarkers('pointer-media://Users/a/Library/Application Support/PointerApp/a.html')
    ).toBe('')
  })

  it('leaves a real code block untouched', () => {
    const text = ['代码：', '```js', 'const a = 1', '```'].join('\n')
    expect(stripOutboundMediaMarkers(text)).toBe(text)
  })

  it('keeps inline code spans that mention MEDIA markers', () => {
    const text = [
      '## 1. `present_files` 改成 `MEDIA:` 交付',
      '',
      '- 转换脚本把 `present_files(files=[...])` 改写成最终回复里的 `MEDIA:<path>` 列表。'
    ].join('\n')
    expect(stripOutboundMediaMarkers(text)).toBe(text)
    expect(extractOutboundMediaPaths(text)).toEqual([])

    const doubleTick = '说明 ``MEDIA:`` 示例'
    expect(stripOutboundMediaMarkers(doubleTick)).toBe(doubleTick)
    expect(extractOutboundMediaPaths(doubleTick)).toEqual([])
  })

  it('still strips a real inline marker after a code span', () => {
    const line = '说明 `MEDIA:`，实际交付 MEDIA:/tmp/a.png'
    expect(extractOutboundMediaPaths(line)).toEqual(['/tmp/a.png'])
    expect(stripOutboundMediaMarkers(line)).toBe('说明 `MEDIA:`，实际交付')
  })
})
