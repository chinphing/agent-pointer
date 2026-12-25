import { describe, expect, it } from 'vitest'
import {
  connectorAvatarSrc,
  connectorMarketAvatarSrc,
  expertAvatarSrc,
  orgPluginAvatarSrc,
  skillAvatarSrc,
  skillOrgAvatarSrc
} from './summonAvatars'

describe('connectorAvatarSrc', () => {
  it('returns null when the connector has no avatar path', () => {
    expect(connectorAvatarSrc('demo', null)).toBeNull()
    expect(connectorAvatarSrc('demo', undefined)).toBeNull()
    expect(connectorAvatarSrc('demo', '   ')).toBeNull()
  })

  it('points at the connector avatar route on web and encodes the id', () => {
    expect(connectorAvatarSrc('a/b', '/tmp/avatar.png')).toBe('/api/connectors/a%2Fb/avatar')
  })

  it('mirrors expertAvatarSrc route logic', () => {
    expect(expertAvatarSrc('p', '/tmp/avatar.png')).toBe('/api/plugins/p/avatar')
  })
})

describe('connectorMarketAvatarSrc', () => {
  it('points at the local market avatar route on web and encodes the slug', () => {
    expect(connectorMarketAvatarSrc('a/b', null)).toBe('/api/connectors/market/a%2Fb/avatar')
    expect(connectorMarketAvatarSrc('feishu', '/tmp/cached')).toBe(
      '/api/connectors/market/feishu/avatar'
    )
  })
})

describe('skillAvatarSrc', () => {
  it('returns null when the skill has no avatar path', () => {
    expect(skillAvatarSrc('travel', null)).toBeNull()
    expect(skillAvatarSrc('travel', undefined)).toBeNull()
    expect(skillAvatarSrc('travel', '   ')).toBeNull()
  })

  it('points at the skill avatar route on web and encodes the id', () => {
    expect(skillAvatarSrc('a/b', '/tmp/avatar.png')).toBe('/api/skills/a%2Fb/avatar')
    expect(skillAvatarSrc('travel', '/tmp/avatar.png')).toBe('/api/skills/travel/avatar')
  })
})

describe('skillOrgAvatarSrc', () => {
  it('points at the local org-skill avatar route on web and encodes the slug', () => {
    expect(skillOrgAvatarSrc('a/b', null)).toBe('/api/skills/available/a%2Fb/avatar')
    expect(skillOrgAvatarSrc('travel', '/tmp/cached')).toBe('/api/skills/available/travel/avatar')
  })
})

describe('orgPluginAvatarSrc', () => {
  it('points at the local org-plugin avatar route on web and encodes the slug', () => {
    expect(orgPluginAvatarSrc('a/b', null)).toBe('/api/plugins/org/a%2Fb/avatar')
    expect(orgPluginAvatarSrc('expert', '/tmp/cached')).toBe('/api/plugins/org/expert/avatar')
  })
})
