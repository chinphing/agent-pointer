import { beforeEach, describe, expect, it, vi } from 'vitest'
import { readFileSync } from 'node:fs'
import { ref } from 'vue'

vi.mock('../lib/runtime', () => ({ isTauriRuntime: () => false }))

const platformAdmin = ref(false)
const settingsAdmin = ref(false)
const settingsLocalAdmin = ref(false)
const loggedIn = ref(false)
vi.mock('../stores/platformAuth', () => ({
  usePlatformAuthStore: () => ({
    get isPlatformAdmin() {
      return platformAdmin.value
    },
    session: {
      get logged_in() {
        return loggedIn.value
      }
    }
  })
}))
vi.mock('../stores/settings', () => ({
  useSettingsStore: () => ({
    get isPlatformAdmin() {
      return settingsAdmin.value
    },
    get isLocalAdmin() {
      return settingsLocalAdmin.value
    }
  })
}))

const {
  useIsAppAdmin,
  useIsPlatformAdmin,
  useIsLocalAdmin,
  useCanOpenSettings,
  shouldShowAdminDebugSection,
  isAdminOnlySettingsSection
} = await import('./useAppAdmin')

describe('useIsPlatformAdmin / useIsLocalAdmin / useIsAppAdmin', () => {
  beforeEach(() => {
    platformAdmin.value = false
    settingsAdmin.value = false
    settingsLocalAdmin.value = false
    loggedIn.value = false
  })

  it('本地管理员来自后端 isLocalAdmin，前端不做 Tauri 判断', () => {
    settingsLocalAdmin.value = true
    expect(useIsLocalAdmin().value).toBe(true)
    expect(useIsPlatformAdmin().value).toBe(false)
    expect(useIsAppAdmin().value).toBe(true)
  })

  it('本地管理员 ≠ 平台管理员：本地管理员不开平台连接面', () => {
    settingsLocalAdmin.value = true
    expect(useIsPlatformAdmin().value).toBe(false)
  })

  it('平台管理员不等于本地管理员（服务端票管理员）', () => {
    platformAdmin.value = true
    expect(useIsPlatformAdmin().value).toBe(true)
    expect(useIsLocalAdmin().value).toBe(false)
  })

  it('两个都不成立时是普通用户', () => {
    expect(useIsLocalAdmin().value).toBe(false)
    expect(useIsPlatformAdmin().value).toBe(false)
    expect(useIsAppAdmin().value).toBe(false)
  })

  it('allows a platform admin', () => {
    platformAdmin.value = true
    expect(useIsAppAdmin().value).toBe(true)
  })

  it('allows a standalone admin from settings payload', () => {
    settingsAdmin.value = true
    expect(useIsAppAdmin().value).toBe(true)
  })
})

describe('useCanOpenSettings', () => {
  beforeEach(() => {
    platformAdmin.value = false
    settingsAdmin.value = false
    settingsLocalAdmin.value = false
    loggedIn.value = false
  })

  it('opens for any logged-in member', () => {
    loggedIn.value = true
    expect(useCanOpenSettings().value).toBe(true)
  })

  it('opens for platform admin without a logged_in flag', () => {
    settingsAdmin.value = true
    expect(useCanOpenSettings().value).toBe(true)
  })

  it('opens for a local admin without a logged_in flag', () => {
    settingsLocalAdmin.value = true
    expect(useCanOpenSettings().value).toBe(true)
  })

  it('stays closed when signed out and not admin', () => {
    expect(useCanOpenSettings().value).toBe(false)
  })
})

describe('shouldShowAdminDebugSection', () => {
  it('hides the debug section for an SSO user on a standalone install', () => {
    expect(shouldShowAdminDebugSection({ settingsAdmin: false, sessionAdmin: false })).toBe(
      false
    )
  })

  it('shows it for the desktop local operator, which the backend reports as local admin', () => {
    expect(shouldShowAdminDebugSection({ settingsAdmin: true, sessionAdmin: false })).toBe(
      true
    )
  })

  it('shows it for a platform admin on a bound deployment', () => {
    expect(shouldShowAdminDebugSection({ settingsAdmin: false, sessionAdmin: true })).toBe(
      true
    )
  })

  it('is what SettingsDialog actually uses, without isStandalone', () => {
    const sfc = readFileSync(
      new URL('../components/settings/SettingsDialog.vue', import.meta.url),
      'utf8'
    )
    const start = sfc.indexOf('const showAdminDebugSection')
    expect(start).toBeGreaterThan(-1)
    const gate = sfc.slice(start, sfc.indexOf('interface SidebarItem', start))
    expect(gate).toContain('shouldShowAdminDebugSection({')
    expect(gate).not.toContain('isStandalone')
  })
})

describe('privileged surfaces', () => {
  it('settings dialog gates privileged sections on platform-or-local admin', () => {
    const sfc = readFileSync(
      new URL('../components/settings/SettingsDialog.vue', import.meta.url),
      'utf8'
    )
    expect(sfc).toContain('useIsAppAdmin()')
    expect(sfc).toContain('s.isLocalAdmin')
  })

  it('gates the connection shortcut on server-approved channel access', () => {
    const sfc = readFileSync(
      new URL('../components/layout/AppShell.vue', import.meta.url),
      'utf8'
    )
    expect(sfc).toContain('useCanManageChannels()')
    expect(sfc).toContain('canManageChannels')
    expect(sfc).not.toContain('useIsPlatformAdmin()')
  })
})

describe('admin-only sections', () => {
  it('marks privileged sections and leaves channels to server access', () => {
    expect(isAdminOnlySettingsSection('models')).toBe(true)
    expect(isAdminOnlySettingsSection('debug')).toBe(true)
    expect(isAdminOnlySettingsSection('preferences')).toBe(false)
    expect(isAdminOnlySettingsSection('automation')).toBe(false)
    expect(isAdminOnlySettingsSection('channels')).toBe(false)
  })
})
