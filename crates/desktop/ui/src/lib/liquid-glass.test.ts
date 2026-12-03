import '../components/settings/test-dom'
import { readFileSync } from 'node:fs'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from '../components/ui/dropdown-menu'

const mockState = {
  container: 'web' as 'macos' | 'linux' | 'windows' | 'ios' | 'android' | 'web',
  isTauri: false,
  invokeImpl: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<void>>(() => Promise.resolve()),
  setWindowGlassImpl: vi.fn<(enabled: boolean) => Promise<void>>(() => Promise.resolve()),
}

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (cmd: string, args?: Record<string, unknown>) => mockState.invokeImpl(cmd, args),
}))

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
    isTauri: () => mockState.isTauri,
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
  mockState.isTauri = false
  mockState.invokeImpl.mockReset()
  mockState.invokeImpl.mockImplementation(() => Promise.resolve())
  mockState.setWindowGlassImpl.mockReset()
  mockState.setWindowGlassImpl.mockImplementation(() => Promise.resolve())
  document.documentElement.classList.remove('dark')
  document.documentElement.removeAttribute('data-glass')
  document.documentElement.removeAttribute('data-window-glass')
  document.body.innerHTML = ''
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

  test('on macOS desktop, sets html[data-window-glass="on"] only after setWindowGlass(true) resolves and syncs theme', async () => {
    mockState.container = 'macos'
    mockState.isTauri = true
    document.documentElement.classList.add('dark')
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
    expect(mockState.invokeImpl).toHaveBeenLastCalledWith('set_window_glass', { enabled: true, dark: true })

    // Switching app theme updates native backdrop tint + appearance live.
    document.documentElement.classList.remove('dark')
    await flushMicrotasks()
    expect(mockState.invokeImpl).toHaveBeenLastCalledWith('set_window_glass', { enabled: true, dark: false })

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

  test('exposes top-level tunables matching 198 alphas and titlebar height for light and dark', () => {
    for (const token of [
      '--lg-base',
      '--lg-titlebar-h',
      '--lg-alpha-sidebar',
      '--lg-alpha-content',
      '--lg-alpha-overlay',
      '--lg-hairline',
      '--lg-composer-rim',
      '--lg-composer-rim-focus',
    ]) {
      expect(stripped).toContain(token)
    }
    expect(stripped).toMatch(/--lg-titlebar-h:\s*32px/)
    expect(stripped).toMatch(/--lg-alpha-sidebar:\s*62%/)
    expect(stripped).toMatch(/--lg-alpha-sidebar:\s*65%/)
    expect(stripped).toMatch(/--lg-alpha-content:\s*90%/)
  })

  test('scopes every [data-glass-header] top-strip rule under html[data-glass="on"], matches status-bar tint, and shifts sidebar below it', () => {
    const rules = extractRules(stripped)
    const stripRules = rules.filter((r) => r.selector.includes('data-glass-header'))
    expect(stripRules.length).toBeGreaterThan(0)
    for (const rule of stripRules) {
      for (const sel of splitSelectors(rule.selector)) {
        expect(sel, `Unscoped top-strip selector: ${sel}`).toMatch(/^html\[data-glass="on"\]/)
      }
      expect(rule.body).not.toMatch(/backdrop-filter\s*:\s*(?!none)/)
    }
    const barRule = stripRules.find((r) => r.selector.trim() === 'html[data-glass="on"] [data-glass-header]')
    expect(barRule).toBeDefined()
    expect(barRule!.body).toMatch(/height\s*:\s*var\(--lg-titlebar-h\)/)
    // Seamless over sidebar: no full-width bottom hairline on the strip itself; hairline sits only on content (`sidebar-inset`).
    expect(barRule!.body).toMatch(/border-bottom\s*:\s*none/)
    const insetTopRule = stripRules.find(
      (r) => r.selector.trim() === 'html[data-glass="on"] [data-shell-root]:has(> [data-glass-header]) [data-slot="sidebar-inset"]',
    )
    expect(insetTopRule).toBeDefined()
    expect(insetTopRule!.body).toMatch(/border-top\s*:\s*1px\s+solid\s+var\(--lg-hairline\)/)
    const sidebarHeaderRule = rules.find((r) => r.selector.trim() === 'html[data-glass="on"] [data-slot="sidebar-header"]')
    expect(sidebarHeaderRule).toBeDefined()
    expect(sidebarHeaderRule!.body).toMatch(/border-bottom\s*:\s*none/)
    expect(
      stripRules.some((r) => r.selector.includes(':not([data-window-glass="on"])') && r.body.includes('--lg-alpha-sidebar')),
    ).toBe(true)
    expect(
      stripRules.some((r) => r.selector.includes('[data-window-glass="on"]') && /background-color\s*:\s*transparent/.test(r.body)),
    ).toBe(true)
    const shiftRule = stripRules.find((r) => r.selector.includes('[data-slot="sidebar-container"]'))
    expect(shiftRule).toBeDefined()
    expect(shiftRule!.body).toMatch(/top\s*:\s*var\(--titlebar-h/)
    expect(shiftRule!.body).toMatch(/max-height\s*:\s*calc\(/)
  })

  test('draws composer directional specular rim on ::after masked to a 1px ring without clipping popups', () => {
    const rules = extractRules(stripped)
    const composerRule = rules.find((r) => r.selector.trim() === 'html[data-glass="on"] [data-composer]')
    expect(composerRule).toBeDefined()
    expect(composerRule!.body).not.toMatch(/overflow\s*:\s*hidden/)

    const rimRule = rules.find((r) => r.selector.trim() === 'html[data-glass="on"] [data-composer]::after')
    expect(rimRule).toBeDefined()
    expect(rimRule!.body).toMatch(/padding\s*:\s*1px/)
    expect(rimRule!.body).toMatch(/border-radius\s*:\s*inherit/)
    expect(rimRule!.body).toMatch(/pointer-events\s*:\s*none/)
    expect(rimRule!.body).toMatch(/background\s*:\s*var\(--lg-composer-rim\)/)
    expect(rimRule!.body).toMatch(/-webkit-mask-composite\s*:\s*xor/)
    expect(rimRule!.body).toMatch(/mask-composite\s*:\s*exclude/)
    expect(stripped).toMatch(/--lg-composer-rim:\s*linear-gradient\(\s*135deg/)
  })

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

  test('never applies backdrop-filter to desktop sidebar, header, status bar, content, cell toolbars, or Trellis panes/tabbar', () => {
    const rules = extractRules(stripped).filter((r) => /backdrop-filter\s*:\s*(?!none)/.test(r.body))
    for (const rule of rules) {
      for (const sel of splitSelectors(rule.selector)) {
        expect(sel).not.toMatch(/role=["']toolbar["']/)
        expect(sel).not.toMatch(/data-trellis-part=["'](panel|group|surface|content|tabbar)["']/)
        expect(sel).not.toContain('sidebar-inner')
        expect(sel).not.toContain('rail-surface')
        expect(sel).not.toContain('sidebar-inset')
        expect(sel).not.toContain('sidebar-header')
        expect(sel).not.toContain('data-glass-header')
        expect(sel).not.toContain('data-header-tier')
        expect(sel).not.toContain('data-status-bar')
      }
    }
  })

  test('paints overlay blur on ::before (never directly on menu/popover/select/command/hover-card content) so fixed poppers are never clipped', () => {
    const overlaySlots = [
      'popover-content',
      'dropdown-menu-content',
      'dropdown-menu-sub-content',
      'select-content',
      'context-menu-content',
      'context-menu-sub-content',
      'menubar-content',
      'menubar-sub-content',
      'hover-card-content',
      'command',
    ] as const

    const rules = extractRules(stripped)
    const activeBlurRules = rules.filter((r) => /backdrop-filter\s*:\s*(?!none)/.test(r.body))
    for (const rule of activeBlurRules) {
      for (const sel of splitSelectors(rule.selector)) {
        for (const slot of overlaySlots) {
          if (sel.includes(`[data-slot="${slot}"]`)) {
            expect(sel, `backdrop-filter must live on ::before, not directly on ${sel}`).toMatch(/::before$/)
          }
        }
      }
    }

    for (const slot of overlaySlots) {
      const hostSel = `html[data-glass="on"] [data-slot="${slot}"]`
      const hostRule = rules.find((r) => splitSelectors(r.selector).includes(hostSel))
      expect(hostRule, `Missing host glass rule for ${hostSel}`).toBeDefined()
      expect(hostRule!.body).toMatch(/isolation\s*:\s*isolate/)
      expect(hostRule!.body).toMatch(/background-color\s*:\s*transparent/)

      const beforeSel = `${hostSel}::before`
      const beforeRule = rules.find(
        (r) => splitSelectors(r.selector).includes(beforeSel) && /backdrop-filter\s*:\s*(?!none)/.test(r.body),
      )
      expect(beforeRule, `Missing ::before blur rule for ${beforeSel}`).toBeDefined()
      expect(beforeRule!.body).toMatch(/position\s*:\s*absolute/)
      expect(beforeRule!.body).toMatch(/inset\s*:\s*0/)
      expect(beforeRule!.body).toMatch(/z-index\s*:\s*-1/)
      expect(beforeRule!.body).toMatch(/border-radius\s*:\s*inherit/)
      expect(beforeRule!.body).toMatch(/pointer-events\s*:\s*none/)
    }

    // CSS Selectors 4 drops pseudo-elements inside `:is(...)`: verify no `::before` is nested in `:is(...)`.
    expect(stripped).not.toMatch(/:is\([^)]*::(?:before|after)/)
  })

  test('omits mesh/noise backdrops, top-edge bevels, and user-bubble restyling (gradients restricted to directional rim & ring masks)', () => {
    expect(stripped).not.toMatch(/radial-gradient|feTurbulence/)
    expect(stripped).not.toMatch(/inset\s+0\s+1px/)
    expect(stripped).not.toContain('.bg-layer-3')
    const rules = extractRules(stripped)
    for (const rule of rules) {
      if (!rule.body.includes('linear-gradient')) continue
      // Gradients are allowed only inside theme rim tokens (`--lg-*-rim*`) or masked `::after` ring rules.
      const isThemeTokenBlock = /^html\[data-glass="on"\](?:\.dark)?$/.test(rule.selector.trim())
      const isMaskedRimPseudo = splitSelectors(rule.selector).every((s) => s.endsWith('::after'))
      expect(isThemeTokenBlock || isMaskedRimPseudo, `Unexpected linear-gradient in ${rule.selector}`).toBe(true)
    }
  })
})

describe('DropdownMenuSubContent portal', () => {
  test('renders submenu inside its own portal outside the parent menu content node', async () => {
    const host = document.createElement('div')
    document.body.append(host)
    const root = createRoot(host)

    await act(async () => {
      root.render(
        h(
          DropdownMenu,
          { open: true },
          h(DropdownMenuTrigger, null, 'Actions'),
          h(
            DropdownMenuContent,
            null,
            h(DropdownMenuItem, null, 'Rename'),
            h(
              DropdownMenuSub,
              { open: true },
              h(DropdownMenuSubTrigger, null, 'Move to project'),
              h(DropdownMenuSubContent, null, h(DropdownMenuItem, null, 'Alpha')),
            ),
          ),
        ),
      )
    })

    const parentContent = document.querySelector<HTMLElement>('[data-slot="dropdown-menu-content"]')
    const subContent = document.querySelector<HTMLElement>('[data-slot="dropdown-menu-sub-content"]')
    expect(parentContent).not.toBeNull()
    expect(subContent).not.toBeNull()
    expect(parentContent!.contains(subContent!)).toBe(false)
    expect(subContent!.textContent).toContain('Alpha')

    await act(async () => root.unmount())
  })

  test('supports ArrowRight/ArrowLeft keyboard navigation across the portaled submenu', async () => {
    const host = document.createElement('div')
    document.body.append(host)
    const root = createRoot(host)

    await act(async () => {
      root.render(
        h(
          DropdownMenu,
          { open: true },
          h(DropdownMenuTrigger, null, 'Actions'),
          h(
            DropdownMenuContent,
            null,
            h(
              DropdownMenuSub,
              null,
              h(DropdownMenuSubTrigger, null, 'Move to project'),
              h(DropdownMenuSubContent, null, h(DropdownMenuItem, null, 'Alpha')),
            ),
          ),
        ),
      )
    })

    const trigger = document.querySelector<HTMLElement>('[data-slot="dropdown-menu-sub-trigger"]')!
    expect(trigger).not.toBeNull()
    expect(document.querySelector('[data-slot="dropdown-menu-sub-content"]')).toBeNull()

    await act(async () => {
      trigger.focus()
      trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
    })

    const parentContent = document.querySelector<HTMLElement>('[data-slot="dropdown-menu-content"]')!
    const subContent = document.querySelector<HTMLElement>('[data-slot="dropdown-menu-sub-content"]')
    expect(subContent).not.toBeNull()
    expect(parentContent.contains(subContent!)).toBe(false)

    await act(async () => {
      subContent!.focus()
      subContent!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true, cancelable: true }))
    })

    expect(document.querySelector('[data-slot="dropdown-menu-sub-content"]')).toBeNull()

    await act(async () => root.unmount())
  })
})
