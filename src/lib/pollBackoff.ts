/** 后台轮询失败时的退避节奏（成功立刻复位，不影响正常刷新体验）。 */

export type PollBackoffOptions = {
  /** 正常节奏：成功后的间隔，也是退避的起点。 */
  baseMs: number
  /** 退避上限，连续失败不会超过它。 */
  maxMs: number
}

/**
 * 下一次轮询间隔：成功 → 回到 `baseMs`；失败 → 翻倍，到 `maxMs` 封顶。
 *
 * 典型用法：1.5s 起步的 workspace 刷新失败后退成 3s → 6s → 12s → 24s → 30s，
 * 后端恢复后第一次成功就立刻回到 1.5s。纯函数，便于单测。
 */
export function nextPollDelayMs(
  currentMs: number,
  succeeded: boolean,
  options: PollBackoffOptions
): number {
  const baseMs = Math.max(1, options.baseMs)
  const maxMs = Math.max(baseMs, options.maxMs)
  if (succeeded) return baseMs
  const current = Number.isFinite(currentMs) && currentMs > 0 ? currentMs : baseMs
  return Math.min(maxMs, Math.max(baseMs * 2, current * 2))
}
