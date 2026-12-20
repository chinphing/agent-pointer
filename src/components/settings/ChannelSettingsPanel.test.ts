// @vitest-environment happy-dom
//
// IM 设置页的 Web / 桌面差异：
// - 桌面客户端是单用户本地管理员，不应出现「普通用户使用 IM」；
// - 桌面端没有 IM Webhook 入站路由，不应出现「高级设置（Webhook 备选）」和「公网 Base URL」；
// - Web / standalone 管理员仍能看到这三项。
import { createApp, nextTick } from 'vue'
import { createPinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { i18n } from '../../i18n'

const runtimeState = vi.hoisted(() => ({ tauri: true }))
const settingsState = vi.hoisted(() => ({ isAdmin: true, canManageChannels: true }))

vi.mock('../../lib/runtime', () => ({
  isTauriRuntime: () => runtimeState.tauri
}))

const apiState = vi.hoisted(() => ({
  getChannelsConfig: vi.fn(async () => ({
    meta: {},
    feishu: {},
    dingtalk: {},
    wecom: {},
    weixin: {}
  })),
  listChannelStatus: vi.fn(async () => ({ channels: [] })),
  getChannelGlobalSettings: vi.fn(async () => ({
    publicBaseUrl: '',
    allowOrdinaryUsers: false,
    isAdmin: settingsState.isAdmin,
    canManageChannels: settingsState.canManageChannels
  })),
  updateChannelGlobalSettings: vi.fn(),
  updateChannelsConfig: vi.fn(async () => {}),
  getChannelWebhookUrl: vi.fn(async () => ''),
  startWeixinLogin: vi.fn(),
  getWeixinLoginStatus: vi.fn(async () => null),
  startChannelRegistration: vi.fn(),
  getChannelRegistrationStatus: vi.fn(async () => null),
  hasWeixinCredentials: vi.fn(async () => false),
  approveChannelPairing: vi.fn(),
  approveChannelPairingAny: vi.fn(),
  listChannelPairingPending: vi.fn(async () => []),
  listAllChannelPairingPending: vi.fn(async () => [])
}))

vi.mock('../../lib/channels', () => apiState)

import ChannelSettingsPanel from './ChannelSettingsPanel.vue'

const mountedApps: Array<ReturnType<typeof createApp>> = []

async function settle() {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve()
    await nextTick()
  }
}

function mountPanel(): HTMLElement {
  const host = document.createElement('div')
  document.body.append(host)
  const app = createApp(ChannelSettingsPanel)
  app.use(createPinia())
  app.use(i18n)
  mountedApps.push(app)
  app.mount(host)
  return host
}

beforeEach(() => {
  vi.clearAllMocks()
  settingsState.isAdmin = true
  settingsState.canManageChannels = true
  i18n.global.locale.value = 'zh-CN'
})

afterEach(() => {
  while (mountedApps.length) {
    mountedApps.pop()!.unmount()
  }
  document.body.innerHTML = ''
  runtimeState.tauri = true
})

describe('IM 设置页的 Web / 桌面差异', () => {
  it('桌面客户端隐藏普通用户开关、Webhook 备选和公网 Base URL', async () => {
    runtimeState.tauri = true
    const host = mountPanel()
    await settle()

    expect(host.textContent).not.toContain('普通用户使用 IM')
    expect(host.textContent).not.toContain('高级设置（Webhook 备选）')
    expect(host.textContent).not.toContain('公网 Base URL')
    expect(host.textContent).toContain('IM 出站推送')
    expect(host.textContent).toContain('配对审批')
    expect(host.querySelector('.common-settings-grid-three')).not.toBeNull()
    expect(host.querySelector('input[placeholder="配对码"]')).not.toBeNull()
    expect(host.textContent).not.toContain('{{')
  })

  it('Web 端管理员仍能看到普通用户开关、Webhook 备选和公网 Base URL', async () => {
    runtimeState.tauri = false
    const host = mountPanel()
    await settle()

    expect(host.textContent).toContain('普通用户使用 IM')
    expect(host.textContent).toContain('高级设置（Webhook 备选）')
    expect(host.textContent).toContain('公网 Base URL')
    expect(host.querySelector('.common-settings-grid-three')).toBeNull()
    expect(host.querySelector('.common-settings-card')?.textContent).toContain('普通用户使用 IM')
    expect(host.querySelector('input[placeholder="配对码"]')).not.toBeNull()
  })

  it('通道 Tab 顺序为飞书、企微、钉钉、微信，默认选中飞书', async () => {
    runtimeState.tauri = false
    const host = mountPanel()
    await settle()

    const tabs = [...host.querySelectorAll('.channel-tabs button')].map(el =>
      el.textContent?.trim()
    )
    expect(tabs).toEqual(['飞书', '企微', '钉钉', '微信'])
    expect(host.querySelector('.channel-tabs button.active')?.textContent?.trim()).toBe('飞书')
  })

  it('顶部提示不展示协议细节', async () => {
    runtimeState.tauri = false
    const host = mountPanel()
    await settle()

    expect(host.textContent).toContain('配置改动自动保存')
    expect(host.textContent).not.toContain('飞书 / 企微为 WSS 长连接')
  })

  it('Web 端普通用户看不到普通用户开关和公网 Base URL', async () => {
    runtimeState.tauri = false
    settingsState.isAdmin = false
    const host = mountPanel()
    await settle()

    expect(host.textContent).not.toContain('普通用户使用 IM')
    expect(host.textContent).not.toContain('公网 Base URL')
    expect(host.textContent).toContain('IM 出站推送')
    expect(host.textContent).toContain('会话重置')
    expect(host.textContent).toContain('配对审批')
    expect(host.querySelector('.common-settings-grid-three')).not.toBeNull()
  })

  it('配对审批不需要额外绑定动作', async () => {
    runtimeState.tauri = false
    apiState.approveChannelPairingAny.mockResolvedValueOnce('feishu')
    const host = mountPanel()
    await settle()

    expect(host.textContent).not.toContain('绑定为我的账号')
    expect(host.textContent).not.toContain('账号归属')
    const input = host.querySelector('input[placeholder="配对码"]') as HTMLInputElement
    input.value = 'ABC123'
    input.dispatchEvent(new Event('input', { bubbles: true }))
    await settle()
    const button = [...host.querySelectorAll('button')].find(el => el.textContent?.trim() === '批准')
    expect(button).not.toBeUndefined()
    button!.click()
    await settle()

    expect(apiState.approveChannelPairingAny).toHaveBeenCalledWith('default', 'ABC123')
    expect(host.textContent).toContain('配对成功（飞书）')
  })
})
