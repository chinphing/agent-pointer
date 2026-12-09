import { describe, expect, it } from 'vitest'
import { parseMarkdown } from './markdownConfig'
import { askHostHtml, decodeAskConfig, isAskFenceLang } from './markdownAsk'

const CARD = JSON.stringify({
  title: '差旅报销',
  questions: [{ id: 'M1', title: '经费项目', kind: 'string' }]
})

describe('ask fence', () => {
  it('recognises the fence language', () => {
    expect(isAskFenceLang('ask')).toBe(true)
    expect(isAskFenceLang(' ASK ')).toBe(true)
    expect(isAskFenceLang('ask_user')).toBe(false)
    expect(isAskFenceLang('json')).toBe(false)
  })

  it('renders a mount host, not a code block', () => {
    const html = parseMarkdown(['```ask', CARD, '```'].join('\n'))
    expect(html).toContain('class="md-ask"')
    expect(html).toContain('data-ask-config=')
    expect(html).not.toContain('code-block')
  })

  it('keeps the card between the surrounding paragraphs', () => {
    const html = parseMarkdown(['前面一段。', '', '```ask', CARD, '```', '', '后面一段。'].join('\n'))
    const host = html.indexOf('md-ask')
    expect(host).toBeGreaterThan(html.indexOf('前面一段'))
    expect(host).toBeLessThan(html.indexOf('后面一段'))
  })

  it('round-trips the payload', () => {
    const html = askHostHtml(CARD)
    const encoded = /data-ask-config="([^"]+)"/.exec(html)?.[1] ?? ''
    expect(decodeAskConfig(encoded)).toBe(CARD)
  })

  it('drops an empty fence instead of leaving a stray host', () => {
    expect(askHostHtml('   ')).toBe('')
  })
})
