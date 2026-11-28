import { beforeEach, describe, expect, it, vi } from 'vitest'
import { readFileSync } from 'node:fs'
import { ref } from 'vue'

vi.mock('../lib/runtime', () => ({ isTauriRuntime: () => false }))

const platformAdmin = ref(false)
const settingsAdmin = ref(false)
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
    }
  })
}))

const {
  useIsAppAdmin,
  useIsPlatformAdmin,
  useCanOpenSettings,
  shouldShowAdminDebugSection,
  isAdminOnlySettingsSection
} = await import('./useAppAdmin')

describe('useIsPlatformAdmin / useIsAppAdmin', () => {
  beforeEach(() => {
    platformAdmin.value = false
    settingsAdmin.value = false
    loggedIn.value = false
  })

  it('does not treat desktop-only as admin (no Tauri shortcut)', () => {
    expect(useIsAppAdmin().value).toBe(false)
    expect(useIsPlatformAdmin().value).toBe(false)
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

  it('shows it for the desktop local operator, which the backend reports as admin', () => {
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

describe('admin-only sections', () => {
  it('marks share and debug sections', () => {
    expect(isAdminOnlySettingsSection('models')).toBe(true)
    expect(isAdminOnlySettingsSection('debug')).toBe(true)
    expect(isAdminOnlySettingsSection('preferences')).toBe(false)
    expect(isAdminOnlySettingsSection('automation')).toBe(false)
  })
})
