/**
 * 媒体生成模型下拉的选项辅助。
 *
 * 保存值可能指向一个当前平台目录里已下发的候选之外的模型（例如换了平台、
 * 服务商下线）。直接把这个值绑到 `<select :value>` 上时，没有任何 `<option>`
 * 匹配，浏览器会停在 `selectedIndex = -1`（空白）；之后切到平台默认（空值）时
 * Vue 比较 `el.value` 与 `''` 相等会跳过写入，空白会一直留着。
 * 这里补一个同值的兜底选项，让选中态始终有落点。
 */
export interface MediaGenerationOption {
  value: string
  label: string
}

export interface MediaGenerationUnavailableOption {
  value: string
  model: string
}

export function mediaGenOptionValue(providerId: string, model: string): string {
  return `${providerId}:${model}`
}

/** 当前值不在候选里时返回兜底选项；空值或已有匹配项时返回 null。 */
export function mediaGenUnavailableOption(
  current: string,
  candidateValues: readonly string[]
): MediaGenerationUnavailableOption | null {
  if (!current) return null
  if (candidateValues.includes(current)) return null
  const sep = current.indexOf(':')
  return {
    value: current,
    model: sep >= 0 ? current.slice(sep + 1) : current
  }
}
