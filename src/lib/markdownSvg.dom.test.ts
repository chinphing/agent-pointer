// @vitest-environment happy-dom

import { describe, expect, it } from 'vitest'
import {
  applySvgMountLayout,
  intrinsicSvgSizeFromViewBox,
  sanitizeSvgMarkup,
} from './markdownSvg'

describe('sanitizeSvgMarkup (DOMParser)', () => {
  it('accepts a closed diagram whose text contains a raw query-string ampersand', () => {
    const raw = `<svg viewBox="0 0 400 40" xmlns="http://www.w3.org/2000/svg" role="img">
  <text x="10" y="24">spa/.../requestid=903539&sessionkey=abc</text>
</svg>`
    const parsed = sanitizeSvgMarkup(raw)
    expect(parsed.ok).toBe(true)
    if (!parsed.ok) return
    expect(parsed.svg).toContain('&amp;sessionkey')
    const doc = new DOMParser().parseFromString(parsed.svg, 'image/svg+xml')
    expect(doc.querySelector('parsererror')).toBeNull()
    expect(doc.querySelector('text')?.textContent).toContain(
      'requestid=903539&sessionkey=abc'
    )
  })
})

describe('applySvgMountLayout cropToContent', () => {
  it('crops mermaid-style empty viewBox padding', () => {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
    svg.setAttribute('viewBox', '0 0 800 600')
    svg.setAttribute('width', '100%')
    svg.style.maxWidth = '800px'
    const plate = document.createElementNS('http://www.w3.org/2000/svg', 'rect')
    plate.setAttribute('x', '0')
    plate.setAttribute('y', '0')
    plate.setAttribute('width', '800')
    plate.setAttribute('height', '600')
    plate.getBBox = () =>
      ({
        x: 0,
        y: 0,
        width: 800,
        height: 600,
        top: 0,
        left: 0,
        right: 800,
        bottom: 600,
        toJSON: () => ({}),
      }) as DOMRect
    const g = document.createElementNS('http://www.w3.org/2000/svg', 'g')
    g.getBBox = () =>
      ({
        x: 120,
        y: 200,
        width: 400,
        height: 220,
        top: 200,
        left: 120,
        right: 520,
        bottom: 420,
        toJSON: () => ({}),
      }) as DOMRect
    svg.appendChild(plate)
    svg.appendChild(g)
    applySvgMountLayout(svg, { cropToContent: true })
    const vb = intrinsicSvgSizeFromViewBox(svg.getAttribute('viewBox'))
    expect(vb).not.toBeNull()
    expect(vb!.x).toBe(104)
    expect(vb!.y).toBe(184)
    expect(vb!.width).toBe(432)
    expect(vb!.height).toBe(252)
    // Cropped size is the preferred width; the 100% cap keeps it inside the card.
    expect(svg.style.width).toBe('432px')
    expect(svg.style.maxWidth).toBe('100%')
  })

  it('maps translated Mermaid groups into root user space before crop', () => {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg') as SVGSVGElement
    svg.setAttribute('viewBox', '0 0 400 500')
    // Identity root CTM; child CTM translates local (0,0) down by 180.
    const identity = {
      a: 1, b: 0, c: 0, d: 1, e: 0, f: 0,
      multiply(other: DOMMatrix) {
        return {
          a: other.a, b: other.b, c: other.c, d: other.d, e: other.e, f: other.f,
          inverse() {
            return {
              a: 1, b: 0, c: 0, d: 1, e: -other.e, f: -other.f,
              multiply(m: DOMMatrix) {
                return {
                  a: m.a, b: m.b, c: m.c, d: m.d,
                  e: m.e + this.e,
                  f: m.f + this.f
                } as DOMMatrix
              }
            } as DOMMatrix
          }
        } as DOMMatrix
      },
      inverse() {
        return this as unknown as DOMMatrix
      }
    } as unknown as DOMMatrix
    svg.getCTM = () => identity
    svg.createSVGPoint = () =>
      ({
        x: 0,
        y: 0,
        matrixTransform(m: DOMMatrix) {
          return { x: this.x + m.e, y: this.y + m.f, matrixTransform() { return this } }
        }
      }) as DOMPoint

    const g = document.createElementNS('http://www.w3.org/2000/svg', 'g') as SVGGraphicsElement
    g.getBBox = () =>
      ({
        x: 10,
        y: 0,
        width: 200,
        height: 120,
        top: 0,
        left: 10,
        right: 210,
        bottom: 120,
        toJSON: () => ({})
      }) as DOMRect
    g.getCTM = () =>
      ({
        a: 1, b: 0, c: 0, d: 1, e: 40, f: 180
      }) as DOMMatrix
    svg.appendChild(g)

    applySvgMountLayout(svg, { cropToContent: true })
    const vb = intrinsicSvgSizeFromViewBox(svg.getAttribute('viewBox'))
    expect(vb).not.toBeNull()
    // Content paints at (50, 180)-(250, 300); pad 16.
    expect(vb!.x).toBe(34)
    expect(vb!.y).toBe(164)
    expect(vb!.width).toBe(232)
    expect(vb!.height).toBe(152)
  })
})

