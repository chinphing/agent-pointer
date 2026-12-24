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
    expect(menu).toContain('selectFirstVisible')
    expect(menu).toContain("t('chat.addMenuShowAll')")
  })

  it('keeps add-menu search local to the menu and decoupled from the composer draft', () => {
    // 菜单不再接收聊天输入框内容，选中菜单项也不会清空草稿
    expect(composer).not.toContain(':query="composerText"')
    expect(composer).not.toContain('isSearchActive')
    expect(composer).not.toContain('consumeAddMenuSearchQuery')
    expect(menu).not.toContain('props.query')
    expect(menu).not.toContain('hasComposerQuery')
    expect(menu).not.toContain('searchEdited')
    expect(menu).not.toContain('isSearchActive')
    // 搜索词初始为空，只由面板搜索框维护
    expect(menu).toContain("const searchQuery = ref('')")
    // 打开菜单默认展示最近使用，不受输入框草稿影响
    expect(menu).toContain('v-if="recentEntries.length"')
    // 只有进入具体板块才显示可搜索面板
    expect(menu).toContain('const showFlyout = computed(() => kindFilter.value !== \'all\')')
    // 切换板块时清空上一个板块的搜索词
    const enterIdx = menu.indexOf('function enterKind')
    const enterBody = menu.slice(enterIdx, menu.indexOf('function selectKind', enterIdx))
    expect(enterBody).toContain('if (kindFilter.value !== kind) {')
    expect(enterBody).toContain("searchQuery.value = ''")
    // 搜索框占位只描述当前板块，不再兜底全量搜索
    expect(menu).not.toContain("t('chat.addMenuSearchAll')")
    // 专家提示词只在输入框为空时预填
    expect(composer).toContain('if (next && !composerText.value.trim()) {')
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

  it('lists connectors in the connector panel with search, status, toggle and empty state', () => {
    expect(composer).toContain('listConnectors')
    expect(composer).toContain('enableConnector')
    expect(composer).toContain('disableConnector')
    expect(composer).toContain('ensureConnectorsLoaded')
    expect(composer).toContain(':connectors="connectors"')
    expect(composer).toContain('@toggle-connector="onAddMenuToggleConnector"')
    expect(menu).toContain("t('chat.addMenuSearchConnectors')")
    expect(menu).toContain('buildConnectorEntries')
    expect(menu).toContain('filteredConnectors')
    expect(menu).toContain('pagedConnectors')
    expect(menu).toContain('onConnectorClick')
    expect(menu).toContain('connectorStatusLabel')
    expect(menu).toContain("emit('toggleConnector'")
    expect(menu).toContain("t('chat.addMenuConnectorConnected')")
    expect(menu).toContain("t('chat.addMenuConnectorNeedsAuth')")
    expect(menu).toContain("t('chat.addMenuNoConnectors')")
    expect(menu).toContain("t('chat.addMenuNoConnectorsEmpty')")
    expect(menu).toContain("t('chat.addMenuManageConnectors')")
    expect(menu).toContain("emit('openConnectors')")
  })

  it('authorizes connectors directly from the menu instead of jumping to settings', () => {
    expect(menu).toContain("emit('authorizeConnector', c.connectorId)")
    expect(menu).toContain('connectorAuthPending')
    expect(menu).toContain('isConnectorAuthorizing')
    expect(menu).toContain("t('chat.addMenuConnectorAuthorizing')")
    expect(menu).toContain("t('chat.addMenuConnectorInstalling')")
    expect(menu).toContain('connectorAuthPhase')
    expect(menu).toContain('connectorAuthPending?.[c.connectorId] === true')
    // 授权中禁用该行，但不影响其他连接器
    expect(menu).toContain('isConnectorBusy(c)')
    expect(menu).toContain(':disabled="isConnectorBusy(entry.connector)"')
    // 授权动作不再 emit openConnectors（设置页只由「管理连接器与授权」打开）
    const clickIdx = menu.indexOf('function onConnectorClick')
    const clickBody = menu.slice(clickIdx, menu.indexOf('function showAll', clickIdx))
    expect(clickBody).toContain("emit('authorizeConnector'")
    expect(clickBody).not.toContain("emit('openConnectors')")
    expect(composer).toContain('createConnectorAuthRunner')
    expect(composer).toContain('authorizeConnector')
    expect(composer).toContain('connectorCliInstall')
    expect(composer).toContain('connectorCliAuth')
    expect(composer).toContain('connectorCliStatus')
    expect(composer).toContain('openExternalUrl')
    expect(composer).toContain(':connector-auth-pending="connectorAuthPending"')
    expect(composer).toContain(':connector-auth-phase="connectorAuthPhase"')
    expect(composer).toContain('@authorize-connector="onAddMenuAuthorizeConnector"')
    expect(composer).toContain('connectorAuthRunner.dispose()')
    expect(composer).toContain("openSettings?.('connectors')")
  })

  it('keeps the upward menu below the chat topbar and uses compact list avatars', () => {
    expect(menu).toContain('topLimit')
    expect(menu).toContain(".querySelector('.chat-topbar')")
    expect(menu).toContain('h-5 w-5 shrink-0 rounded-full object-cover')
    expect(menu).not.toContain('h-7 w-7')
  })

  it('preheats the expert catalog once login is ready and dedupes concurrent loads', () => {
    // 预热：登录态就绪即开始加载专家目录，首次打开加号菜单即可显示专家最近记录
    expect(composer).toContain('watch(\n  needsPlatformLogin,')
    expect(composer).toContain('if (!needsLogin) void ensureExpertsLoaded()')
    // 并发去重：预热与打开菜单同时触发时复用在途 promise
    expect(composer).toContain('if (expertsLoadPromise) return expertsLoadPromise')
    // 失败（如登录前的 401）不置 expertsLoaded，后续仍可重试
    const start = composer.indexOf('function ensureExpertsLoaded')
    const body = composer.slice(start, composer.indexOf('async function ensureConnectorsLoaded', start))
    const catchAt = body.indexOf('} catch')
    expect(catchAt).toBeGreaterThan(0)
    expect(body.slice(0, catchAt)).toContain('expertsLoaded.value = true')
    expect(body.slice(catchAt)).not.toContain('expertsLoaded.value = true')
  })

  it('renders connector rows with the shared glyph and connector avatar', () => {
    expect(menu).toContain("import PanelGlyph from '../settings/PanelGlyph.vue'")
    expect(menu).toContain('connectorAvatarSrc')
    expect(menu).toContain('size="xs"')
    expect(menu).toContain(
      ':src="connectorAvatarSrc(entry.connector.connectorId, entry.connector.avatar)"'
    )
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
