/**
 * 全仓唯一的剪贴板写入口：所有复制都走这里，不要再直接调 `navigator.clipboard`。
 *
 * 为什么是两条路：
 *
 * - **首选异步 Clipboard API**，不需要 DOM——但非安全上下文不可用、文档没有焦点会拒绝，
 *   桌面端 Tauri WebView 里这两种情况都会出现。
 * - **兜底是临时隐藏 textarea 加 `document.execCommand('copy')`**，剪贴板 API 之前的老路，
 *   在上面那些 WebView 里仍然有效；用完在 `finally` 里删掉，DOM 不留痕。
 * - **永不抛异常、只报结果**：调用方拿到 `false` 才知道要提示用户，静默失败比报错更糟。
 */

/**
 * 渲染性能 HUD 的「已复制」提示停留时长；放这里是为了和组件测试共用同一个常量。
 */
export const CLIPBOARD_FEEDBACK_MS = 1800

/** `true` 表示文本已经通过其中一条路进了剪贴板。 */
export async function writeClipboardText(text: string): Promise<boolean> {
  if (await writeViaClipboardApi(text)) return true
  return writeViaTextarea(text)
}

async function writeViaClipboardApi(text: string): Promise<boolean> {
  try {
    const clipboard = typeof navigator === 'undefined' ? undefined : navigator.clipboard
    if (!clipboard || typeof clipboard.writeText !== 'function') return false
    await clipboard.writeText(text)
    return true
  } catch {
    // 缺失（非安全上下文）或被拒（文档无焦点）：交给兜底，原因在这里不可操作。
    return false
  }
}

function writeViaTextarea(text: string): boolean {
  if (typeof document === 'undefined') return false
  const execCommand = document.execCommand
  if (typeof execCommand !== 'function') return false

  // 兜底会抢焦点：先记下当前焦点和选区，复制完原样还回去，用户看不到跳变。
  const active = document.activeElement instanceof HTMLElement ? document.activeElement : null
  const selection = typeof window === 'undefined' ? null : window.getSelection()
  const savedRanges: Range[] = []
  if (selection) {
    for (let index = 0; index < selection.rangeCount; index += 1) {
      savedRanges.push(selection.getRangeAt(index).cloneRange())
    }
  }

  const textarea = document.createElement('textarea')
  textarea.value = text
  textarea.setAttribute('readonly', '')
  textarea.setAttribute('aria-hidden', 'true')
  textarea.setAttribute('tabindex', '-1')
  // 停在屏幕外而不是 `display: none`：隐藏元素选不中，而选中才是 `execCommand('copy')` 复制的内容。
  textarea.style.position = 'fixed'
  textarea.style.top = '0'
  textarea.style.left = '-9999px'
  textarea.style.opacity = '0'
  textarea.style.pointerEvents = 'none'
  document.body.appendChild(textarea)

  try {
    textarea.select()
    textarea.setSelectionRange(0, text.length)
    return execCommand.call(document, 'copy') === true
  } catch {
    return false
  } finally {
    textarea.remove()
    restoreFocus(active, selection, savedRanges)
  }
}

/** 把焦点与选区还回兜底之前的样子；原节点已经离开文档就不碰。 */
function restoreFocus(active: HTMLElement | null, selection: Selection | null, ranges: Range[]) {
  if (active && active.isConnected) active.focus({ preventScroll: true })
  if (!selection) return
  selection.removeAllRanges()
  for (const range of ranges) {
    try {
      selection.addRange(range)
    } catch {
      // 原选区所在的节点已经不在文档里：放弃恢复，不影响复制结果。
    }
  }
}
