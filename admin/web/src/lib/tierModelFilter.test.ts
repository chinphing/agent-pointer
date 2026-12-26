import { describe, expect, it } from 'vitest'
import { tierModelOptionsForScene } from './tierModelFilter'

const models = [
  {
    slug: 'qwen3.5-plus',
    label: 'Qwen 3.5 Plus',
    providerId: 'qwen',
    caps: { canGenerateImage: false, canGenerateVideo: false },
  },
  {
    slug: 'wan2.7-image-pro',
    label: 'Wan 2.7 Image',
    providerId: 'qwen',
    caps: { canGenerateImage: true, canGenerateVideo: false },
  },
  {
    slug: 'happyhorse-1.0-t2v',
    label: 'HappyHorse T2V',
    providerId: 'qwen',
    caps: { canGenerateImage: false, canGenerateVideo: true },
  },
]

describe('tierModelOptionsForScene', () => {
  it('图片生成只保留 canGenerateImage 模型', () => {
    expect(
      tierModelOptionsForScene(models, 'mediaGeneration', 'image').map((m) => m.slug)
    ).toEqual(['wan2.7-image-pro'])
  })

  it('视频生成只保留 canGenerateVideo 模型', () => {
    expect(
      tierModelOptionsForScene(models, 'mediaGeneration', 'video').map((m) => m.slug)
    ).toEqual(['happyhorse-1.0-t2v'])
  })

  it('其他分组不按生成能力过滤', () => {
    expect(
      tierModelOptionsForScene(models, 'agentModeLlm', 'general').map((m) => m.slug)
    ).toEqual(['qwen3.5-plus', 'wan2.7-image-pro', 'happyhorse-1.0-t2v'])
  })
})
