// @vitest-environment node
//
// Small wiring pins for the composer surfaces shared with other containers
// (settings-panel composers, cron job composer): configurable add-menu shell and
// conversation-aware attachment video previews.
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

function source(path: string): string {
  return readFileSync(new URL(path, import.meta.url), 'utf8')
}

describe('shared composer surfaces', () => {
  const menu = source('./ComposerAddMenu.vue')
  const composer = source('./Composer.vue')
  const chip = source('./AttachmentChip.vue')

  it('add menu resolves its shell from containerRef or a configurable selector, defaulting to .composer-shell', () => {
    expect(menu).toContain('containerRef?: HTMLElement | null')
    expect(menu).toContain('shellSelector?: string')
    expect(menu).toContain("shellSelector: '.composer-shell'")
    expect(menu).toContain('function resolveShell()')
    expect(menu).toContain('if (props.containerRef) return props.containerRef')
    // updateMaxHeight 与 onMounted 的 ResizeObserver 都走同一个 resolveShell
    expect(menu.match(/const shell = resolveShell\(\)/g)?.length).toBe(2)
    expect(menu).not.toContain("menuRef.value?.closest('.composer-shell')")
  })

  it('attachment chip forwards the conversation id to video preview resolution', () => {
    expect(chip).toContain('conversationId?: string')
    expect(chip).toContain('resolveVideoPreviewUrl(att, props.conversationId)')
    expect(composer).toContain(':conversation-id="chat.current?.id"')
  })
})