describe('bare <svg> blocks', () => {
  it('routes a pasted bare <svg> block through the diagram host', async () => {
    // Regression: raw SVG has a viewBox ratio but no intrinsic width, so CSS
    // resolved `width: auto` against the container — the same as `width: 100%`.
    // Inside a `w-fit` user bubble that contributed no max-content, so the
    // diagram collapsed to a thumbnail.
    const { parseMarkdown } = await import('./markdownConfig')
    const html = parseMarkdown(
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 120">' +
        '<rect x="0" y="0" width="300" height="120" fill="#fff"/></svg>'
    )
    expect(html).toContain('class="md-svg group"')
    expect(html).toContain('data-svg-config=')
  })
})

describe('applySvgMountLayout default path trims dead canvas', () => {
  const box = (x: number, y: number, width: number, height: number) =>
    ({ x, y, width, height, top: y, left: x, right: x + width, bottom: y + height, toJSON: () => ({}) }) as DOMRect

  it('trims a bloated pasted viewBox down to the drawing', () => {
    // Real case: a diagram copied out of an older render carried
    // viewBox="-16 -16 1632 1352" for a 1600x400 drawing, so the card painted a
    // tall blank slab under the flowchart.
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
    svg.setAttribute('viewBox', '-16 -16 1632 1352')
    const bg = document.createElementNS('http://www.w3.org/2000/svg', 'rect')
    bg.getBBox = () => box(0, 0, 1600, 400)
    const g = document.createElementNS('http://www.w3.org/2000/svg', 'g')
    g.getBBox = () => box(40, 150, 1520, 100)
    svg.appendChild(bg)
    svg.appendChild(g)
    applySvgMountLayout(svg)
    const vb = intrinsicSvgSizeFromViewBox(svg.getAttribute('viewBox'))
    expect(vb).not.toBeNull()
    expect(vb!.width).toBe(1632)
    expect(vb!.height).toBe(432)
  })

  it('keeps the authored box when the gutter is just padding', () => {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
    svg.setAttribute('viewBox', '-16 -16 832 572')
    const bg = document.createElementNS('http://www.w3.org/2000/svg', 'rect')
    bg.getBBox = () => box(0, 0, 800, 540)
    svg.appendChild(bg)
    applySvgMountLayout(svg)
    expect(svg.getAttribute('viewBox')).toBe('-16 -16 832 572')
  })
})

describe('applySvgMountLayout viewBox growth', () => {
  const NS = 'http://www.w3.org/2000/svg'
  const rectBox = (x: number, y: number, width: number, height: number) =>
    ({
      x,
      y,
      width,
      height,
      top: y,
      left: x,
      right: x + width,
      bottom: y + height,
      toJSON: () => ({}),
    }) as DOMRect

  function svgWithBBox(bbox: DOMRect): SVGElement {
    const svg = document.createElementNS(NS, 'svg') as SVGElement
    svg.setAttribute('viewBox', '0 0 800 540')
    const rect = document.createElementNS(NS, 'rect') as SVGGraphicsElement
    rect.getBBox = () => bbox
    svg.appendChild(rect)
    return svg
  }

  it('keeps the authored viewBox when the content fits it exactly', () => {
    // Regression: padding every edge unconditionally added 32px of height and
    // shifted every diagram 16px down even when nothing overflowed.
    const svg = svgWithBBox(rectBox(0, 0, 800, 540))
    applySvgMountLayout(svg)
    expect(svg.getAttribute('viewBox')).toBe('0 0 800 540')
  })

  it('ignores a getBBox that would grow the box far past the cap', () => {
    // Regression: an unlaid-out node reports garbage (here 310px taller), and
    // the expansion is permanent — the card kept ~300px of dead space.
    const svg = svgWithBBox(rectBox(0, -50, 800, 850))
    applySvgMountLayout(svg)
    expect(svg.getAttribute('viewBox')).toBe('0 0 800 540')
  })

  it('pads only the edge the content crosses', () => {
    const svg = svgWithBBox(rectBox(0, 0, 830, 540))
    applySvgMountLayout(svg)
    const vb = intrinsicSvgSizeFromViewBox(svg.getAttribute('viewBox'))
    expect(vb).not.toBeNull()
    expect(vb!.x).toBe(0)
    expect(vb!.y).toBe(0)
    expect(vb!.width).toBe(846)
    expect(vb!.height).toBe(540)
  })
})
