import '../components/settings/test-dom'
import { readFileSync } from 'node:fs'
import { afterEach, describe, expect, test, vi } from 'vitest'

const mockState = {
  container: 'web' as 'macos' | 'linux' | 'windows' | 'ios' | 'android' | 'web',
  setWindowGlassImpl: vi.fn<(enabled: boolean) => Promise<void>>(() => Promise.resolve()),
}

vi.mock('./platform', async (orig) => {
  const actual = await orig<typeof import('./platform')>()
  return {
    ...actual,
    container: () => mockState.container,
  }
})

vi.mock('./tauri', async (orig) => {
  const actual = await orig<typeof import('./tauri')>()
  return {
    ...actual,
    isIsland: () => false,
    isOverlay: () => false,
    setWindowGlass: (enabled: boolean) => mockState.setWindowGlassImpl(enabled),
  }
})

import { initLiquidGlass, LIQUID_GLASS_KEY, useLiquidGlass, WINDOW_GLASS_KEY } from './liquid-glass'

const flushMicrotasks = () => new Promise<void>((resolve) => setTimeout(resolve, 0))

afterEach(() => {
  vi.unstubAllEnvs()
  localStorage.clear()
  mockState.container = 'web'
  mockState.setWindowGlassImpl.mockReset()
  mockState.setWindowGlassImpl.mockImplementation(() => Promise.resolve())
  document.documentElement.removeAttribute('data-glass')
  document.documentElement.removeAttribute('data-window-glass')
  useLiquidGlass.setState({ enabled: false, windowGlass: true })
})

