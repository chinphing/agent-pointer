import { computed } from 'vue'
import { usePlatformAuthStore } from '../stores/platformAuth'
import { useSettingsStore } from '../stores/settings'
import { useChannelAccessStore } from '../stores/channelAccess'

/**
 * 平台管理员：只认平台身份（会话票 / 后端 `isPlatformAdmin`）。
 *
 * 平台连接、分享这类**平台级**能力用它。桌面壳与 `[auth] admins` 名单都不是
 * 平台管理员——那是本地管理员，见 [`useIsLocalAdmin`]。
 */
export function useIsPlatformAdmin() {
  const platformAuth = usePlatformAuthStore()
  const settings = useSettingsStore()
  return computed(() => platformAuth.isPlatformAdmin || settings.isPlatformAdmin)
}

/**
 * 本地管理员：后端按进程入口判定的本机管理员（`isLocalAdmin`）。
 *
 * 桌面壳恒真；服务端壳看 `[auth] admins` 名单与 standalone 本地运维会话。
 * 判定全在后端，前端不做 Tauri 判断。
 */
export function useIsLocalAdmin() {
  const settings = useSettingsStore()
  return computed(() => settings.isLocalAdmin === true)
}

/**
 * Whether the signed-in user may open Settings (personal sections at least)
 * and the workspace panel.
 *
 * Any logged-in session, or an admin (platform or local). Connection
 * shortcuts stay on [`useIsPlatformAdmin`].
 */
export function useCanOpenSettings() {
  const platformAuth = usePlatformAuthStore()
  const isAppAdmin = useIsAppAdmin()
  return computed(() => isAppAdmin.value || platformAuth.session.logged_in === true)
}

/**
 * 本机特权面（特权设置分区、调试面板、工作区面板）：平台管理员或本地管理员。
 */
export function useIsAppAdmin() {
  const isPlatformAdmin = useIsPlatformAdmin()
  const isLocalAdmin = useIsLocalAdmin()
  return computed(() => isPlatformAdmin.value || isLocalAdmin.value)
}

/**
 * Whether the settings dialog may show the admin-only debug section.
 *
 * 平台管理员或本地管理员都算。
 */
export function shouldShowAdminDebugSection(input: {
  settingsAdmin: boolean
  sessionAdmin: boolean
}): boolean {
  return input.settingsAdmin || input.sessionAdmin
}

/**
 * Channels are not admin-only anymore: the server enables them for ordinary
 * users when the deployment-wide switch is on.
 */
export function useCanManageChannels() {
  const channelAccess = useChannelAccessStore()
  return computed(() => channelAccess.canManageChannels)
}

/** Sections visible only to admins (privileged). */
export const ADMIN_ONLY_SETTINGS_SECTIONS = new Set([
  'assistant',
  'models',
  'generation',
  'debug'
])

export function isAdminOnlySettingsSection(section: string): boolean {
  return ADMIN_ONLY_SETTINGS_SECTIONS.has(section)
}
