// 侧边栏会话右键菜单要拖进 Tauri invoke 与整个 chat store，这里在 SFC 层面钉住结构。
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

const sfc = readFileSync(new URL('./AppShell.vue', import.meta.url), 'utf8')

/** 会话右键菜单里「显示文件位置」那一项（含按钮体，文案在插槽里）。 */
function revealMenuItem(): string | null {
  const match = sfc.match(
    /<button\b[^>]*@click="onConversationMenuRevealWorkspace"[\s\S]*?<\/button>/
  )
  return match ? match[0] : null
}

describe('侧边栏会话菜单「显示文件位置」', () => {
  it('只在桌面端渲染，网页端不出现', () => {
    const item = revealMenuItem()
    expect(item).not.toBeNull()
    expect(item).toContain('v-if="isTauriRuntime()"')
    expect(item).toContain("t('shell.revealInFinder')")
  })

  it('网页端不再「点了才弹提示」', () => {
    // 以前是显示菜单项 + toast 拦下；现在整项不渲染，toast 分支和文案都删掉了。
    expect(sfc).not.toContain('revealUnsupportedWeb')
    expect(sfc).not.toMatch(/if \(!isTauriRuntime\(\)\) \{\s*chat\.showUiToast/)
  })
})
