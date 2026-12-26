// @vitest-environment node
//
// 已下载与未下载专家必须共用同一张卡片、同一个网格和同一个「召唤」动作。
//
// 曾经分成「企业提供」和「本地已安装」两段不同样式的卡片，员工看到同一个专家
// 下载前后长得不一样；现在合并为 unifiedCards 一张列表。
import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'

const sfc = readFileSync(new URL('./PluginsPanel.vue', import.meta.url), 'utf8')

/** 取出某个标记之后、到下一个空行为止的一段，便于做局部断言。 */
function around(marker: string, lines = 8): string {
  const i = sfc.indexOf(marker)
  expect(i, `找不到标记：${marker}`).toBeGreaterThan(-1)
  return sfc.slice(i, i + 400).split('\n').slice(0, lines).join('\n')
}

describe('PluginsPanel 列表条件', () => {
  it('已下载与未下载专家合并成一张列表渲染', () => {
    expect(sfc).toContain('v-if="unifiedCards.length"')
    expect(sfc).toContain('v-for="card in unifiedCards"')
    expect(sfc).not.toContain('v-if="orgPlugins.length"')
  })

  it('列表不能被串成 v-else 链', () => {
    expect(sfc).not.toContain('v-else class="space-y-3"')
    expect(sfc).not.toContain('v-else-if="plugins.length === 0"')
  })

  it('空状态只在两边都空时才出现', () => {
    const empty = around('plugins.length === 0 && !orgPlugins.length')
    expect(empty).toContain('settings.plugins.empty')
  })

  it('已下载与未下载专家共用同一套卡片网格', () => {
    expect(sfc).toContain('card.kind === \'installed\'')
    expect(sfc).toContain('card.kind === \'org\'')
    expect(sfc).toContain(':data-plugin-card="card.kind === \'installed\' ? card.plugin.pluginId : undefined"')
    expect(sfc).toContain(':data-org-plugin-card="card.kind === \'org\' ? card.org.slug : undefined"')
  })
})

describe('PluginsPanel 专家插件动作文案', () => {
  it('未启用的专家插件按钮显示「召唤」，普通插件仍显示「启用」', () => {
    expect(sfc).toContain('detailPlugin.isExpert')
    expect(sfc).toContain("t('common.summon')")
    expect(sfc).toContain("t('common.enable')")
    // 已启用仍显示停用，不新增会话级状态。
    expect(sfc).toContain("t('common.disable')")
  })
})

describe('PluginsPanel 专家详情技能展示', () => {
  it('直接使用插件视图里的专家技能摘要，不再从常规技能目录反查', () => {
    expect(sfc).toContain('detailPluginSkills')
    expect(sfc).toContain('return p.skills ?? []')
    expect(sfc).toContain("t('settings.plugins.includedSkills')")
    expect(sfc).not.toContain('skill.pluginId === p.pluginId')
  })
})

describe('PluginsPanel 头像显示', () => {
  it('企业未安装插件按 avatarUrl 走市场头像机制，无头像不发请求', () => {
    expect(sfc).toContain("import { expertAvatarSrc, orgPluginAvatarSrc } from '../../../lib/summonAvatars'")
    expect(sfc).toContain('const orgAvatarSlugs = computed<Set<string>>')
    expect(sfc).toContain("if ((item.avatarUrl ?? '').trim()) out.add(item.slug)")
    expect(sfc).toContain('orgPluginAvatarPath(slug)')
    expect(sfc).toContain('orgAvatars.value = { ...orgAvatars.value, [slug]: path }')
    expect(sfc).toContain('void resolveOrgAvatar(item.slug)')
    expect(sfc).toContain(':src="orgAvatarFor(card.org)!"')
    // 未下载专家不再固定首字占位，与已下载卡片一样用圆头像或 Sparkles。
    expect(sfc).not.toContain('<PanelGlyph :name="p.name" :seed="p.slug" size="md" />')
  })

  it('已安装插件继续用 expertAvatarSrc 读本地包内头像', () => {
    expect(sfc).toContain('expertAvatarSrc(card.plugin.pluginId, card.plugin.avatar)')
    expect(sfc).toContain('expertAvatarSrc(detailPlugin.pluginId, detailPlugin.avatar)')
  })
})

