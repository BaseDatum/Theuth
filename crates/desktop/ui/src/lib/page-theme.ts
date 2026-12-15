// Design 120 §7: theuth tokens → T3 Code's forty `html_render` variables, so a page written for T3 renders unchanged.
// Resolved off `getComputedStyle(document.documentElement)` like `diagramTokens()` (the `var()` chains collapse to
// colour strings; the page never sees theuth's token names), re-resolved on the `<html class>` flip.

import { useMemo, useSyncExternalStore } from 'react'
import { subscribeDark } from './theme'

export type Appearance = 'dark' | 'light'
export type PageTheme = { appearance: Appearance; variables: Record<string, string> }

/** The literal `"SF Mono"…` list (T3 `htmlRender.ts:157`): some engines alias `ui-monospace` to the UI font. */
const FONT_MONO = '"SF Mono", "SFMono-Regular", Menlo, Consolas, "Liberation Mono", monospace'
const FONT_SANS = 'ui-sans-serif, system-ui, sans-serif'

/** T3 name → [theuth token to read (`null` = literal only), light literal, dark literal] (§7.1 table; literals from `styles.css`). */
const SOURCES: Record<string, [token: string | null, light: string, dark: string]> = {
  '--background': ['--background', '#e8dcc8', '#12100e'],
  '--foreground': ['--foreground', '#1a1612', '#e8dcc8'],
  '--muted': ['--muted', '#d4c4a8', '#2a241c'],
  '--muted-foreground': ['--muted-foreground', '#6b5e4f', '#c9b89a'],
  '--card': ['--card', '#f3eadf', '#1c1915'],
  '--card-foreground': ['--card-foreground', '#1a1612', '#e8dcc8'],
  '--popover': ['--popover', '#f3eadf', '#1c1915'],
  '--popover-foreground': ['--popover-foreground', '#1a1612', '#e8dcc8'],
  '--secondary': ['--secondary', '#d4c4a8', '#2a241c'],
  '--secondary-foreground': ['--secondary-foreground', '#1a1612', '#e8dcc8'],
  '--border': ['--border', '#d4c4a8', '#2a241c'],
  '--input': ['--input', '#d4c4a8', '#2a241c'],
  '--ring': ['--ring', '#1d5f82', '#52a2cc'],
  '--primary': ['--primary', '#1a1612', '#e8dcc8'],
  '--primary-foreground': ['--primary-foreground', '#e8dcc8', '#12100e'],
  // T3's `--accent` is the brand accent, not shadcn's neutral hover wash: the Egyptian blue token, not `--accent`.
  '--accent': ['--fg-accent', '#1d5f82', '#52a2cc'],
  '--accent-foreground': ['--fg-inverse', '#e8dcc8', '#12100e'],
  '--accent-surface': ['--status-warning-bg', '#1d5f821f', '#52a2cc26'],
  '--accent-surface-foreground': ['--fg-accent-hover', '#154863', '#408cb5'],
  '--destructive': ['--status-danger-fg', '#8f2f1f', '#d95038'],
  '--destructive-foreground': ['--fg-inverse', '#e8dcc8', '#12100e'],
  '--destructive-surface': ['--status-danger-bg', '#8f2f1f1f', '#d9503826'],
  '--warning': ['--status-warning-fg', '#1d5f82', '#52a2cc'],
  '--warning-foreground': ['--fg-inverse', '#e8dcc8', '#12100e'],
  '--warning-surface': ['--status-warning-bg', '#1d5f821f', '#52a2cc26'],
  '--success': ['--status-success-fg', '#265c47', '#4f9c7c'],
  '--success-foreground': ['--fg-inverse', '#e8dcc8', '#12100e'],
  '--info': ['--status-info-fg', '#3d6b66', '#5b8f8a'],
  '--info-foreground': ['--fg-inverse', '#e8dcc8', '#12100e'],
  '--code-background': ['--bg-layer-3', '#c9b48a', '#3a3228'],
  '--code-foreground': ['--fg-primary', '#1a1612', '#e8dcc8'],
  '--chart-1': ['--fg-accent', '#1d5f82', '#52a2cc'],
  '--chart-2': ['--project-faience', '#3d6b66', '#5b8f8a'],
  '--chart-3': ['--project-malachite', '#265c47', '#4f9c7c'],
  '--chart-4': ['--project-lapis', '#3c5a86', '#6f8fc0'],
  '--chart-5': ['--project-carnelian', '#8f2f1f', '#d95038'],
  '--chart-6': ['--project-plum', '#7d3f5c', '#b0708f'],
  '--radius': ['--radius', '0.75rem', '0.75rem'],
  '--font-sans': ['--font-sans', FONT_SANS, FONT_SANS],
  '--font-mono': [null, FONT_MONO, FONT_MONO],
}

