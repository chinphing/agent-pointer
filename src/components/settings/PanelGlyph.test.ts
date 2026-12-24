// @vitest-environment node
//
// PanelGlyph 是设置页 / 加号菜单共用的头像组件：有图显示图片，无图或加载失败
// 回退首字母色块；加号菜单用 xs 尺寸。
import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'

const glyph = readFileSync(new URL('./PanelGlyph.vue', import.meta.url), 'utf8')

describe('PanelGlyph', () => {
  it('supports xs size for compact menus', () => {
    expect(glyph).toContain("size?: 'lg' | 'md' | 'sm' | 'xs'")
    expect(glyph).toContain("if (props.size === 'xs')")
  })

  it('falls back to the initial tile when the image fails to load', () => {
    expect(glyph).toContain('imageFailed')
    expect(glyph).toContain('@error="imageFailed = true"')
    expect(glyph).toContain('showImage')
    expect(glyph).toContain('{{ initial }}')
  })
})
