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

// ---------------------------------------------------------------------------
// 256-entry colour ramps shared identically with Rust (`theuth_3d::scene::ramps`)
// ---------------------------------------------------------------------------

export type RampName = 'viridis' | 'magma' | 'coolwarm' | 'blues' | 'greys'

export type ValueField = 'x' | 'y' | 'z' | 'height' | 'residual'

export type ColorSpec = string | { by: ValueField; ramp: RampName }

export type RgbTuple = readonly [number, number, number]

export const RAMP_NAMES: readonly RampName[] = ['viridis', 'magma', 'coolwarm', 'blues', 'greys'] as const

const RAMP_STOPS: Record<RampName, readonly RgbTuple[]> = {
  viridis: [
    [68, 1, 84],
    [72, 40, 120],
    [62, 73, 137],
    [49, 104, 142],
    [38, 130, 142],
    [31, 158, 137],
    [53, 183, 121],
    [110, 206, 88],
    [181, 222, 43],
    [253, 231, 37],
  ],
  magma: [
    [0, 0, 4],
    [24, 15, 61],
    [68, 15, 118],
    [114, 31, 129],
    [159, 47, 127],
    [205, 64, 113],
    [241, 96, 93],
    [253, 150, 104],
    [254, 202, 141],
    [252, 253, 191],
  ],
  coolwarm: [
    [59, 76, 192],
    [103, 136, 238],
    [154, 187, 255],
    [201, 215, 240],
    [221, 220, 220],
    [242, 203, 183],
    [247, 168, 137],
    [226, 105, 82],
    [180, 4, 38],
  ],
  blues: [
    [247, 251, 255],
    [222, 235, 247],
    [198, 219, 239],
    [158, 202, 225],
    [107, 174, 214],
    [66, 146, 198],
    [33, 113, 181],
    [8, 81, 156],
    [8, 48, 107],
  ],
  greys: [
    [247, 247, 247],
    [217, 217, 217],
    [189, 189, 189],
    [150, 150, 150],
    [115, 115, 115],
    [82, 82, 82],
    [37, 37, 37],
    [0, 0, 0],
  ],
}

function buildRampLut(stops: readonly RgbTuple[]): readonly RgbTuple[] {
  const table: RgbTuple[] = new Array(256)
  const last = stops.length - 1
  for (let i = 0; i < 256; i++) {
    const t = i / 255
    const scaled = t * last
    const idx = Math.min(Math.floor(scaled), stops.length - 2)
    const frac = scaled - idx
    const a = stops[idx]!
    const b = stops[idx + 1]!
    const r = Math.min(255, Math.max(0, Math.round(a[0] + (b[0] - a[0]) * frac)))
    const g = Math.min(255, Math.max(0, Math.round(a[1] + (b[1] - a[1]) * frac)))
    const bl = Math.min(255, Math.max(0, Math.round(a[2] + (b[2] - a[2]) * frac)))
    table[i] = [r, g, bl]
  }
  return table
}

const RAMP_LUT_CACHE: Partial<Record<RampName, readonly RgbTuple[]>> = {}

/** Return the 256-entry sRGB lookup table for `ramp` (matches Rust `theuth_3d::scene::ramps::ramp_lut`). */
export function rampLut(ramp: RampName): readonly RgbTuple[] {
  let cached = RAMP_LUT_CACHE[ramp]
  if (!cached) {
    cached = buildRampLut(RAMP_STOPS[ramp] ?? RAMP_STOPS.viridis)
    RAMP_LUT_CACHE[ramp] = cached
  }
  return cached
}

/** Sample `ramp` at normalized `t` in `[0, 1]`, returning sRGB `[r, g, b]` bytes (`0..=255`). */
export function sampleRampRgb(ramp: RampName, t: number): RgbTuple {
  const clamped = Number.isFinite(t) ? Math.min(1, Math.max(0, t)) : 0.5
  const idx = Math.min(255, Math.max(0, Math.round(clamped * 255)))
  return rampLut(ramp)[idx]!
}

/** Format an sRGB byte triple as `#rrggbb`. */
export function formatHex(rgb: RgbTuple): string {
  const hex = (n: number) => Math.min(255, Math.max(0, Math.round(n))).toString(16).padStart(2, '0')
  return `#${hex(rgb[0])}${hex(rgb[1])}${hex(rgb[2])}`
}

/** Sample `ramp` at normalized `t` in `[0, 1]`, returning `#rrggbb`. */
export function sampleRampHex(ramp: RampName, t: number): string {
  return formatHex(sampleRampRgb(ramp, t))
}

/** Parse a `#rrggbb` hex string into sRGB `[r, g, b]` bytes (`0..=255`). */
export function parseHexRgb(hex: string): RgbTuple | null {
  if (!/^#[0-9a-fA-F]{6}$/.test(hex)) return null
  return [
    Number.parseInt(hex.slice(1, 3), 16),
    Number.parseInt(hex.slice(3, 5), 16),
    Number.parseInt(hex.slice(5, 7), 16),
  ]
}

/** Extract a scalar value from a 3D coordinate matching Rust `scalar_for_point`. */
export function scalarForPoint(p: readonly [number, number, number], field: ValueField): number {
  switch (field) {
    case 'x':
      return p[0]
    case 'y':
    case 'height':
      return p[1]
    case 'z':
      return p[2]
    case 'residual':
      return Math.hypot(p[0], p[1], p[2])
  }
}

/** Compute finite `[min, max]` of `values`, defaulting to `[0, 1]`. */
export function minMaxValues(values: readonly number[]): readonly [number, number] {
  let lo = Number.POSITIVE_INFINITY
  let hi = Number.NEGATIVE_INFINITY
  for (let i = 0; i < values.length; i++) {
    const v = values[i]!
    if (!Number.isFinite(v)) continue
    if (v < lo) lo = v
    if (v > hi) hi = v
  }
  return lo <= hi ? [lo, hi] : [0, 1]
}

/** Build a CSS `linear-gradient(to right, ...)` string for a colorbar of `ramp`. */
export function rampCssGradient(ramp: RampName, steps = 9): string {
  const n = Math.max(2, steps)
  const stops: string[] = []
  for (let i = 0; i < n; i++) {
    const t = i / (n - 1)
    stops.push(`${sampleRampHex(ramp, t)} ${(t * 100).toFixed(1)}%`)
  }
  return `linear-gradient(to right, ${stops.join(', ')})`
}

/** Scene axis tint colours matching Rust `render/wgpu.rs` and `render/labels.rs`. */
export const AXIS_COLORS = {
  x: '#e06c75',
  y: '#98c379',
  z: '#61afef',
} as const
