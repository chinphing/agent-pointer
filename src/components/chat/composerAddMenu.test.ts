// @vitest-environment node
//
// Pin the composer "+" add-menu wiring without mounting Composer.
import { readFileSync } from 'node:fs'
import { describe, expect, it } from 'vitest'
import {
  MENU_EDGE_GAP_PX,
  MENU_FOOTER_GAP_PX,
  MENU_INLINE_GAP_PX,
  addMenuAnchorStyle,
  addMenuMaxHeight,
  addMenuSpaces,
  chooseMenuDirection
} from '../../lib/composerAddMenuLayout'

function source(path: string): string {
  return readFileSync(new URL(path, import.meta.url), 'utf8')
}

describe('composer add menu', () => {
  const composer = source('./Composer.vue')
  const menu = source('./ComposerAddMenu.vue')
  const chip = source('./SummonChip.vue')
  const slashMenu = source('./ComposerSlashMenu.vue')
  const catalogs = source('../../composables/useSummonCatalogs.ts')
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

  it('routes the "+" button straight to the attachment picker when the add menu is disabled', () => {
    expect(composer).toContain('resolveComposerAddMenuEnabled')
    expect(composer).toContain('if (!composerAddMenuEnabled)')
    expect(composer).toContain('onAddMenuUploadFile()')
    expect(composer).toContain(
      "composerAddMenuEnabled ? t('chat.composerAdd') : t('chat.addMenuUploadFile')"
    )
  })

  it('renders the add menu and summon chips in the attachment chip row', () => {
    expect(composer).toContain('<ComposerAddMenu')
    expect(composer).toContain('v-if="composerAttachments.length || hasSummonChips"')
    expect(composer).toContain('<SummonChip')
    expect(composer).toContain('clearSummonSkill')
    expect(composer).toContain('clearSummonExpert')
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
    // 技能 chip 与设置页 / 加号菜单共用 PanelGlyph，不再走旧的 skillAvatarInitial 色块
    expect(chip).toContain("import PanelGlyph from '../settings/PanelGlyph.vue'")
    expect(chip).toContain('<PanelGlyph size="xxs"')
    expect(chip).toContain(':seed="seed || label"')
    expect(chip).toContain('avatarSrc')
    expect(chip).not.toContain('skillAvatarInitial')
    expect(chip).not.toContain('skillAvatarStyle')
    expect(chip).toContain("t('chat.addMenuRemove')")
    expect(chip).toContain("emit('remove')")
  })

  it('menu supports keyboard selection, escape and showing all on no match', () => {
    expect(composer).toContain('selectFirstVisible')
    expect(menu).toContain('selectFirstVisible')
    expect(menu).toContain("t('chat.addMenuShowAll')")
  })

  it('clears the active panel when hovering the upload-file row', () => {
    // 悬停「上传文件」时重置板块，避免技能/专家/连接器保持选中态且 flyout 不关闭
    const uploadIdx = menu.indexOf("t('chat.addMenuUploadFile')")
    const uploadStart = menu.lastIndexOf('<button', uploadIdx)
    const uploadBtn = menu.slice(uploadStart, menu.indexOf('</button>', uploadIdx))
    expect(uploadBtn).toContain('@mouseenter="resetKind"')
    expect(uploadBtn).toContain("emit('uploadFile')")
    const resetIdx = menu.indexOf('function resetKind')
    const resetBody = menu.slice(resetIdx, menu.indexOf('function showSkills', resetIdx))
    expect(resetBody).toContain("searchQuery.value = ''")
    expect(resetBody).toContain("kindFilter.value = 'all'")
    // 其他板块入口仍保持 hover 选中
    expect(menu).toContain("@mouseenter=\"selectKind('skill')\"")
    expect(menu).toContain("@mouseenter=\"selectKind('expert')\"")
    expect(menu).toContain("@mouseenter=\"selectKind('connector')\"")
  })

  it('clears the active panel when the pointer leaves the menu or enters the recent list', () => {
    // 根节点包含左侧面板与右侧 flyout：只有真正离开整个菜单才重置，左右之间移动不受影响
    const rootStart = menu.indexOf('ref="menuRef"')
    const rootTag = menu.slice(menu.lastIndexOf('<div', rootStart), menu.indexOf('>', rootStart) + 1)
    expect(rootTag).toContain('@mouseleave="resetKind"')
    // 进入「最近使用」列表也重置，避免上一个板块保持选中态
    const recentStart = menu.indexOf('class="composer-add-menu-recent')
    const recentTag = menu.slice(recentStart, menu.indexOf('>', recentStart) + 1)
    expect(recentTag).toContain('@mouseenter="resetKind"')
    // 板块行仍保持 hover 选中
    expect(menu).toContain("@mouseenter=\"selectKind('skill')\"")
    expect(menu).toContain("@mouseenter=\"selectKind('expert')\"")
    expect(menu).toContain("@mouseenter=\"selectKind('connector')\"")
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

  it('narrows the left panel and exposes mobile-only agent / mode pickers', () => {
    // 左侧面板收窄，右侧留白减少；flyout 同步收窄以适配 375px 视口
    expect(menu).toContain('.composer-add-menu-left')
    expect(menu).toContain('width: 196px;')
    expect(menu).toContain('width: min(280px, calc(100vw - 13.5rem));')
    // 移动端入口只在 md 以下显示，桌面端仍用底部工具栏的按钮
    expect(menu).toContain('md:hidden')
    expect(menu).toContain("t('chat.executionAgent')")
    expect(menu).toContain("t('chat.mode')")
    expect(menu).toContain("selectKind('agent')")
    expect(menu).toContain("selectKind('mode')")
    expect(menu).toContain("emit('selectAgent', option.id)")
    expect(menu).toContain("emit('selectMode', option.value)")
    expect(menu).toContain('agentOptions')
    expect(menu).toContain('modeOptions')
    // 面板不提供搜索框，按内容自适应高度
    expect(menu).toContain('isChoiceFlyout')
    expect(menu).toContain('v-if="!isChoiceFlyout"')
    // Composer 传入归一化选项与当前选中值，并在选择后关闭菜单
    expect(composer).toContain(':agent-options="addMenuAgentOptions"')
    expect(composer).toContain(':selected-agent-id="selectedWorkerId"')
    expect(composer).toContain(':mode-options="addMenuModeOptions"')
    expect(composer).toContain(':selected-mode="performanceMode"')
    expect(composer).toContain('@select-agent="onAddMenuSelectAgent"')
    expect(composer).toContain('@select-mode="onAddMenuSelectMode"')
    const agentIdx = composer.indexOf('function onAddMenuSelectAgent')
    const agentBody = composer.slice(
      agentIdx,
      composer.indexOf('function onAddMenuSelectMode', agentIdx)
    )
    expect(agentBody).toContain('selectWorkerAgent(agent)')
    expect(agentBody).toContain('showAddMenu.value = false')
    const modeIdx = composer.indexOf('function onAddMenuSelectMode')
    const modeBody = composer.slice(modeIdx, composer.indexOf('function onAddMenuOpenConnectors', modeIdx))
    expect(modeBody).toContain('selectMode(mode)')
    expect(modeBody).toContain('showAddMenu.value = false')
    // 桌面端底部工具栏的智能体/档位选择器保持原样
    expect(composer).toContain(
      'relative hidden min-w-0 flex-1 items-center gap-x-1.5 px-1 md:flex md:flex-nowrap'
    )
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
    // 已连接只是状态，不应把整行钉成选中态。
    expect(menu).not.toContain("isConnectorConnected(entry.connector) ? 'composer-dropdown-item-active'")
    // 对号在状态文字前面，保证各行状态文字右对齐。
    const checkIdx = menu.indexOf('<Check v-if="entry.connector.enabled"')
    const statusIdx = menu.indexOf('connectorStatusLabel(entry.connector)')
    expect(checkIdx).toBeGreaterThan(-1)
    expect(statusIdx).toBeGreaterThan(checkIdx)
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

  it('opens the token credential modal directly from the composer add menu', () => {
    expect(composer).toContain(
      "import ConnectorTokenForm from '../settings/panels/ConnectorTokenForm.vue'"
    )
    expect(composer).toContain(
      "import ConnectorDetailSummary from '../settings/panels/ConnectorDetailSummary.vue'"
    )
    expect(composer).toContain('<ConnectorDetailSummary')
    expect(composer).toContain('w-[640px] max-w-full')
    expect(composer).toContain('saveConnectorToken')
    expect(composer).toContain('tokenModalConnector')
    expect(composer).toContain('openComposerTokenModal')
    expect(composer).toContain('<ConnectorTokenForm')
    expect(composer).toContain(':show-intro="false"')
    expect(composer).toContain('@save="saveComposerToken"')
    const authorizeIdx = composer.indexOf('function onAddMenuAuthorizeConnector')
    const authorizeBody = composer.slice(
      authorizeIdx,
      composer.indexOf('async function onAddMenuInstallConnector', authorizeIdx)
    )
    expect(authorizeBody).toContain('openComposerTokenModal(target)')
    expect(authorizeBody).not.toContain("openSettings?.('connectors')")
    const installIdx = composer.indexOf('async function onAddMenuInstallConnector')
    const installBody = composer.slice(installIdx, composer.indexOf('onUnmounted(() => {', installIdx))
    expect(installBody).toContain('openComposerTokenModal(installed)')
    expect(installBody).not.toContain("openSettings?.('connectors')")
  })

  it('keeps the upward menu below the chat topbar and uses compact list avatars', () => {
    expect(menu).toContain('topLimit')
    expect(menu).toContain(".querySelector('.chat-topbar')")
    expect(menu).toContain('h-5 w-5 shrink-0 rounded-full object-cover')
    expect(menu).toContain("import PanelGlyph from '../settings/PanelGlyph.vue'")
    expect(menu).toContain('skillAvatarSrc(entry.id, entry.avatar)')
    expect(menu).not.toContain('h-7 w-7')
    expect(menu).not.toContain('skillAvatarInitial')
  })

  it('renders every expert with a round avatar and keeps PanelGlyph for skills', () => {
    // 专家（含未安装平台专家）统一圆形图片 + Sparkles 回退，不再走 PanelGlyph 方块。
    const expertBranches = menu.split('v-if="entry.kind === \'expert\'"').slice(1)
    expect(expertBranches.length).toBe(2)
    for (const branch of expertBranches) {
      const body = branch.slice(0, branch.indexOf('</template>'))
      expect(body).toContain('rounded-full object-cover')
      expect(body).toContain('Sparkles')
      expect(body).not.toContain('PanelGlyph')
    }
    // 技能分支仍用 PanelGlyph（seed 用技能 id）。
    expect(menu).toContain(':name="entry.name"')
    expect(menu).toContain(':seed="entry.id"')
  })

  it('composer passes the skill seed and avatar to the skill chip and uses PanelGlyph in the slash menu', () => {
    expect(composer).toContain(':seed="skill.id"')
    expect(composer).toContain(':avatar-src="skill.avatarSrc"')
    // chip 头像解析在共享目录 composable 里
    expect(catalogs).toContain('skillAvatarSrc(local.id, local.avatar)')
    expect(catalogs).toContain('skillOrgAvatarSrc(available.slug, orgSkillAvatars.value[available.slug])')
    // 斜杠菜单抽成共享组件，仍用 PanelGlyph（seed 用技能 id）
    expect(slashMenu).toContain('<PanelGlyph')
    expect(slashMenu).toContain(':seed="s.id"')
    for (const src of [composer, catalogs, slashMenu]) {
      expect(src).not.toContain('skillAvatarInitial')
      expect(src).not.toContain('skillAvatarStyle')
    }
  })

  it('lists uninstalled platform skills and experts in the add menu and enables them on click', () => {
    // 目录拼装（本地 + 企业）与头像本地缓存在共享 composable 里
    expect(catalogs).toContain('summonSkillsFromCatalog(skillsStore.skills, skillsStore.available)')
    expect(catalogs).toContain('summonExpertsFromOrgPlugins(orgExpertPlugins.value')
    expect(catalogs).toContain('pluginsStore.install(slug)')
    expect(catalogs).toContain('skillsStore.enableAvailableAndWait(agentId, item)')
    expect(catalogs).toContain('orgPluginAvatarPath(item.slug)')
    expect(catalogs).toContain('skillOrgAvatarPath(item.slug)')
    // Composer 通过 composable 暴露的能力启用 / 安装
    expect(composer).toContain('enableAvailableSummonSkill(selectedWorkerId.value, available)')
    expect(composer).toContain('installOrgExpert(org.slug)')
    expect(menu).toContain('skillOrgAvatarSrc(entry.orgSlug, entry.avatar)')
    expect(menu).toContain('orgPluginAvatarSrc(entry.orgSlug, entry.avatar)')
    expect(menu).not.toContain("t('chat.addMenuNotEnabled')")
    expect(menu).not.toContain('entry.needsEnable')
    expect(menu).toContain("t('chat.addMenuDownloading')")
    expect(menu).toContain(':disabled="entry.pending"')
  })

  it('toasts when enabling a platform skill or installing an expert fails', () => {
    const skillIdx = composer.indexOf('async function selectSummonSkill')
    const skillBody = composer.slice(
      skillIdx,
      composer.indexOf('function clearSummonSkill', skillIdx)
    )
    expect(skillBody).toContain(
      "chat.showUiToast(t('chat.addMenuSkillEnableTimeout', { name }), 'error')"
    )
    expect(skillBody).toContain(
      "chat.showUiToast(t('chat.addMenuSkillEnableFailed', { name }), 'error')"
    )
    const expertIdx = composer.indexOf('async function selectSummonExpert')
    const expertBody = composer.slice(
      expertIdx,
      composer.indexOf('function clearSummonExpert', expertIdx)
    )
    expect(expertBody).toContain(
      "chat.showUiToast(t('chat.addMenuExpertInstallFailed', { name }), 'error')"
    )
  })

  it('selects an already installed local expert without hitting the org install path', () => {
    const expertIdx = composer.indexOf('async function selectSummonExpert')
    const expertBody = composer.slice(
      expertIdx,
      composer.indexOf('function clearSummonExpert', expertIdx)
    )
    const localCheck = expertBody.indexOf('expertPlugins.value.some(p => p.pluginId === id)')
    const orgLookup = expertBody.indexOf('orgExpertPlugins.value.find(')
    expect(localCheck).toBeGreaterThan(-1)
    expect(orgLookup).toBeGreaterThan(localCheck)
    expect(expertBody.slice(localCheck, orgLookup)).toContain('void applySummonExpert(id)')
  })

  it('preheats the expert catalog once login is ready and reuses the shared store', () => {
    // 预热：登录态就绪即开始加载专家目录，首次打开加号菜单即可显示专家最近记录
    expect(composer).toContain('watch(\n  needsPlatformLogin,')
    expect(composer).toContain('if (!needsLogin) void ensureExpertsLoaded()')
    // 并发去重：预热与打开菜单同时触发时复用在途 promise（共享 composable 内）
    expect(catalogs).toContain('if (expertsLoadPromise) return expertsLoadPromise')
    // 复用共享 store：加载失败时 loaded 不置位，后续仍可重试
    const start = catalogs.indexOf('function ensureExpertsLoaded')
    const body = catalogs.slice(start, catalogs.indexOf('function ensureSkillsLoaded', start))
    expect(body).toContain('pluginsStore.load()')
    expect(body).not.toContain('listPlugins()')
    expect(body).not.toContain('listOrgPlugins()')
  })

  it('merges uninstalled market connectors into the menu and installs them on click', () => {
    expect(composer).toContain('listConnectorMarket')
    // standalone 没有控制面：不请求连接器市场。
    expect(composer).toContain('platformAuth.isStandalone')
    expect(composer).toContain('installConnectorFromMarket')
    expect(composer).toContain('mergeConnectorsWithMarket')
    expect(composer).toContain('marketConnectorItems')
    expect(composer).toContain('onAddMenuInstallConnector')
    expect(composer).toContain('@install-connector="onAddMenuInstallConnector"')
    const installIdx = composer.indexOf('async function onAddMenuInstallConnector')
    const installBody = composer.slice(installIdx, composer.indexOf('onUnmounted(() => {', installIdx))
    expect(installBody).toContain('installConnectorFromMarket(id)')
    expect(installBody).toContain('connectorAuthRunner.start(installed)')
    expect(installBody).toContain("connectorAuthPhase[id] = 'installing'")
    expect(menu).toContain('isMarketOnlyConnector')
    expect(menu).toContain("emit('installConnector', c.connectorId)")
    expect(menu).toContain("t('chat.addMenuConnectorNotInstalled')")
  })

  it('renders connector rows with the shared glyph and connector avatar', () => {
    expect(menu).toContain("import PanelGlyph from '../settings/PanelGlyph.vue'")
    expect(menu).toContain('connectorAvatarSrc')
    expect(menu).toContain('connectorMarketAvatarSrc')
    expect(menu).toContain('connectorMarketAvatarPath')
    expect(menu).toContain('size="xs"')
    expect(menu).toContain(':src="connectorAvatarFor(entry.connector)"')
  })

  it('routes uninstalled market connectors to the market avatar on both web and desktop', () => {
    expect(menu).toContain('function connectorAvatarFor(c: ConnectorView)')
    expect(menu).toContain('if (isMarketOnlyConnector(c))')
    expect(menu).toContain('connectorMarketAvatarSrc(c.connectorId, marketAvatars.value[c.connectorId])')
    expect(menu).toContain('void resolveMarketAvatar(c.connectorId)')
  })

  it('chooses the direction purely by available space (below first, then above, then the larger side)', () => {
    // 定时任务实测：加号 top=371 bottom=403，topLimit=40、bottomLimit=757
    // 可用空间（已扣间距与 16 边缘留白）：above = 371-8-40-16 = 307、below = 757-403-4-16 = 334，菜单高 138 → 朝下
    const cron = addMenuSpaces({ top: 371, bottom: 403 }, { topLimit: 40, bottomLimit: 757 })
    expect(cron).toEqual({ aboveSpace: 307, belowSpace: 334 })
    expect(chooseMenuDirection(138, cron.aboveSpace, cron.belowSpace)).toBe('down')
    // 聊天欢迎页：above = 389-16 = 373、below = 296-16 = 280，菜单高 180 → 两侧都放得下也按下方
    expect(chooseMenuDirection(180, 373, 280)).toBe('down')
    // 会话底部：below 84-16 = 68 放不下、above 580-16 = 564 放得下 → 朝上
    expect(chooseMenuDirection(180, 564, 68)).toBe('up')
    // 视口 500 时：加号 top=452 bottom=476，topLimit=40 → below = 500-476-4-16 = 4、above = 452-8-40-16 = 388
    // 菜单高 180 下方放不下 → 朝上
    const shortViewport = addMenuSpaces({ top: 452, bottom: 476 }, { topLimit: 40, bottomLimit: 500 })
    expect(shortViewport).toEqual({ aboveSpace: 388, belowSpace: 4 })
    expect(chooseMenuDirection(180, shortViewport.aboveSpace, shortViewport.belowSpace)).toBe('up')
    // 下方恰好放得下也算放得下
    expect(chooseMenuDirection(180, 0, 180)).toBe('down')
    // 两侧都放不下 → 选空间更大的一侧
    expect(chooseMenuDirection(300, 200, 84)).toBe('up')
    expect(chooseMenuDirection(300, 84, 200)).toBe('down')
    // 两侧都不够且相等 → 朝下
    expect(chooseMenuDirection(300, 100, 100)).toBe('down')
    // 上方恰好放得下 → 朝上
    expect(chooseMenuDirection(180, 180, 0)).toBe('up')
  })

  it('anchors the menu right under the plus button when down and right above it when up', () => {
    // 定时任务实测：shell left=286 top=270 bottom=416；加号 left=299 top=371 bottom=403
    const cronShell = { left: 286, top: 270, right: 1000, bottom: 416 }
    const cronPlus = { left: 299, top: 371, right: 333, bottom: 403 }
    // down：top = 403 - 270 + 4 = 137，left = 299 - 286 = 13（紧贴按钮下方 4px）
    expect(addMenuAnchorStyle('down', cronShell, cronPlus)).toEqual({
      left: '13px',
      top: '137px'
    })
    // 绝对坐标整体偏移不影响相对 shell 的定位结果
    expect(
      addMenuAnchorStyle('down', { ...cronShell, left: 86, top: 70 }, { ...cronPlus, left: 99, top: 171, bottom: 203 })
    ).toEqual({ left: '13px', top: '137px' })

    // up：聊天会话底部，bottom = shell.bottom - plus.top + 8 = 600 - 556 + 8 = 52，left = 12
    const chatShell = { left: 0, top: 500, right: 800, bottom: 600 }
    const chatPlus = { left: 12, top: 556, right: 44, bottom: 580 }
    expect(addMenuAnchorStyle('up', chatShell, chatPlus)).toEqual({
      left: '12px',
      bottom: '52px'
    })
    expect(MENU_INLINE_GAP_PX).toBe(4)
    expect(MENU_FOOTER_GAP_PX).toBe(8)
  })

  it('computes the max height from the same space that decides the direction (no double edge gap)', () => {
    const limits = { topLimit: 40, bottomLimit: 768 }
    // 加号 top=371 bottom=403：below = 768 - 403 - 4 - 16 = 345、above = 371 - 40 - 8 - 16 = 307
    const spaces = addMenuSpaces({ top: 371, bottom: 403 }, limits)
    expect(spaces).toEqual({ aboveSpace: 307, belowSpace: 345 })
    // maxHeight 直接取可用空间（已扣过 16 边缘留白，不再二次扣）
    expect(addMenuMaxHeight(spaces.belowSpace)).toBe(345)
    expect(addMenuMaxHeight(spaces.aboveSpace)).toBe(307)
    expect(MENU_EDGE_GAP_PX).toBe(16)
    // 放得下 → maxHeight 一定 >= 菜单高度（口径一致，不会被压成 desiredHeight - 16）
    expect(addMenuMaxHeight(spaces.belowSpace)).toBeGreaterThanOrEqual(138)
    expect(chooseMenuDirection(138, spaces.aboveSpace, spaces.belowSpace)).toBe('down')
    // 空间不足时保底 120
    const crampedBelow = addMenuSpaces({ top: 371, bottom: 403 }, { ...limits, bottomLimit: 410 })
    expect(crampedBelow.belowSpace).toBe(-13)
    expect(addMenuMaxHeight(crampedBelow.belowSpace)).toBe(120)
    const crampedAbove = addMenuSpaces({ top: 100, bottom: 124 }, limits)
    expect(crampedAbove.aboveSpace).toBe(36)
    expect(addMenuMaxHeight(crampedAbove.aboveSpace)).toBe(120)
  })

  it('resolves the direction adaptively and falls back to the shell edge when the plus is missing', () => {
    expect(menu).toContain('placement?: MenuPlacement')
    expect(menu).toContain("placement: 'footer'")
    expect(menu).toContain('resolvedDirection')
    // 方向完全按空间自适应，不再用 placement 决定
    expect(menu).toContain("const resolvedDirection = ref<MenuDirection>('down')")
    expect(menu).toContain('chooseMenuDirection(desiredHeight, aboveSpace, belowSpace)')
    expect(menu).not.toContain('chooseMenuDirection(props.placement')
    expect(menu).toContain('addMenuAnchorStyle(direction, shellRect, anchorRect)')
    // 可用空间与 maxHeight 同口径：都用 addMenuSpaces（已扣间距 + 16 边缘留白），maxHeight 不再二次扣
    expect(menu).toContain('const { aboveSpace, belowSpace } = addMenuSpaces(anchorRect, { topLimit, bottomLimit })')
    expect(menu).toContain("maxHeight.value = addMenuMaxHeight(direction === 'down' ? belowSpace : aboveSpace)")
    expect(menu).not.toContain('MENU_EDGE_GAP_PX')
    expect(menu).not.toContain('MENU_FOOTER_GAP_PX')
    expect(menu).not.toContain('MENU_INLINE_GAP_PX')
    // 期望高度取菜单实测高度与左菜单高度较大值，避免被上一轮 maxHeight 压小后误判
    expect(menu).toContain('menu.getBoundingClientRect().height')
    expect(menu).toContain('Math.max(measured, leftPanelHeight.value ?? 0) || 180')
    // 左菜单高度变化时重算
    expect(menu).toContain('watch(leftPanelHeight, () => updateMaxHeight())')
    // 菜单打开期间滚动 / 视口缩放也要重算，并在卸载时清理
    expect(menu).toContain(
      "window.addEventListener('scroll', updateMaxHeight, { capture: true, passive: true })"
    )
    expect(menu).toContain("window.removeEventListener('scroll', updateMaxHeight, { capture: true })")
    expect(menu).toContain("window.visualViewport?.addEventListener('resize', updateMaxHeight)")
    expect(menu).toContain("window.visualViewport?.removeEventListener('resize', updateMaxHeight)")
    // 根节点对齐与回退 class 跟随解析后的方向
    expect(menu).toContain('const down = resolvedDirection.value === ')
    expect(menu).toContain("'items-start top-full left-0 mt-1'")
    expect(menu).toContain("'items-end bottom-full left-0 mb-2'")
    const rootIdx = menu.indexOf('ref="menuRef"')
    const rootTag = menu.slice(menu.lastIndexOf('<div', rootIdx), menu.indexOf('>', rootIdx) + 1)
    expect(rootTag).toContain(':class="menuPlacementClass"')
    expect(rootTag).toContain(':style="anchorStyle ?? undefined"')
    expect(rootTag).not.toContain('bottom-full left-0 z-50 mb-2')
    // 加号按钮限定为 button[data-composer-add-root] 且宽高 > 0（菜单根节点是 div 也带该属性）
    expect(menu).toContain("shell.querySelectorAll<HTMLElement>('button[data-composer-add-root]')")
    expect(menu).toContain('if (rect.width > 0 && rect.height > 0) return button')
    // 底部界取视口底边与裁剪祖先底边的最小值
    expect(menu).toContain('let bottomLimit =')
    expect(menu).toContain('window.innerHeight')
    expect(menu).toContain('bottomLimit = Math.min(bottomLimit, rect.bottom)')
    // 找不到加号时回退按偏好方向挂在 shell 边缘，可用空间同样走 addMenuSpaces
    expect(menu).toContain('const direction = preferredMenuDirection(props.placement)')
    expect(menu).toContain('const spaces = addMenuSpaces(shellRect, { topLimit, bottomLimit })')
    expect(menu).toContain('direction === \'down\' ? spaces.belowSpace : spaces.aboveSpace')
    // 左菜单不再被撑高，只受 maxHeight 约束
    expect(menu).not.toContain('leftPanelStretchHeight')
    expect(menu).not.toContain('leftPanelStyle')
    expect(menu).toContain(':style="maxHeight ? { maxHeight: `${maxHeight}px` } : undefined"')
  })

  it('passes placement to the add menu from the chat composer and the cron composer', () => {
    const chatTag = composer.slice(
      composer.indexOf('<ComposerAddMenu'),
      composer.indexOf('/>', composer.indexOf('<ComposerAddMenu'))
    )
    expect(chatTag).toContain(':placement="props.placement"')
    const cron = source('../automation/CronJobComposer.vue')
    const cronTag = cron.slice(
      cron.indexOf('<ComposerAddMenu'),
      cron.indexOf('/>', cron.indexOf('<ComposerAddMenu'))
    )
    expect(cronTag).toContain('placement="inline"')
  })

  it('drops the duplicate attach button and the textarea resize handle in the cron composer', () => {
    const cron = source('../automation/CronJobComposer.vue')
    expect(cron).not.toContain('cron-composer-attach')
    expect(cron).not.toContain('<Paperclip')
    expect(cron).not.toContain('resize-y')
    expect(cron).toContain('resize-none')
    // 隐藏 file input 保留，供加号菜单「上传文件」与测试触发
    expect(cron).toContain('data-testid="cron-composer-file-input"')
    expect(cron).toContain('openAttachmentPicker()')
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
