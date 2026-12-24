import { describe, expect, it } from 'vitest'
import { connectorAvatarSrc, expertAvatarSrc } from './summonAvatars'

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
