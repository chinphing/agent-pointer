// @vitest-environment node
//
// Pin the composer "+" add-menu wiring without mounting Composer.
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'

function source(path: string): string {
  return readFileSync(new URL(path, import.meta.url), 'utf8')
}

describe('composer add menu', () => {
  const composer = source('./Composer.vue')
  const menu = source('./ComposerAddMenu.vue')
  const chip = source('./SummonChip.vue')
  const api = source('../../lib/api.ts')
  const web = source('../../lib/web.ts')
  const tauri = source('../../lib/tauri.ts')

  it('uses the "+" menu as the only upload entry and keeps the picker wiring', () => {
    expect(composer).toContain('openAttachmentPicker')
    expect(composer).not.toContain('<Paperclip')
    expect(composer).toContain('<Plus')
    expect(composer).toContain('toggleAddMenu')
    expect(composer).toContain('data-composer-add-root')
    expect(menu).toContain("t('chat.addMenuUploadFile')")
    expect(menu).toContain("emit('uploadFile')")
  })

  it('renders the add menu and summon chips in the attachment chip row', () => {
    expect(composer).toContain('<ComposerAddMenu')
    expect(composer).toContain('v-if="composerAttachments.length || hasSummonChips"')
    expect(composer).toContain('<SummonChip')
    expect(composer).toContain('removeSummonSkill')
    expect(composer).toContain('removeSummonExpert')
  })

  it('menu exposes the four top-level entries and lists skills / experts', () => {
    expect(menu).toContain("t('chat.addMenuUploadFile')")
    expect(menu).toContain("t('chat.addMenuSkills')")
    expect(menu).toContain("t('chat.addMenuExperts')")
    expect(menu).toContain("t('chat.addMenuConnectors')")
    expect(menu).toContain("t('chat.addMenuLoadMore')")
    expect(menu).toContain('@scroll.passive="onListScroll"')
    expect(menu).toContain('filterSummonItems')
    expect(menu).toContain('buildSummonEntries')
    expect(menu).toContain('sortSummonEntriesByRecent')
    expect(menu).toContain('paginateSummonItems')
    expect(menu).toContain('showExperts')
  })

  it('chip renders avatar/initial, label and a remove button', () => {
    expect(chip).toContain('Sparkles')
    expect(chip).toContain('skillAvatarInitial')
    expect(chip).toContain('avatarSrc')
    expect(chip).toContain("t('chat.addMenuRemove')")
    expect(chip).toContain("emit('remove')")
  })

  it('menu supports keyboard selection, escape and showing all on no match', () => {
    expect(composer).toContain('selectFirstVisible')
    expect(composer).toContain('isSearchActive')
    expect(menu).toContain('selectFirstVisible')
    expect(menu).toContain('isSearchActive')
    expect(menu).toContain("t('chat.addMenuShowAll')")
  })

  it('offers an in-panel search field for the skill and expert flyouts', () => {
    expect(menu).toContain('searchInputRef')
    expect(menu).toContain('onSearchInput')
    expect(menu).toContain("t('chat.addMenuSearchExperts')")
    expect(menu).toContain("t('chat.addMenuSearchSkills')")
    expect(menu).toContain(':placeholder="searchPlaceholder"')
  })

  it('keeps the searchable flyout at a stable height aligned with the left panel', () => {
    expect(menu).toContain('FLYOUT_HEIGHT_PX')
    expect(menu).toContain('leftPanelRef')
    expect(menu).toContain('leftPanelHeight')
    expect(menu).toContain('flyoutStyle')
    expect(menu).toContain(':style="flyoutStyle"')
    expect(menu).toContain("kindFilter.value === 'connector'")
  })

  it('keeps the upward menu below the chat topbar and uses compact list avatars', () => {
    expect(menu).toContain('topLimit')
    expect(menu).toContain(".querySelector('.chat-topbar')")
    expect(menu).toContain('h-5 w-5 shrink-0 rounded-full object-cover')
    expect(menu).not.toContain('h-7 w-7')
  })

  it('syncs summons with the conversation API on both web and tauri', () => {
    expect(api).toContain('getConversationSummons')
    expect(api).toContain('setConversationSummons')
    expect(web).toContain('/summons')
    expect(web).toContain("method: 'PUT'")
    expect(tauri).toContain("'get_conversation_summons'")
    expect(tauri).toContain("'set_conversation_summons'")
    expect(composer).toContain('getConversationSummons')
    expect(composer).toContain('setConversationSummons')
    expect(composer).toContain('ensureSummonsSavedForSend')
  })
})