/** The forty names, in T3's order (`htmlRender.ts:209-244`). */
export const PAGE_VARIABLES: readonly string[] = Object.keys(SOURCES)

/** The literal palette for `appearance`: the §7.4 defaults baked into the bootstrap stylesheet. */
export function pageDefaults(appearance: Appearance): Record<string, string> {
  const out: Record<string, string> = {}
  for (const [name, [, light, dark]] of Object.entries(SOURCES)) out[name] = appearance === 'dark' ? dark : light
  return out
}

const resolve = (appearance: Appearance): PageTheme => {
  const s = getComputedStyle(document.documentElement)
  const variables: Record<string, string> = {}
  for (const [name, [token, light, dark]] of Object.entries(SOURCES)) {
    const fallback = appearance === 'dark' ? dark : light
    variables[name] = (token && s.getPropertyValue(token).trim()) || fallback
  }
  return { appearance, variables }
}

const isDark = () => document.documentElement.classList.contains('dark')

/**
 * The theme for `appearance` whatever the app shows: `lightTokens()`'s class-lift trick (`diagram-theme.ts:42-51`) in
 * both directions — toggle `.dark` for one synchronous style resolution; no paint happens in between.
 */
export function pageThemeFor(appearance: Appearance): PageTheme {
  const root = document.documentElement
  const dark = isDark()
  if (dark === (appearance === 'dark')) return resolve(appearance)
  root.classList.toggle('dark', !dark)
  try {
    return resolve(appearance)
  } finally {
    root.classList.toggle('dark', dark)
  }
}

/** The app's current page theme; a new object on every `<html class>` flip. */
export function useHtmlPageTheme(): PageTheme {
  const dark = useSyncExternalStore(subscribeDark, isDark, () => false)
  return useMemo(() => resolve(dark ? 'dark' : 'light'), [dark])
}

/**
 * Design 246 §2–§3: map theuth's resolved light & dark palettes onto SEP-1865's
 * `McpUiStyleVariables` keys using CSS `light-dark(<light>, <dark>)`, so MCP App
 * views track theuth's live theme automatically without knowing theuth's internal tokens.
 */
