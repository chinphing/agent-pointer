import { t } from '../i18n'

/** Default composer prompt when no server / Vite override is present. */
export function defaultComposerPlaceholder(): string {
  return t('chat.composerDefault')
}

/** @deprecated Use resolveTurnElapsedPrefix() — locale-aware. */
export const DEFAULT_TURN_ELAPSED_PREFIX = '工作'

/** Default sidebar / top-bar product name. */
export const DEFAULT_BRAND_NAME = 'Pointer'

/** Default brand icon for top-left and bottom-left (served from `public/`). */
export const DEFAULT_BRAND_ICON = '/app-icon.png'

const COMPOSER_PLACEHOLDER_META = 'pointer-composer-placeholder'
const COMPOSER_ADD_MENU_ENABLED_META = 'pointer-composer-add-menu-enabled'
const WELCOME_TIP_TITLE_META = 'pointer-welcome-tip-title'
const WELCOME_TIP_BODY_META = 'pointer-welcome-tip-body'
const TURN_ELAPSED_ACTIVE_META = 'pointer-turn-elapsed-active'
const TURN_ELAPSED_DONE_META = 'pointer-turn-elapsed-done'
const BRAND_NAME_META = 'pointer-brand-name'
const BRAND_ICON_META = 'pointer-brand-icon'

/** Stock Chinese placeholders that must not override the UI locale catalog. */
const STOCK_ZH_COMPOSER_PLACEHOLDERS = new Set([
  '告诉我你想做什么',
  '有什么可以帮你？',
  '输入消息…',
  '输入消息...'
])

function readMeta(name: string): string | null {
  if (typeof document === 'undefined') return null
  const meta = document
    .querySelector(`meta[name="${name}"]`)
    ?.getAttribute('content')
    ?.trim()
  return meta || null
}

function readViteString(key: string): string | null {
  const value = (import.meta.env as Record<string, unknown>)[key]
  if (typeof value === 'string' && value.trim()) return value.trim()
  return null
}

function parseBooleanFlag(raw: string | null, fallback: boolean): boolean {
  if (!raw) return fallback
  const normalized = raw.trim().toLowerCase()
  if (['0', 'false', 'off', 'no', 'disabled'].includes(normalized)) return false
  if (['1', 'true', 'on', 'yes', 'enabled'].includes(normalized)) return true
  return fallback
}

/**
 * Whether the composer `+` opens the add menu. Default true.
 * When false, `+` is a quick path to the attachment picker.
 */
export function resolveComposerAddMenuEnabled(): boolean {
  return parseBooleanFlag(
    readViteString('VITE_COMPOSER_ADD_MENU_ENABLED')
      ?? readMeta(COMPOSER_ADD_MENU_ENABLED_META),
    true
  )
}

/**
 * Composer empty-state placeholder for the default (logged-in + key) case.
 * UI locale catalog is authoritative. Vite / meta branding applies only when
 * it is a custom white-label string (not a stock Chinese product default).
 */
export function resolveComposerPlaceholder(): string {
  const branded =
    readViteString('VITE_COMPOSER_PLACEHOLDER') ?? readMeta(COMPOSER_PLACEHOLDER_META)
  const localized = defaultComposerPlaceholder()
  if (!branded || STOCK_ZH_COMPOSER_PLACEHOLDERS.has(branded)) return localized
  return branded
}

export type WelcomeTip = {
  title: string | null
  body: string | null
}

/**
 * Brand-new empty conversation tip (Web branding).
 * Priority: Vite → server-injected meta. Missing both → no tip.
 */
export function resolveWelcomeTip(): WelcomeTip | null {
  const title =
    readViteString('VITE_WELCOME_TIP_TITLE')
    ?? readMeta(WELCOME_TIP_TITLE_META)
  const body =
    readViteString('VITE_WELCOME_TIP_BODY')
    ?? readMeta(WELCOME_TIP_BODY_META)
  if (!title && !body) return null
  return { title, body }
}

export type TurnElapsedPhase = 'active' | 'done'

/**
 * Turn elapsed chip prefix. Default follows UI locale (`chat.workPrefix`).
 * Custom Vite / meta branding still wins for white-label builds.
 */
export function resolveTurnElapsedPrefix(phase: TurnElapsedPhase): string {
  if (phase === 'active') {
    return (
      readViteString('VITE_TURN_ELAPSED_ACTIVE')
      ?? readMeta(TURN_ELAPSED_ACTIVE_META)
      ?? t('chat.workPrefix')
    )
  }
  return (
    readViteString('VITE_TURN_ELAPSED_DONE')
    ?? readMeta(TURN_ELAPSED_DONE_META)
    ?? t('chat.workPrefix')
  )
}

/**
 * Sidebar / top-bar product name (`Pointer`).
 * Priority: Vite → server meta → default.
 */
export function resolveBrandName(): string {
  return (
    readViteString('VITE_BRAND_NAME')
    ?? readMeta(BRAND_NAME_META)
    ?? DEFAULT_BRAND_NAME
  )
}

/**
 * Brand icon for top-left and bottom-left (same logo).
 * Priority: Vite → server meta → `/app-icon.png`.
 */
export function resolveBrandIcon(): string {
  return (
    readViteString('VITE_BRAND_ICON')
    ?? readMeta(BRAND_ICON_META)
    ?? DEFAULT_BRAND_ICON
  )
}