describe('liquid-glass store and DOM attributes', () => {
  test('defaults to off, toggles html[data-glass="on"], and persists to localStorage', () => {
    initLiquidGlass()
    expect(useLiquidGlass.getState().enabled).toBe(false)
    expect(useLiquidGlass.getState().windowGlass).toBe(true)
    expect(document.documentElement.getAttribute('data-glass')).toBeNull()
    expect(document.documentElement.getAttribute('data-window-glass')).toBeNull()

    useLiquidGlass.getState().setEnabled(true)
    expect(useLiquidGlass.getState().enabled).toBe(true)
    expect(localStorage.getItem(LIQUID_GLASS_KEY)).toBe('true')
    expect(document.documentElement.getAttribute('data-glass')).toBe('on')
    // On web, native window glass is never enabled.
    expect(mockState.setWindowGlassImpl).not.toHaveBeenCalled()
    expect(document.documentElement.getAttribute('data-window-glass')).toBeNull()

    useLiquidGlass.getState().setEnabled(false)
    expect(useLiquidGlass.getState().enabled).toBe(false)
    expect(localStorage.getItem(LIQUID_GLASS_KEY)).toBe('false')
    expect(document.documentElement.getAttribute('data-glass')).toBeNull()
    expect(document.documentElement.getAttribute('data-window-glass')).toBeNull()
  })

  test('initLiquidGlass applies stored localStorage value synchronously before render', () => {
    localStorage.setItem(LIQUID_GLASS_KEY, 'true')
    initLiquidGlass()
    expect(useLiquidGlass.getState().enabled).toBe(true)
    expect(document.documentElement.getAttribute('data-glass')).toBe('on')
  })

  test('syncs across windows on storage events', () => {
    initLiquidGlass()
    localStorage.setItem(LIQUID_GLASS_KEY, 'true')
    window.dispatchEvent(new window.StorageEvent('storage', { key: LIQUID_GLASS_KEY, newValue: 'true' }))
    expect(useLiquidGlass.getState().enabled).toBe(true)
    expect(document.documentElement.getAttribute('data-glass')).toBe('on')

    localStorage.setItem(LIQUID_GLASS_KEY, 'false')
    window.dispatchEvent(new window.StorageEvent('storage', { key: LIQUID_GLASS_KEY, newValue: 'false' }))
    expect(useLiquidGlass.getState().enabled).toBe(false)
    expect(document.documentElement.getAttribute('data-glass')).toBeNull()
  })

  test('on macOS desktop, sets html[data-window-glass="on"] only after setWindowGlass(true) resolves', async () => {
    mockState.container = 'macos'
    let resolveInvoke!: () => void
    mockState.setWindowGlassImpl.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          resolveInvoke = resolve
        }),
    )

    initLiquidGlass()
    useLiquidGlass.getState().setEnabled(true)

    expect(document.documentElement.getAttribute('data-glass')).toBe('on')
    // Not set until the Tauri invoke resolves OK.
    expect(document.documentElement.getAttribute('data-window-glass')).toBeNull()
    expect(mockState.setWindowGlassImpl).toHaveBeenCalledWith(true)

    resolveInvoke()
    await flushMicrotasks()
    expect(document.documentElement.getAttribute('data-window-glass')).toBe('on')

    // Disabling windowGlass removes the attribute and calls setWindowGlass(false) while keeping CSS glass on.
    useLiquidGlass.getState().setWindowGlass(false)
    expect(localStorage.getItem(WINDOW_GLASS_KEY)).toBe('false')
    expect(document.documentElement.getAttribute('data-glass')).toBe('on')
    expect(document.documentElement.getAttribute('data-window-glass')).toBeNull()
    expect(mockState.setWindowGlassImpl).toHaveBeenLastCalledWith(false)

    // Re-enabling windowGlass re-invokes setWindowGlass(true).
    useLiquidGlass.getState().setWindowGlass(true)
    await flushMicrotasks()
    expect(document.documentElement.getAttribute('data-window-glass')).toBe('on')

    // Turning glass off calls setWindowGlass(false) and removes both attributes.
    useLiquidGlass.getState().setEnabled(false)
    expect(document.documentElement.getAttribute('data-glass')).toBeNull()
    expect(document.documentElement.getAttribute('data-window-glass')).toBeNull()
    expect(mockState.setWindowGlassImpl).toHaveBeenLastCalledWith(false)
  })

  test('leaves html[data-window-glass] off gracefully when setWindowGlass rejects', async () => {
    mockState.container = 'macos'
    mockState.setWindowGlassImpl.mockRejectedValueOnce(new Error('Command set_window_glass not found'))

    initLiquidGlass()
    useLiquidGlass.getState().setEnabled(true)
    await flushMicrotasks()

    expect(document.documentElement.getAttribute('data-glass')).toBe('on')
    expect(document.documentElement.getAttribute('data-window-glass')).toBeNull()
  })

  test('VITE_GLASS_DEFAULT=on defaults glass on in dev when localStorage has no value, while explicit localStorage overrides it', () => {
    vi.stubEnv('VITE_GLASS_DEFAULT', 'on')
    initLiquidGlass()
    expect(useLiquidGlass.getState().enabled).toBe(true)
    expect(document.documentElement.getAttribute('data-glass')).toBe('on')

    // User explicitly turns glass off: persisted false overrides the dev default.
    useLiquidGlass.getState().setEnabled(false)
    expect(localStorage.getItem(LIQUID_GLASS_KEY)).toBe('false')
    initLiquidGlass()
    expect(useLiquidGlass.getState().enabled).toBe(false)
    expect(document.documentElement.getAttribute('data-glass')).toBeNull()
  })
})

