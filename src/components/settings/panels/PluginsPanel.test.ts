// @vitest-environment node
//
// 插件面板的两个列表必须**并列**渲染：企业提供（按需安装）和本地已安装。
//
// 曾经把它们串成 v-if / v-else-if / v-else 一条链，结果是：企业只要下发了一个
// 还没安装的插件，员工本地已装的那几个就整段不渲染——看起来像「自带插件消失了」。
// 挂载整个面板要拖进 Tauri invoke 与设置 store，这里在 SFC 层面钉住结构。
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
  it('企业提供区用独立的 v-if', () => {
    expect(sfc).toContain('v-if="orgPlugins.length"')
  })

  it('本地插件列表不能被串成 v-else', () => {
    // 列表块必须有自己的 v-if，而不是承接上面那个 v-if 的 v-else。
    expect(sfc).toContain('v-if="plugins.length" class="space-y-3"')
    expect(sfc).not.toContain('v-else class="space-y-3"')
    expect(sfc).not.toContain('v-else-if="plugins.length === 0"')
  })

  it('空状态只在两边都空时才出现', () => {
    const empty = around('plugins.length === 0 && !orgPlugins.length')
    expect(empty).toContain('settings.plugins.empty')
  })

  it('企业区排在本地列表之前（顺序不影响渲染，但影响可读性）', () => {
    expect(sfc.indexOf('v-if="orgPlugins.length"')).toBeLessThan(
      sfc.indexOf('v-if="plugins.length" class="space-y-3"')
    )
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
    expect(sfc).toContain(':src="orgAvatarFor(p)"')
    // 企业「可启用」区不再固定首字占位。
    expect(sfc).not.toContain('<PanelGlyph :name="p.name" :seed="p.slug" size="md" />')
  })

  it('已安装插件继续用 expertAvatarSrc 读本地包内头像', () => {
    expect(sfc).toContain('expertAvatarSrc(p.pluginId, p.avatar)')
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

describe('PluginsPanel 打开时刷新企业目录元数据', () => {
  it('头部不再有手动刷新按钮', () => {
    expect(sfc).not.toContain('RefreshCw')
    expect(sfc).not.toContain('settings.plugins.refreshTitle')
    const headerStart = sfc.indexOf('<PanelHeader')
    const header = sfc.slice(headerStart, sfc.indexOf('</PanelHeader>', headerStart))
    expect(header).not.toContain('@click="refresh"')
  })

  it('onMounted 先 await refreshOrgCatalog 再刷新列表，probeExternal 并行', () => {
    expect(sfc).toContain('refreshOrgCatalog')
    const mountStart = sfc.indexOf('onMounted(')
    expect(mountStart).toBeGreaterThanOrEqual(0)
    const mount = sfc.slice(mountStart, sfc.indexOf('onUnmounted', mountStart))
    expect(mount).toContain('void loadPanel()')
    expect(mount).toContain('void probeExternal()')

    const loadStart = sfc.indexOf('async function loadPanel()')
    expect(loadStart).toBeGreaterThanOrEqual(0)
    const loadBody = sfc.slice(loadStart, sfc.indexOf('async function refresh()', loadStart))
    const orgIdx = loadBody.indexOf('await refreshOrgCatalog().catch(() => {})')
    const refreshIdx = loadBody.indexOf('await refresh()')
    expect(orgIdx, 'loadPanel 应先拉企业目录元数据').toBeGreaterThanOrEqual(0)
    expect(refreshIdx, '元数据刷新后再刷新列表').toBeGreaterThan(orgIdx)
  })

  it('refresh() 保留给安装 / 启用 / 停用等操作后的列表刷新', () => {
    expect(sfc).toContain('async function refresh()')
    expect(sfc).toContain('await refresh()')
  })
})
