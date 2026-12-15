import { readFileSync } from 'node:fs'
import { describe, expect, test } from 'vitest'

describe('composer backdrop fade', () => {
  const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8')
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')

  test('defines a short --composer-fade-height, a drawer-line --composer-fade-anchor and theme-aware --composer-fade-color tokens', () => {
    const heightMatch = stripped.match(/--composer-fade-height:\s*(\d+)px\s*;/)
    expect(heightMatch).not.toBeNull()
    const px = Number(heightMatch![1])
    // The fade reaches 0 about 16px above the drawer line: never the old 56px that hid chat text.
    expect(px).toBeGreaterThanOrEqual(12)
    expect(px).toBeLessThanOrEqual(24)

    // No drawer: the line is the composer's top edge, i.e. the dock's top edge.
    expect(stripped).toMatch(/:root\s*\{[^}]*--composer-fade-anchor:\s*0px\s*;/)
    // Drawer present: the grabber pill's centre is the 24px dash row's midpoint, 12px below the dock's top edge. The
    // transcript wrapper and the dock both receive it (they are siblings, so neither inherits from the other).
    const anchored = [...stripped.matchAll(/([^{}]*\[data-dash-row\][^{}]*)\{([^}]*--composer-fade-anchor:\s*(\d+)px[^}]*)\}/g)]
    expect(anchored.length).toBeGreaterThan(0)
    for (const m of anchored) expect(Number(m[3])).toBe(12)
    const selectors = anchored.map((m) => m[1]!).join(',')
    expect(selectors).toMatch(/\[data-composer-dock\]:has\(\[data-dash-row\]\)/)
    expect(selectors).toMatch(/\+\s*\[data-composer-dock\]\s+\[data-dash-row\]/)

    expect(stripped).toMatch(/--composer-fade-color:\s*var\(--bg-page\)\s*;/)
    expect(stripped).toMatch(
      /html\[data-glass="on"\]:not\(\[data-window-glass="on"\]\)\s*\{[^}]*--composer-fade-color:\s*color-mix\(/,
    )
  })

  test('paints an eased gradient that is half strength at the drawer line and 0 at the top, with zero blur or animation', () => {
    const match = stripped.match(/\[data-composer-dock\]::before\s*\{([^}]*)\}/)
    expect(match).not.toBeNull()
    const body = match![1]!

    expect(body).toMatch(/pointer-events:\s*none/)
    expect(body).toMatch(/height:\s*var\(--composer-fade-height\)/)
    // The fade's bottom edge is the line: the anchor below the dock's top edge.
    expect(body).toMatch(/bottom:\s*calc\(100%\s*-\s*var\(--composer-fade-anchor\)\)/)
    expect(body).not.toMatch(/backdrop-filter/)
    expect(body).not.toMatch(/animation/)
    expect(body).not.toMatch(/#[0-9a-fA-F]{3,8}/)

    const gradMatch = body.match(/linear-gradient\(\s*to bottom,([\s\S]*?)\)\s*;/)
    expect(gradMatch).not.toBeNull()
    const gradientBody = gradMatch![1]!

    // Stops as [alpha, position%]: `transparent 0%`, `color-mix(... var(--composer-fade-color) N%, transparent) P%`, or the bare colour.
    const stops: Array<[number, number]> = []
    for (const m of gradientBody.matchAll(
      /(transparent|color-mix\(in oklab,\s*var\(--composer-fade-color\)\s*(\d+)%,\s*transparent\)|var\(--composer-fade-color\))\s+(\d+)%/g,
    )) {
      const alpha = m[1] === 'transparent' ? 0 : m[2] ? Number(m[2]) / 100 : 1
      stops.push([alpha, Number(m[3])])
    }
    // An eased multi-stop ramp, not a two-stop linear one.
    expect(stops.length).toBeGreaterThanOrEqual(5)
    expect(stops[0]).toEqual([0, 0])
    const [endAlpha, endPos] = stops[stops.length - 1]!
    expect(endPos).toBe(100)
    // Half strength exactly at the line (the fade's bottom edge); the dock below paints the rest to opaque.
    expect(endAlpha).toBeCloseTo(0.5, 2)
    for (let i = 1; i < stops.length; i++) {
      expect(stops[i]![0]).toBeGreaterThanOrEqual(stops[i - 1]![0])
      expect(stops[i]![1]).toBeGreaterThan(stops[i - 1]![1])
    }
    // Eased: still under a quarter strength at half the height, so the top of the ramp stays out of the way of text.
    const alphaAt = (pos: number) => {
      for (let i = 1; i < stops.length; i++) {
        const [a0, p0] = stops[i - 1]!
        const [a1, p1] = stops[i]!
        if (pos <= p1) return a0 + ((a1 - a0) * (pos - p0)) / (p1 - p0)
      }
      return endAlpha
    }
    expect(alphaAt(50)).toBeLessThan(0.25)
  })

  test('the dock is transparent down to the line and opaque below it', () => {
    const match = stripped.match(/\[data-composer-dock\]\s*\{([^}]*)\}/)
    expect(match).not.toBeNull()
    const body = match![1]!
    expect(body).toMatch(
      /background:\s*linear-gradient\(\s*to bottom,\s*transparent\s+var\(--composer-fade-anchor\),\s*var\(--composer-fade-color\)\s+var\(--composer-fade-anchor\)\s*\)/,
    )
    expect(body).not.toMatch(/#[0-9a-fA-F]{3,8}/)
  })

  test('the transcript scroller reaches the line under the dock and its last message clears the fade', () => {
    const scroller = stripped.match(/>\s*\.overflow-y-auto\s*\{([^}]*)\}/)
    expect(scroller).not.toBeNull()
    expect(scroller![1]).toMatch(/isolation:\s*isolate/)
    expect(scroller![1]).toMatch(/height:\s*calc\(100%\s*\+\s*var\(--composer-fade-anchor\)\)/)

    const pad = stripped.match(/>\s*\.overflow-y-auto\s*>\s*div\s*\{[^}]*padding-bottom:\s*calc\(var\(--composer-fade-height\)\s*\+\s*(\d+)px\)/)
    expect(pad, 'last message must clear the whole fade (height + a gap), measured from the line').not.toBeNull()
    expect(Number(pad![1])).toBeGreaterThanOrEqual(4)

    // The floating controls hang off the (unchanged) transcript root, so they keep their place; they stay above the fade.
    expect(stripped).toMatch(
      /\[data-composer-above\]:has\(\+\s*\[data-composer-dock\]\)[^{]*button\[aria-label="Scroll to bottom"\][\s\S]*?z-index:\s*1/,
    )
  })

  test('the transcript rules match the transcript root both beside the dock (talk) and one flex row above it (LiveSession)', () => {
    const rule = stripped.match(/([^{}]*)>\s*\.overflow-y-auto\s*\{[^}]*isolation/)
    expect(rule).not.toBeNull()
    expect(rule![1]).toMatch(/\[data-composer-above\]:has\(\+\s*\[data-composer-dock\]\)\s*>\s*div/)
    expect(rule![1]).toMatch(/\[data-composer-above\]:has\(\+\s*\[data-composer-dock\]\)/)
  })

  test('never uses unqualified div:has() subjects that trigger whole-DOM Blink style invalidations', () => {
    // An unqualified `div:has(+ [data-composer-dock] ...)` makes Blink walk every ancestor div on any
    // DOM mutation anywhere in the app (e.g. typing inside a 500-card whiteboard), causing >1s of
    // RecalcStyleDuration. Scope subjects to `[data-composer-above]` instead.
    expect(stripped).not.toMatch(/(?:^|[,(\n]\s*)div:has\(/m)
  })

  test('wires [data-composer-above] and [data-composer-dock] around <Transcript> in LiveSession, Transcript, and talk route', () => {
    for (const rel of ['../components/chat/LiveSession.tsx', '../routes/talk.$session.tsx']) {
      const src = readFileSync(new URL(rel, import.meta.url), 'utf8')
      const tIdx = src.indexOf('<Transcript')
      const dockIdx = src.indexOf('data-composer-dock=""')
      expect(tIdx, `Missing <Transcript> in ${rel}`).toBeGreaterThan(-1)
      expect(dockIdx, `Missing data-composer-dock in ${rel}`).toBeGreaterThan(tIdx)
    }
    for (const rel of [
      '../components/chat/LiveSession.tsx',
      '../components/chat/Transcript.tsx',
      '../dev/glass-fixture.tsx',
    ]) {
      const src = readFileSync(new URL(rel, import.meta.url), 'utf8')
      expect(src, `Missing data-composer-above in ${rel}`).toContain('data-composer-above=""')
    }
  })
})
