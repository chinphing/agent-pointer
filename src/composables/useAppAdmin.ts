import { computed } from 'vue'
import { usePlatformAuthStore } from '../stores/platformAuth'
import { useSettingsStore } from '../stores/settings'

/**
 * Platform-admin signal shared by App and Web — no Tauri shortcut.
 *
 * Same sources as backend `effective_settings_view().is_platform_admin`:
 * session ticket / settings payload / standalone local operator (reported by
 * the backend as admin). Desktop SSO members are ordinary members here.
 */
export function useIsPlatformAdmin() {
  const platformAuth = usePlatformAuthStore()
  const settings = useSettingsStore()
  return computed(() => platformAuth.isPlatformAdmin || settings.isPlatformAdmin)
}

/**
 * Whether the signed-in user may open Settings (personal sections at least)
 * and the workspace panel.
 *
 * Any logged-in session, or a platform admin (including desktop local
 * operator with no web login). Connection shortcuts stay on
 * [`useIsPlatformAdmin`].
 */
export function useCanOpenSettings() {
  const platformAuth = usePlatformAuthStore()
  const isPlatformAdmin = useIsPlatformAdmin()
  return computed(() => isPlatformAdmin.value || platformAuth.session.logged_in === true)
}

/**
 * Alias of [`useIsPlatformAdmin`] for connection / share-admin surfaces.
 * Workspace panel uses [`useCanOpenSettings`] (any signed-in user).
 */
export function useIsAppAdmin() {
  return useIsPlatformAdmin()
}

/**
 * Whether the settings dialog may show the admin-only debug section.
 *
 * Same policy as the backend `effective_settings_view().is_platform_admin`.
 */
export function shouldShowAdminDebugSection(input: {
  settingsAdmin: boolean
  sessionAdmin: boolean
}): boolean {
  return input.settingsAdmin || input.sessionAdmin
}

/** Sections visible only to platform admins (share + privileged). */
export const ADMIN_ONLY_SETTINGS_SECTIONS = new Set([
  'assistant',
  'models',
  'generation',
  'channels',
  'debug'
])

export function isAdminOnlySettingsSection(section: string): boolean {
  return ADMIN_ONLY_SETTINGS_SECTIONS.has(section)
}
