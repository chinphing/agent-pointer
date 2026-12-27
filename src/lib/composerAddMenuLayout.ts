/**
 * 加号菜单（ComposerAddMenu）的定位计算。
 *
 * 与工具栏其他下拉（通用助手 / 模式）一致：菜单锚定在加号按钮上。
 * 展开方向完全按上下可用空间自适应（见 `chooseMenuDirection`），
 * `placement` 仅在找不到加号按钮时作为回退方向。
 * 抽成纯函数便于单测，不依赖真实布局。
 */

/** 朝下（down）时菜单与加号按钮的间距，对应 `mt-1`。 */
export const MENU_INLINE_GAP_PX = 4
/** 朝上（up）时菜单与加号按钮的间距，对应 `mb-2`。 */
export const MENU_FOOTER_GAP_PX = 8
/** 菜单与裁剪边界（视口 / 裁剪祖先）之间的留白。 */
export const MENU_EDGE_GAP_PX = 16
/** 菜单可用的最小高度。 */
export const MENU_MIN_HEIGHT_PX = 120

/** 调用方声明的偏好方向：footer 朝上，inline 朝下。 */
export type MenuPlacement = 'footer' | 'inline'
/** 解析后的实际展开方向。 */
export type MenuDirection = 'up' | 'down'

export interface MenuEdges {
  top: number
  bottom: number
}

export interface MenuRect extends MenuEdges {
  left: number
  right: number
}

export interface MenuClipLimits {
  topLimit: number
  bottomLimit: number
}

/**
 * 偏好方向：inline 朝下、footer 朝上。仅在找不到加号按钮、无法按空间自适应时作回退。
 */
export function preferredMenuDirection(preferred: MenuPlacement): MenuDirection {
  return preferred === 'inline' ? 'down' : 'up'
}

/**
 * 纯空间自适应的展开方向（不依赖 placement）：
 * 1. 下方放得下（belowSpace >= desiredHeight）→ down；
 * 2. 否则上方放得下（aboveSpace >= desiredHeight）→ up；
 * 3. 两侧都放不下选空间更大的一侧，相等时 down。
 */
export function chooseMenuDirection(
  desiredHeight: number,
  aboveSpace: number,
  belowSpace: number
): MenuDirection {
  if (belowSpace >= desiredHeight) return 'down'
  if (aboveSpace >= desiredHeight) return 'up'
  return aboveSpace > belowSpace ? 'up' : 'down'
}

/**
 * 菜单相对 shell（定位父级）的内联定位：
 * - down：`top = plus.bottom - shell.top + 4`、`left = plus.left - shell.left`（紧贴加号下方）
 * - up：`bottom = shell.bottom - plus.top + 8`、`left = plus.left - shell.left`（紧贴加号上方）
 */
export function addMenuAnchorStyle(
  direction: MenuDirection,
  shell: MenuRect,
  anchor: MenuRect
): { left: string; top?: string; bottom?: string } {
  const left = `${Math.max(0, Math.round(anchor.left - shell.left))}px`
  if (direction === 'down') {
    const top = Math.max(0, Math.round(anchor.bottom - shell.top + MENU_INLINE_GAP_PX))
    return { left, top: `${top}px` }
  }
  const bottom = Math.max(0, Math.round(shell.bottom - anchor.top + MENU_FOOTER_GAP_PX))
  return { left, bottom: `${bottom}px` }
}

/**
 * 加号上方 / 下方的可用空间，已扣掉与加号的间距和 MENU_EDGE_GAP_PX 边缘留白：
 * - aboveSpace = plus.top - 8 - topLimit - 16
 * - belowSpace = bottomLimit - plus.bottom - 4 - 16
 *
 * “放得下”判断（chooseMenuDirection）与 maxHeight 共用这一份口径，不再出现 16px 偏差。
 */
export function addMenuSpaces(
  anchor: MenuEdges,
  limits: MenuClipLimits
): { aboveSpace: number; belowSpace: number } {
  return {
    aboveSpace: anchor.top - MENU_FOOTER_GAP_PX - limits.topLimit - MENU_EDGE_GAP_PX,
    belowSpace: limits.bottomLimit - anchor.bottom - MENU_INLINE_GAP_PX - MENU_EDGE_GAP_PX
  }
}

/**
 * 菜单最大可用高度：`max(120, floor(space))`。
 * `space` 直接取 `addMenuSpaces` 算出的可用空间（已扣过边缘留白，此处不再重复扣）。
 */
export function addMenuMaxHeight(space: number): number {
  return Math.max(MENU_MIN_HEIGHT_PX, Math.floor(space))
}
