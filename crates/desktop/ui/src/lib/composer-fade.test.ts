import { readFileSync } from 'node:fs'
import { describe, expect, test } from 'vitest'

describe('composer backdrop fade', () => {
  const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8')
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')

  test('defines tunable --composer-fade-height and theme-aware --composer-fade-color tokens', () => {
    const heightMatch = stripped.match(/--composer-fade-height:\s*(\d+)px\s*;/)
    expect(heightMatch).not.toBeNull()
    const px = Number(heightMatch![1])
    expect(px).toBeGreaterThanOrEqual(48)
    expect(px).toBeLessThanOrEqual(72)

    expect(stripped).toMatch(/--composer-fade-color:\s*var\(--bg-page\)\s*;/)
    expect(stripped).toMatch(
      /html\[data-glass="on"\]:not\(\[data-window-glass="on"\]\)\s*\{[^}]*--composer-fade-color:\s*color-mix\(/,
    )
  })

  test('paints an eased multi-stop, non-blocking gradient on [data-composer-dock]::before with zero blur or animation', () => {
    const match = stripped.match(/\[data-composer-dock\]::before\s*\{([^}]*)\}/)
    expect(match).not.toBeNull()
    const body = match![1]!

    expect(body).toMatch(/pointer-events:\s*none/)
    expect(body).toMatch(/height:\s*var\(--composer-fade-height\)/)
    expect(body).toMatch(/bottom:\s*100%/)
    expect(body).not.toMatch(/backdrop-filter/)
    expect(body).not.toMatch(/animation/)
    expect(body).not.toMatch(/#[0-9a-fA-F]{3,8}/)

    const gradMatch = body.match(/linear-gradient\(\s*to bottom,([\s\S]*?)\)\s*;/)
    expect(gradMatch).not.toBeNull()
    const gradientBody = gradMatch![1]!
    const stops = gradientBody.match(/\d+%/g) ?? []
    // At least 5 percentage positions for an eased multi-stop ramp (plus color-mix percentages).
    expect(stops.length).toBeGreaterThanOrEqual(5)
    expect(gradientBody).toContain('transparent 0%')
    expect(gradientBody).toContain('var(--composer-fade-color) 100%')
  })

  test('preserves last-message bottom clearance and floating scroll button stacking above the fade', () => {
    expect(stripped).toMatch(
      /div:has\(\+\s*\[data-composer-dock\]\)\s*>\s*\.overflow-y-auto\s*>\s*div\s*\{[^}]*padding-bottom:\s*calc\(var\(--composer-fade-height\)/,
    )
    expect(stripped).toMatch(
      /div:has\(\+\s*\[data-composer-dock\]\)\s*>\s*button\[aria-label="Scroll to bottom"\][\s\S]*?z-index:\s*1/,
    )
  })

  test('wires [data-composer-dock] directly after <Transcript> in LiveSession and talk route', () => {
    for (const rel of ['../components/chat/LiveSession.tsx', '../routes/talk.$session.tsx']) {
      const src = readFileSync(new URL(rel, import.meta.url), 'utf8')
      const tIdx = src.indexOf('<Transcript')
      const dockIdx = src.indexOf('data-composer-dock=""')
      expect(tIdx, `Missing <Transcript> in ${rel}`).toBeGreaterThan(-1)
      expect(dockIdx, `Missing data-composer-dock in ${rel}`).toBeGreaterThan(tIdx)
    }
  })
})
