import { describe, expect, it } from 'vitest'
import { classifyDiffLine, diffFenceHtml, isDiffFenceLang } from './markdownDiff'
import { parseMarkdown } from './markdownConfig'

const SAMPLE = [
  'diff --git a/src/foo.ts b/src/foo.ts',
  'index 1a2b3c4..5d6e7f8 100644',
  '--- a/src/foo.ts',
  '+++ b/src/foo.ts',
  '@@ -1,3 +1,4 @@',
  ' const keep = 1',
  '-const gone = 2',
  '+const added = 2',
  '+const alsoAdded = 3'
].join('\n')

describe('classifyDiffLine', () => {
  it('reads the leading character, headers first', () => {
    expect(classifyDiffLine('@@ -1,3 +1,4 @@')).toBe('hunk')
    expect(classifyDiffLine('--- a/src/foo.ts')).toBe('meta')
    expect(classifyDiffLine('+++ b/src/foo.ts')).toBe('meta')
    expect(classifyDiffLine('diff --git a/x b/x')).toBe('meta')
    expect(classifyDiffLine('index 1a2b..3c4d 100644')).toBe('meta')
    expect(classifyDiffLine('+const added = 2')).toBe('add')
    expect(classifyDiffLine('-const gone = 2')).toBe('del')
    expect(classifyDiffLine(' const keep = 1')).toBe('context')
    expect(classifyDiffLine('')).toBe('context')
  })

  it('does not mistake a removed line for a file header', () => {
    // 删掉的一行以 `-- ` 开头时是 `--- x`，只有带空格的 `--- ` 才算文件头。
    expect(classifyDiffLine('--no-verify')).toBe('del')
  })
})

describe('diffFenceHtml', () => {
  it('colours every row by kind and keeps the prefixes', () => {
    const html = diffFenceHtml(`${SAMPLE}\n`)
    expect(html).toContain('class="code-block diff-block"')
    expect(html).toContain('class="diff-line diff-hunk">@@ -1,3 +1,4 @@')
    expect(html).toContain('class="diff-line diff-meta">--- a/src/foo.ts')
    expect(html).toContain('class="diff-line diff-add">+const added = 2')
    expect(html).toContain('class="diff-line diff-del">-const gone = 2')
    expect(html).toContain('class="diff-line diff-context"> const keep = 1')
    // 行间保留换行符，复制出来的仍是合法 patch。
    expect(html).toContain('</span>\n<span')
  })

  it('escapes markup instead of injecting it', () => {
    const html = diffFenceHtml('+<img src=x onerror=alert(1)>\n')
    expect(html).not.toContain('<img')
    expect(html).toContain('&lt;img')
  })

  it('keeps an empty row as its own block', () => {
    const html = diffFenceHtml('+a\n\n+b\n')
    expect(html).toContain('class="diff-line diff-context"></span>')
  })

  it('renders nothing for an empty body', () => {
    expect(diffFenceHtml('\n')).toBe('')
  })
})

describe('diff fence in markdown', () => {
  it('routes ```diff to the diff renderer', () => {
    const html = parseMarkdown('```diff\n' + SAMPLE + '\n```\n')
    expect(html).toContain('diff-block')
    expect(html).toContain('diff-add')
    // 不再走通用 tokenizer。
    expect(html).not.toContain('token-keyword')
  })

  it('leaves other fences on the generic tokenizer', () => {
    // 语言不参与判断，`- item` 只是普通 YAML 文本，不能被染成删除行。
    const html = parseMarkdown('```yaml\n- item\n+key: 1\n```\n')
    expect(html).not.toContain('diff-del')
    expect(html).not.toContain('diff-add')
    expect(html).toContain('code-block')
  })

  it('accepts the patch / udiff aliases', () => {
    expect(isDiffFenceLang('diff')).toBe(true)
    expect(isDiffFenceLang(' PATCH ')).toBe(true)
    expect(isDiffFenceLang('udiff')).toBe(true)
    expect(isDiffFenceLang('yaml')).toBe(false)
  })
})
