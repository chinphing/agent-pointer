import { describe, expect, it } from 'vitest'
import { canViewVersions, nextPatchVersion } from './resourceVersions'

const only = (...perms: string[]) => (p: string) => perms.includes(p)

describe('canViewVersions', () => {
  it('技能行按 skill:read 判断', () => {
    expect(canViewVersions('skill', only('skill:read'))).toBe(true)
    expect(canViewVersions('skill', only('plugin:read'))).toBe(false)
  })

  it('插件行按 plugin:read 判断', () => {
    expect(canViewVersions('plugin', only('plugin:read'))).toBe(true)
    expect(canViewVersions('plugin', only('skill:read'))).toBe(false)
  })

  it('连接器行按 connector:read 判断', () => {
    expect(canViewVersions('connector', only('connector:read'))).toBe(true)
    expect(canViewVersions('connector', only('plugin:read'))).toBe(false)
  })

  it('其他资源类型没有版本历史入口', () => {
    expect(canViewVersions('model', only('model:read', 'skill:read', 'plugin:read'))).toBe(false)
    expect(canViewVersions('provider', only('provider:read'))).toBe(false)
    expect(canViewVersions('tier_profile', only('model:read'))).toBe(false)
  })
})

describe('nextPatchVersion', () => {
  it('新资源从 1.0.0 开始', () => {
    expect(nextPatchVersion([])).toBe('1.0.0')
    expect(nextPatchVersion(['v2', 'latest', '1.0'])).toBe('1.0.0')
  })

  it('取现有最大 X.Y.Z 的 patch +1', () => {
    expect(nextPatchVersion(['1.0.0'])).toBe('1.0.1')
    expect(nextPatchVersion(['1.0.9', '1.2.3', '1.1.9', 'v9.9.9'])).toBe('1.2.4')
  })

  it('候选已存在时继续 +1', () => {
    expect(nextPatchVersion(['1.0.0', '1.0.1', '1.0.2'])).toBe('1.0.3')
  })
})
