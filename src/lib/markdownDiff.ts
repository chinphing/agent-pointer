/**
 * ```diff fence: a unified diff, coloured per line.
 *
 * Deliberately **not** routed through `highlightCodeFenceHtml`: that tokenizer is
 * line-local and language-blind, so a leading `-` would paint every YAML list
 * item as a deletion. Here the fence language is the gate and the leading
 * character is the whole classification.
 *
 * The prefix characters stay in the text, so copying the block still yields a
 * patch `git apply` accepts.
 */
export const DIFF_FENCE_LANGS = new Set(['diff', 'patch', 'udiff'])

export function isDiffFenceLang(lang: string): boolean {
  return DIFF_FENCE_LANGS.has(lang.trim().toLowerCase())
}

export type DiffLineKind = 'add' | 'del' | 'hunk' | 'meta' | 'context'

/** Git's own header lines — everything that is not a change or a context row. */
const META_PATTERN =
  /^(diff --git |index |new file mode |deleted file mode |old mode |new mode |similarity index |dissimilarity index |rename from |rename to |copy from |copy to |Binary files |GIT binary patch)/

export function classifyDiffLine(line: string): DiffLineKind {
  if (line.startsWith('@@')) return 'hunk'
  // `---` / `+++` 是文件头，必须先于增删行判断。
  if (/^(---|\+\+\+) /.test(line)) return 'meta'
  if (META_PATTERN.test(line)) return 'meta'
  if (line.startsWith('+')) return 'add'
  if (line.startsWith('-')) return 'del'
  return 'context'
}

function escapeHtml(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')
}

export function diffFenceHtml(raw: string): string {
  const body = raw.replace(/\n$/, '')
  if (!body.trim()) return ''
  // 行与行之间保留 `\n`：复制按钮读的是 `code.textContent`，靠它还原换行；
  // 渲染上由 `.diff-line { display: block }` 接管，`code` 上的 `white-space:
  // normal` 把这两个换行符塌掉，不会多出空行。
  const lines = body
    .split('\n')
    .map(line => `<span class="diff-line diff-${classifyDiffLine(line)}">${escapeHtml(line)}</span>`)
    .join('\n')
  return (
    '<div class="code-block diff-block">' +
    '<div class="fence-block-lang">diff</div>' +
    `<pre><code class="diff-code">${lines}</code></pre>` +
    '</div>\n'
  )
}