describe('liquid-glass.css guards', () => {
  const css = readFileSync(new URL('../styles/liquid-glass.css', import.meta.url), 'utf8')
  const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '')

  /** Extract every `{ selectorList, body }` rule block, unwrapping nested `@media` / `@supports` wrappers. */
  function extractRules(source: string): { selector: string; body: string }[] {
    const out: { selector: string; body: string }[] = []
    let i = 0
    while (i < source.length) {
      const open = source.indexOf('{', i)
      if (open === -1) break
      const prelude = source.slice(i, open).trim()
      let depth = 1
      let j = open + 1
      while (j < source.length && depth > 0) {
        if (source[j] === '{') depth++
        else if (source[j] === '}') depth--
        j++
      }
      const body = source.slice(open + 1, j - 1)
      if (prelude.startsWith('@')) {
        out.push(...extractRules(body))
      } else if (prelude) {
        out.push({ selector: prelude, body })
      }
      i = j
    }
    return out
  }

  /** Split a CSS selector list by top-level commas (ignoring commas inside `:is(...)` / `:not(...)`). */
  function splitSelectors(selectorList: string): string[] {
    const parts: string[] = []
    let depth = 0
    let start = 0
    for (let i = 0; i < selectorList.length; i++) {
      const ch = selectorList[i]
      if (ch === '(') depth++
      else if (ch === ')') depth--
      else if (ch === ',' && depth === 0) {
        parts.push(selectorList.slice(start, i).trim())
        start = i + 1
      }
    }
    parts.push(selectorList.slice(start).trim())
    return parts.filter(Boolean)
  }

  test('includes prefers-reduced-transparency and prefers-contrast fallbacks that drop backdrop-filter', () => {
    expect(stripped).toMatch(/@media\s*\(\s*prefers-reduced-transparency\s*:\s*reduce\s*\)/)
    expect(stripped).toMatch(/@media\s*\(\s*prefers-contrast\s*:\s*more\s*\)/)
    const rtBlock = stripped.slice(stripped.indexOf('prefers-reduced-transparency'))
    expect(rtBlock).toMatch(/backdrop-filter\s*:\s*none/)
    const hcBlock = stripped.slice(stripped.indexOf('prefers-contrast'))
    expect(hcBlock).toMatch(/backdrop-filter\s*:\s*none/)
  })

  test('every backdrop-filter rule is strictly scoped under html[data-glass="on"] and pairs -webkit-backdrop-filter', () => {
    const rules = extractRules(stripped)
    const blurRules = rules.filter((r) => /backdrop-filter\s*:/.test(r.body))
    expect(blurRules.length).toBeGreaterThan(0)
    for (const rule of blurRules) {
      for (const sel of splitSelectors(rule.selector)) {
        expect(sel, `Unscoped backdrop-filter selector: ${sel}`).toMatch(/^html\[data-glass="on"\]/)
      }
      expect(rule.body).toMatch(/-webkit-backdrop-filter\s*:/)
      expect(rule.body).toMatch(/(?<!-)backdrop-filter\s*:/)
    }
  })

  test('never applies backdrop-filter to cell toolbars or Trellis pane/group/surface layers', () => {
    const rules = extractRules(stripped).filter((r) => /backdrop-filter\s*:\s*(?!none)/.test(r.body))
    for (const rule of rules) {
      expect(rule.selector).not.toMatch(/role=["']toolbar["']/)
      expect(rule.selector).not.toMatch(/data-trellis-part=["'](panel|group|surface|content)["']/)
    }
  })

  test('top bar spans sidebar + content without double-blurring sidebar-inner or rail-surface', () => {
    const blurRules = extractRules(stripped).filter((r) => /backdrop-filter\s*:\s*blur/.test(r.body))
    const blurredSelectors = blurRules.flatMap((r) => splitSelectors(r.selector))
    // Neither `sidebar-inner` nor `rail-surface` carries a blur (blur lives on the separate header and body siblings).
    expect(blurredSelectors.some((s) => s.includes('sidebar-inner'))).toBe(false)
    expect(blurredSelectors.some((s) => s.includes('rail-surface'))).toBe(false)
    // Top bar covers sidebar header, rail header, chat header, and 52px route headers.
    expect(blurredSelectors.some((s) => s.includes('[data-glass-bar="window"]'))).toBe(true)
    expect(blurredSelectors.some((s) => s.includes('[data-sidebar="rail-header"]'))).toBe(true)
    expect(blurredSelectors.some((s) => s.includes('[data-slot="sidebar-header"]'))).toBe(true)
    expect(blurredSelectors.some((s) => s.includes('header[data-header-tier]'))).toBe(true)
  })
})