export function mcpAppStyleVariables(lightTheme?: PageTheme, darkTheme?: PageTheme): Record<string, string> {
  const light = lightTheme?.variables ?? (typeof document !== 'undefined' ? pageThemeFor('light').variables : pageDefaults('light'))
  const dark = darkTheme?.variables ?? (typeof document !== 'undefined' ? pageThemeFor('dark').variables : pageDefaults('dark'))
  const ld = (k: string, fbLight: string, fbDark: string) =>
    `light-dark(${light[k] ?? fbLight}, ${dark[k] ?? fbDark})`

  return {
    '--color-background-primary': ld('--background', '#e8dcc8', '#12100e'),
    '--color-background-secondary': ld('--card', '#f3eadf', '#1c1915'),
    '--color-background-tertiary': ld('--muted', '#d4c4a8', '#2a241c'),
    '--color-background-inverse': ld('--primary', '#1a1612', '#e8dcc8'),
    '--color-background-ghost': 'transparent',
    '--color-background-info': ld('--accent-surface', '#1d5f821f', '#52a2cc26'),
    '--color-background-danger': ld('--destructive-surface', '#8f2f1f1f', '#d9503826'),
    '--color-background-success': ld('--success', '#265c47', '#4f9c7c'),
    '--color-background-warning': ld('--warning-surface', '#1d5f821f', '#52a2cc26'),
    '--color-background-disabled': ld('--muted', '#d4c4a8', '#2a241c'),

    '--color-text-primary': ld('--foreground', '#1a1612', '#e8dcc8'),
    '--color-text-secondary': ld('--muted-foreground', '#6b5e4f', '#c9b89a'),
    '--color-text-tertiary': ld('--muted-foreground', '#6b5e4f', '#c9b89a'),
    '--color-text-inverse': ld('--primary-foreground', '#e8dcc8', '#12100e'),
    '--color-text-info': ld('--info', '#3d6b66', '#5b8f8a'),
    '--color-text-danger': ld('--destructive', '#8f2f1f', '#d95038'),
    '--color-text-success': ld('--success', '#265c47', '#4f9c7c'),
    '--color-text-warning': ld('--warning', '#1d5f82', '#52a2cc'),
    '--color-text-disabled': ld('--muted-foreground', '#6b5e4f', '#c9b89a'),
    '--color-text-ghost': ld('--muted-foreground', '#6b5e4f', '#c9b89a'),

    '--color-border-primary': ld('--border', '#d4c4a8', '#2a241c'),
    '--color-border-secondary': ld('--input', '#d4c4a8', '#2a241c'),
    '--color-border-tertiary': ld('--muted', '#d4c4a8', '#2a241c'),
    '--color-border-inverse': ld('--primary', '#1a1612', '#e8dcc8'),
    '--color-border-info': ld('--info', '#3d6b66', '#5b8f8a'),
    '--color-border-danger': ld('--destructive', '#8f2f1f', '#d95038'),
    '--color-border-success': ld('--success', '#265c47', '#4f9c7c'),
    '--color-border-warning': ld('--warning', '#1d5f82', '#52a2cc'),
    '--color-border-disabled': ld('--border', '#d4c4a8', '#2a241c'),
    '--color-border-ghost': 'transparent',

    '--color-ring-primary': ld('--ring', '#1d5f82', '#52a2cc'),
    '--color-ring-secondary': ld('--border', '#d4c4a8', '#2a241c'),
    '--color-ring-inverse': ld('--primary-foreground', '#e8dcc8', '#12100e'),
    '--color-ring-info': ld('--info', '#3d6b66', '#5b8f8a'),
    '--color-ring-danger': ld('--destructive', '#8f2f1f', '#d95038'),
    '--color-ring-success': ld('--success', '#265c47', '#4f9c7c'),
    '--color-ring-warning': ld('--warning', '#1d5f82', '#52a2cc'),

    '--font-sans': light['--font-sans'] ?? FONT_SANS,
    '--font-mono': light['--font-mono'] ?? FONT_MONO,
    '--border-radius-xs': '0.25rem',
    '--border-radius-sm': '0.5rem',
    '--border-radius-md': light['--radius'] ?? '0.75rem',
    '--border-radius-lg': '1rem',
    '--border-radius-xl': '1.25rem',
    '--border-radius-full': '9999px',
    '--shadow-hairline': '0 1px 0 0 rgba(0, 0, 0, 0.06)',
    '--shadow-sm': '0 1px 2px 0 rgba(0, 0, 0, 0.08)',
    '--shadow-md': '0 4px 12px -2px rgba(0, 0, 0, 0.14)',
    '--shadow-lg': '0 10px 24px -4px rgba(0, 0, 0, 0.22)',
  }
}
