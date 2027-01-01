// @vitest-environment node
//
// 「插件钩子工具」部署级开关必须挂在设置弹窗真正渲染的生成分区，且只有管理员
// 能进入该分区（SettingsDialog 对非管理员回退到 preferences）。
import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'

const dialog = readFileSync(new URL('./SettingsDialog.vue', import.meta.url), 'utf8')
const panel = readFileSync(
  new URL('./panels/GenerationSettingsPanel.vue', import.meta.url),
  'utf8'
)

describe('插件钩子工具部署级开关', () => {
  it('位于工具使用权限分区，仅管理员可见的生成分区内', () => {
    expect(dialog).toContain(
      "import GenerationSettingsPanel from './panels/GenerationSettingsPanel.vue'"
    )
    expect(dialog).toContain("<GenerationSettingsPanel :form=\"form\" />")
    expect(dialog).toContain("const adminOnly = new Set(['assistant', 'models', 'generation', 'debug'])")

    const toolPermSection = panel.slice(
      panel.indexOf('system-tool-approval-heading'),
      panel.indexOf('<!-- queue modal -->')
    )
    expect(toolPermSection).toContain('settings.pluginHooks.title')
    expect(toolPermSection).toContain('settings.pluginHooks.scope')
    expect(toolPermSection).toContain('settings.pluginHooks.hint')
    expect(toolPermSection).toContain('serverAdminSettings.triggerPluginHooksEnabled')
    expect(panel).toContain('serverAdminSettings.updateTriggerPluginHooks')
  })

  it('面板加载时主动拉取服务端开关', () => {
    expect(panel).toContain('useServerAdminSettingsStore')
    expect(panel).toContain('void serverAdminSettings.load(true)')
  })

  it('中英文案都齐', () => {
    for (const path of ['../../locales/zh-CN.json', '../../locales/en.json']) {
      const raw = readFileSync(new URL(path, import.meta.url), 'utf8')
      for (const key of ['title', 'scope', 'hint']) {
        expect(raw).toContain(`"pluginHooks"`)
        expect(raw).toContain(`"${key}"`)
      }
    }
  })
})