describe('PluginsPanel 导入菜单稳定性', () => {
  it('触发按钮阻止冒泡，点击不会被全局 click 监听立即关掉', () => {
    expect(sfc).toContain('@click.stop="toggleImportMenu"')
  })

  it('打开瞬间的 scroll 事件不会立刻关闭菜单', () => {
    expect(sfc).toContain('importMenuOpenedAt')
    const start = sfc.indexOf('const onGlobalScroll')
    expect(start).toBeGreaterThan(-1)
    const body = sfc.slice(start, start + 200)
    expect(body).toContain('Date.now() - importMenuOpenedAt.value < 300')
  })

  it('菜单仍保留目录与 zip 两个导入选项', () => {
    expect(sfc).toContain('settings.plugins.importDir')
    expect(sfc).toContain('settings.plugins.importZip')
  })
})

describe('PluginsPanel 加载刷新与技能页同口径', () => {
  it('头部不再有手动刷新按钮', () => {
    expect(sfc).not.toContain('RefreshCw')
    expect(sfc).not.toContain('settings.plugins.refreshTitle')
    const headerStart = sfc.indexOf('<PanelHeader')
    const header = sfc.slice(headerStart, sfc.indexOf('</PanelHeader>', headerStart))
    expect(header).not.toContain('@click="refresh"')
  })

  it('打开面板时重新刷新企业目录，名称/预览不滞留启动快照', () => {
    const mountStart = sfc.indexOf('onMounted(')
    expect(mountStart).toBeGreaterThanOrEqual(0)
    const mount = sfc.slice(mountStart, sfc.indexOf('onUnmounted', mountStart))
    expect(mount).toContain('void loadPanel()')
    expect(mount).not.toContain('if (!pluginsStore.loaded)')
    expect(mount).toContain('void probeExternal()')
  })

  it('由 store 刷新目录并并行拉本地/企业列表', () => {
    expect(sfc).toContain('await pluginsStore.load({ refreshCatalog: true })')
    expect(sfc).not.toContain('refreshOrgCatalog')
    expect(sfc).not.toContain('listOrgPlugins')
  })

  it('refresh() 保留给安装 / 启用 / 停用等操作后的列表刷新', () => {
    expect(sfc).toContain('async function refresh()')
    expect(sfc).toContain('await pluginsStore.reload()')
  })
})

describe('PluginsPanel 企业专家只给召唤动作', () => {
  it('未下载专家卡片点击即召唤，自动下载安装，不再有单独导入按钮', () => {
    expect(sfc).toContain('@click.stop="summonOrgExpert(card.org)"')
    expect(sfc).toContain('pluginsStore.install(p.slug)')
    expect(sfc).toContain("t('common.summon')")
    expect(sfc).not.toContain('installOrgPluginFromCatalog')
    expect(sfc).not.toContain("t('settings.plugins.import')\n")
  })

  it('加载中在按钮上反馈，卡片展示专家描述', () => {
    expect(sfc).toContain("orgInstalling === card.org.slug ? t('common.loading') : t('common.summon')")
    expect(sfc).toContain("card.org.description || t('settings.plugins.noDesc')")
  })

  it('未下载专家同样可点开详情，详情弹窗里也能直接召唤', () => {
    expect(sfc).toContain('openOrgDetail(card.org)')
    expect(sfc).toContain('v-if="detailOrg"')
    expect(sfc).toContain('summonOrgExpert(detailOrg)')
    expect(sfc).toContain("card.kind === 'org' && openMenuId === orgMenuKey(card.org)")
  })

  it('未下载专家详情优先用目录随附预览，旧目录才按需解析包内元数据', () => {
    expect(sfc).toContain('detailOrg.value.preview')
    expect(sfc).toContain('if (!org.preview) void ensureOrgPreview(org.slug)')
    expect(sfc).toContain('previewOrgPlugin(slug)')
    expect(sfc).toContain('detailOrgPreview')
    expect(sfc).toContain('detailOrgSkills.length')
    expect(sfc).toContain('detailOrgQuickPrompts.length')
    expect(sfc).toContain('summonOrgExpert(detailOrg, prompt)')
    expect(sfc).toContain('orgCardTags(card.org).length')
  })
})
