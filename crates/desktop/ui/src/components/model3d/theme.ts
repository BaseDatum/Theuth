/**
 * Theme-aware 3D stage palette and lighting derived from theuth's CSS custom properties
 * (`crates/desktop/ui/src/styles.css`). Shared by `Model3DView` (P2) and `Scene3DView` (P3).
 */

import { useEffect, useState } from 'react'

export type Appearance = 'light' | 'dark'

export interface ModelTheme {
  appearance: Appearance
  background: string
  surface: string
  foreground: string
  mutedForeground: string
  accent: string
  danger: string
  gridCell: string
  gridSection: string
  defaultMeshColor: string
  ambientIntensity: number
  hemisphereSky: string
  hemisphereGround: string
  hemisphereIntensity: number
  keyLightColor: string
  keyLightIntensity: number
  fillLightColor: string
  fillLightIntensity: number
  rimLightColor: string
  rimLightIntensity: number
}

/** Fallback tokens mirroring `styles.css` when computed styles are unavailable (SSR / tests). */
export const LIGHT_DEFAULTS = {
  bgPage: '#e8dcc8',
  bgLayer1: '#f3eadf',
  bgLayer2: '#d4c4a8',
  fgPrimary: '#1a1612',
  fgSecondary: '#6b5e4f',
  fgAccent: '#1d5f82',
  danger: '#8f2f1f',
  borderDefault: '#d4c4a8',
  borderStrong: '#c9b48a',
} as const

export const DARK_DEFAULTS = {
  bgPage: '#12100e',
  bgLayer1: '#1c1915',
  bgLayer2: '#2a241c',
  fgPrimary: '#e8dcc8',
  fgSecondary: '#c9b89a',
  fgAccent: '#52a2cc',
  danger: '#d95038',
  borderDefault: '#2a241c',
  borderStrong: '#3a3228',
} as const

function readCssVar(style: CSSStyleDeclaration | null, name: string, fallback: string): string {
  const raw = style?.getPropertyValue(name)?.trim()
  if (!raw) return fallback
  // Three.js `Color` does not accept 8-digit hex (`#rrggbbaa`); strip alpha if present.
  if (/^#[0-9a-fA-F]{8}$/.test(raw)) return raw.slice(0, 7)
  return raw
}

/** Detect current appearance from `<html class="dark">` (matching `styles.css` `@custom-variant dark`). */
export function detectAppearance(root?: Element | null): Appearance {
  const el = root ?? (typeof document !== 'undefined' ? document.documentElement : null)
  if (!el) return 'dark'
  if (el.hasAttribute('data-snapshot-light')) return 'light'
  return el.classList.contains('dark') ? 'dark' : 'light'
}

/** Resolve a `ModelTheme` from the live DOM CSS variables, or from deterministic defaults. */
export function resolveModelTheme(root?: Element | null, forcedAppearance?: Appearance): ModelTheme {
  const el = root ?? (typeof document !== 'undefined' ? document.documentElement : null)
  const appearance = forcedAppearance ?? detectAppearance(el)
  const fallback = appearance === 'dark' ? DARK_DEFAULTS : LIGHT_DEFAULTS
  const style =
    el && typeof window !== 'undefined' && typeof window.getComputedStyle === 'function'
      ? window.getComputedStyle(el)
      : null

  const background = readCssVar(style, '--bg-layer-1', fallback.bgLayer1)
  const surface = readCssVar(style, '--bg-layer-2', fallback.bgLayer2)
  const foreground = readCssVar(style, '--fg-primary', fallback.fgPrimary)
  const mutedForeground = readCssVar(style, '--fg-secondary', fallback.fgSecondary)
  const accent = readCssVar(style, '--fg-accent', fallback.fgAccent)
  const danger = readCssVar(style, '--status-danger-fg', fallback.danger)
  const gridCell = readCssVar(style, '--border-default', fallback.borderDefault)
  const gridSection = readCssVar(style, '--border-strong', fallback.borderStrong)

  if (appearance === 'dark') {
    return {
      appearance,
      background,
      surface,
      foreground,
      mutedForeground,
      accent,
      danger,
      gridCell,
      gridSection,
      defaultMeshColor: '#c4b8a6',
      ambientIntensity: 0.45,
      hemisphereSky: '#f5efe6',
      hemisphereGround: '#2e2720',
      hemisphereIntensity: 0.75,
      keyLightColor: '#fff6ea',
      keyLightIntensity: 1.65,
      fillLightColor: '#c9dff0',
      fillLightIntensity: 0.7,
      rimLightColor: '#e8dcc8',
      rimLightIntensity: 0.55,
    }
  }

  return {
    appearance,
    background,
    surface,
    foreground,
    mutedForeground,
    accent,
    danger,
    gridCell,
    gridSection,
    defaultMeshColor: '#7a7064',
    ambientIntensity: 0.55,
    hemisphereSky: '#fffaf2',
    hemisphereGround: '#b8a88c',
    hemisphereIntensity: 0.85,
    keyLightColor: '#fffbf2',
    keyLightIntensity: 1.5,
    fillLightColor: '#d7e6f2',
    fillLightIntensity: 0.65,
    rimLightColor: '#ffffff',
    rimLightIntensity: 0.45,
  }
}

/** Reactive hook tracking `<html class="dark">` and theme CSS variable changes. */
export function useModelTheme(): ModelTheme {
  const [theme, setTheme] = useState<ModelTheme>(() => resolveModelTheme())

  useEffect(() => {
    if (typeof document === 'undefined') return
    const root = document.documentElement
    const update = () => setTheme(resolveModelTheme(root))
    update()
    if (typeof MutationObserver === 'undefined') return
    const observer = new MutationObserver(update)
    observer.observe(root, { attributes: true, attributeFilter: ['class', 'style', 'data-snapshot-light'] })
    return () => observer.disconnect()
  }, [])

  return theme
}
