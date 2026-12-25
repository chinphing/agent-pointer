/**
 * 专家 / 技能头像展示。
 *
 * - 专家：插件包里的 `avatars/*.png` / `assets/avatar.png`（Web 走服务端路由，
 *   桌面端走 Tauri asset 协议）；没有图片时退回 Sparkles 图标。
 * - 技能：WorkBuddy 同款首字母色块头像（按名称稳定取色）。
 */

import { convertFileSrc } from '@tauri-apps/api/core'
import { WEB_API_BASE, isTauriRuntime } from './runtime'

export function expertAvatarSrc(pluginId: string, avatar?: string | null): string | null {
  const path = (avatar ?? '').trim()
  if (!path) return null
  if (isTauriRuntime()) return convertFileSrc(path)
  const base = WEB_API_BASE.replace(/\/$/, '')
  return `${base}/api/plugins/${encodeURIComponent(pluginId)}/avatar`
}

/** 连接器头像：与专家同一逻辑（桌面端 asset 协议，Web 走服务端路由）。 */
export function connectorAvatarSrc(connectorId: string, avatar?: string | null): string | null {
  const path = (avatar ?? '').trim()
  if (!path) return null
  if (isTauriRuntime()) return convertFileSrc(path)
  const base = WEB_API_BASE.replace(/\/$/, '')
  return `${base}/api/connectors/${encodeURIComponent(connectorId)}/avatar`
}

/** 已安装技能头像：与专家同一逻辑（桌面端 asset 协议，Web 走服务端路由）。 */
export function skillAvatarSrc(skillId: string, avatar?: string | null): string | null {
  const path = (avatar ?? '').trim()
  if (!path) return null
  if (isTauriRuntime()) return convertFileSrc(path)
  const base = WEB_API_BASE.replace(/\/$/, '')
  return `${base}/api/skills/${encodeURIComponent(skillId)}/avatar`
}

/**
 * 企业技能（未安装的「可启用」项）头像：与连接器市场头像同一逻辑。
 *
 * - 桌面端：`cachedPath` 是核心层带 Bearer 拉取后的本地缓存路径，走 asset 协议；
 *   尚未拉到 / 拉取失败时返回 null（回退首字占位）。
 * - Web 端：走本地 server 的 `/api/skills/available/:slug/avatar`（server 代带 Bearer 回源）。
 */
export function skillOrgAvatarSrc(slug: string, cachedPath?: string | null): string | null {
  if (isTauriRuntime()) {
    const path = (cachedPath ?? '').trim()
    return path ? convertFileSrc(path) : null
  }
  const base = WEB_API_BASE.replace(/\/$/, '')
  return `${base}/api/skills/available/${encodeURIComponent(slug)}/avatar`
}

/** 企业插件（未安装项）头像：与连接器市场头像同一逻辑，Web 走 `/api/plugins/org/:slug/avatar`。 */
export function orgPluginAvatarSrc(slug: string, cachedPath?: string | null): string | null {
  if (isTauriRuntime()) {
    const path = (cachedPath ?? '').trim()
    return path ? convertFileSrc(path) : null
  }
  const base = WEB_API_BASE.replace(/\/$/, '')
  return `${base}/api/plugins/org/${encodeURIComponent(slug)}/avatar`
}

/**
 * 连接器市场头像（未安装的市场条目）。
 *
 * - 桌面端：`cachedPath` 是核心层带 Bearer 拉取后的本地缓存路径，走 asset 协议；
 *   尚未拉到 / 拉取失败时返回 null（回退首字占位）。
 * - Web 端：走本地 server 的 `/api/connectors/market/:slug/avatar`（server 代带 Bearer 回源）。
 */
export function connectorMarketAvatarSrc(slug: string, cachedPath?: string | null): string | null {
  if (isTauriRuntime()) {
    const path = (cachedPath ?? '').trim()
    return path ? convertFileSrc(path) : null
  }
  const base = WEB_API_BASE.replace(/\/$/, '')
  return `${base}/api/connectors/market/${encodeURIComponent(slug)}/avatar`
}

export interface AvatarColors {
  bg: string
  fg: string
}

/** WorkBuddy `getAvatarColor` 同款 10 色调色板（深/浅主题各一组）。 */
const AVATAR_PALETTE: ReadonlyArray<{ lightBg: string; lightFg: string; darkBg: string; darkFg: string }> = [
  { lightBg: '#ffe0ec', lightFg: '#d6336c', darkBg: 'rgba(255, 77, 139, 0.22)', darkFg: '#ff8fab' },
  { lightBg: '#d8ecff', lightFg: '#1971c2', darkBg: 'rgba(51, 154, 240, 0.22)', darkFg: '#74c0fc' },
  { lightBg: '#dcfce7', lightFg: '#16a34a', darkBg: 'rgba(81, 207, 102, 0.22)', darkFg: '#8ce99a' },
  { lightBg: '#ede2ff', lightFg: '#7c3aed', darkBg: 'rgba(132, 94, 247, 0.24)', darkFg: '#b197fc' },
  { lightBg: '#ffe5d0', lightFg: '#f76707', darkBg: 'rgba(255, 146, 43, 0.22)', darkFg: '#ffc078' },
  { lightBg: '#d3f9f3', lightFg: '#0ca678', darkBg: 'rgba(32, 201, 151, 0.22)', darkFg: '#63e6be' },
  { lightBg: '#ffe3e3', lightFg: '#e03131', darkBg: 'rgba(255, 107, 107, 0.23)', darkFg: '#ffa8a8' },
  { lightBg: '#dbe4ff', lightFg: '#4263eb', darkBg: 'rgba(92, 124, 250, 0.24)', darkFg: '#91a7ff' },
  { lightBg: '#fff3bf', lightFg: '#f08c00', darkBg: 'rgba(250, 176, 5, 0.24)', darkFg: '#ffe066' },
  { lightBg: '#f4fce3', lightFg: '#74b816', darkBg: 'rgba(148, 216, 45, 0.23)', darkFg: '#c0eb75' }
]

export function skillAvatarInitial(name: string): string {
  const chars = [...(name ?? '').trim()]
  return chars[0]?.toUpperCase() ?? '?'
}

export function skillAvatarColors(name: string, dark: boolean): AvatarColors {
  let hash = 0
  const text = name ?? ''
  for (let i = 0; i < text.length; i += 1) {
    hash = (Math.imul(hash, 31) + text.charCodeAt(i)) >>> 0
  }
  const tone = AVATAR_PALETTE[hash % AVATAR_PALETTE.length]
  return dark
    ? { bg: tone.darkBg, fg: tone.darkFg }
    : { bg: tone.lightBg, fg: tone.lightFg }
}

export function skillAvatarStyle(name: string, dark: boolean): Record<string, string> {
  const { bg, fg } = skillAvatarColors(name, dark)
  return { backgroundColor: bg, color: fg }
}
