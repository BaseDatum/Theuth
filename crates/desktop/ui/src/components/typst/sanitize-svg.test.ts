import '../settings/test-dom'
import { describe, expect, test } from 'vitest'
import { sanitizeSvg, svgDataUrl } from './sanitize-svg'

const SVG = 'xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"'

describe('sanitizeSvg', () => {
  test('drops scripts, foreignObject, handlers and external hrefs; keeps glyph uses and data images', () => {
    const dirty = `<svg ${SVG} viewBox="0 0 10 10" onload="alert(1)">
      <script>alert(2)</script>
      <foreignObject><div>x</div></foreignObject>
      <defs><symbol id="g1"><path d="M0 0L1 1"/></symbol></defs>
      <use xlink:href="#g1" onclick="steal()"/>
      <image href="data:image/png;base64,AAAA"/>
      <image href="https://evil.example/pixel.png"/>
      <a href="javascript:alert(3)"><path d="M1 1"/></a>
      <style>@import url(https://evil.example/x.css); .a { fill: url(https://evil.example/f) }</style>
    </svg>`
    const clean = sanitizeSvg(dirty)
    expect(clean).not.toMatch(/script|foreignObject|onload|onclick|evil\.example|javascript:/i)
    expect(clean).toContain('xlink:href="#g1"')
    expect(clean).toContain('href="data:image/png;base64,AAAA"')
    expect(clean).toContain('<path d="M0 0L1 1"')
  })

  test('not an SVG: nothing to draw', () => {
    expect(sanitizeSvg('<html><body/></html>')).toBe('')
    expect(sanitizeSvg('<svg')).toBe('')
    expect(svgDataUrl('nope')).toBe('')
    expect(svgDataUrl(`<svg ${SVG}/>`)).toMatch(/^data:image\/svg\+xml;charset=utf-8,/)
  })
})
