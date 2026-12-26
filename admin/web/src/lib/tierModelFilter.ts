/**
 * 档位矩阵的模型候选过滤。
 *
 * 图片/视频生成是单模型格子，候选必须带对应生成能力；其余分组仍可选全部模型。
 */
export interface TierModelOption {
  slug: string
  label: string
  providerId: string
  caps: {
    canGenerateImage: boolean
    canGenerateVideo: boolean
  }
}

export function tierModelOptionsForScene<T extends TierModelOption>(
  options: T[],
  group: string,
  scene: string
): T[] {
  if (group !== 'mediaGeneration') return options
  const cap = scene === 'image'
    ? 'canGenerateImage'
    : scene === 'video'
      ? 'canGenerateVideo'
      : null
  if (!cap) return options
  return options.filter((m) => m.caps[cap])
}
