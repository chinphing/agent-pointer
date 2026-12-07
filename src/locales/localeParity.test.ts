import { describe, expect, it } from 'vitest'
import en from './en.json'
import zhCN from './zh-CN.json'

function flattenKeys(obj: unknown, prefix = ''): string[] {
  if (obj == null || typeof obj !== 'object' || Array.isArray(obj)) {
    return prefix ? [prefix] : []
  }
  const entries = Object.entries(obj as Record<string, unknown>)
  if (entries.length === 0) return prefix ? [prefix] : []
  return entries.flatMap(([k, v]) => {
    const path = prefix ? `${prefix}.${k}` : k
    if (v != null && typeof v === 'object' && !Array.isArray(v)) {
      return flattenKeys(v, path)
    }
    return [path]
  })
}

describe('locale key parity', () => {
  const zhKeys = new Set(flattenKeys(zhCN))
  const enKeys = new Set(flattenKeys(en))

  it('zh-CN and en share the same key set', () => {
    const missingInEn = [...zhKeys].filter(k => !enKeys.has(k)).sort()
    const missingInZh = [...enKeys].filter(k => !zhKeys.has(k)).sort()
    expect({ missingInEn, missingInZh }).toEqual({ missingInEn: [], missingInZh: [] })
  })

  it('has core navigation and language keys', () => {
    for (const key of [
      'settings.language',
      'settings.sections.generation',
      'shell.newTask',
      'chat.composerPlaceholder',
      'agents.general'
    ]) {
      expect(zhKeys.has(key), `missing ${key}`).toBe(true)
    }
  })

  it('has P3 workspace / skills / auth / updater keys', () => {
    for (const key of [
      'workspace.filesTab',
      'workspace.debugTerminal',
      'skills.searchPlaceholder',
      'skills.importZip',
      'auth.browserLogin',
      'auth.sessionExpired',
      'updater.readyTitle',
      'errors.uploadAborted'
    ]) {
      expect(zhKeys.has(key), `missing ${key}`).toBe(true)
      expect(enKeys.has(key), `missing en ${key}`).toBe(true)
    }
  })

  it('has mop-up leftovers keys (chat/settings secondary copy)', () => {
    for (const key of [
      'chat.changeBlocksCount',
      'chat.markMilestone',
      'chat.videoConfirmCost',
      'chat.argsParseFailed',
      'chat.paused',
      'chat.md.copyConfig',
      'chat.md.chartPending',
      'chat.computer.pickScreen',
      'chat.computer.planning',
      'chat.composerDefault',
      'chat.workPrefix',
      'chat.newConversation',
      'settings.cron.onceIn',
      'settings.cron.weekday0',
      'settings.channels.imPairing',
      'settings.automation.legacyTokenBanner',
      'settings.models.confirmDeleteTitle',
      'settings.runtimeParams.extraBodyMustObject',
      'settings.thinking.unset',
      'settings.tiers.fast',
      'common.continueAnyway'
    ]) {
      expect(zhKeys.has(key), `missing ${key}`).toBe(true)
      expect(enKeys.has(key), `missing en ${key}`).toBe(true)
    }
  })
})

/** 叶子文案（值）列表，用来断言「某一类词不再出现在任何一句文案里」。 */
function flattenValues(obj: unknown): string[] {
  if (obj == null) return []
  if (typeof obj === 'string') return [obj]
  if (typeof obj !== 'object' || Array.isArray(obj)) return []
  return Object.values(obj as Record<string, unknown>).flatMap(flattenValues)
}

describe('「显示文件位置」文案统一', () => {
  const zhValues = flattenValues(zhCN)
  const enValues = flattenValues(en)

  it('文案里不再出现 Finder / 访达', () => {
    const offenders = [
      ...zhValues.filter(v => v.includes('Finder') || v.includes('访达')),
      ...enValues.filter(v => v.includes('Finder'))
    ]
    expect(offenders).toEqual([])
  })

  it('shell 与 workspace 两个命名空间用同一句话', () => {
    // 同一个动作在侧边栏会话菜单和文件树菜单各有一份 key，值必须一致。
    expect(zhCN.shell.revealInFinder).toBe('显示文件位置')
    expect(zhCN.workspace.revealInFinder).toBe(zhCN.shell.revealInFinder)
    expect(en.shell.revealInFinder).toBe('Show file location')
    expect(en.workspace.revealInFinder).toBe(en.shell.revealInFinder)
  })

  it('网页端专用的提示文案已删除', () => {
    expect('revealUnsupportedWeb' in zhCN.shell).toBe(false)
    expect('revealUnsupportedWeb' in en.shell).toBe(false)
  })
})
