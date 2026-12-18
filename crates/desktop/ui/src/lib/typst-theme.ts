// Design 250 §4: the `Theme` a ```typst fence compiles under, read off the same CSS tokens the diagrams paint with
// (`diagram-theme.ts`), so typeset math and tables track the app palette. Re-read when `.dark` flips on `<html>`; a
// channel picture (`SnapshotContext`) reads its frame's forced palette instead.
import { useMemo, useSyncExternalStore } from 'react'
import { diagramTokens } from './diagram-theme'
import { useSnapshot } from './snapshot-mode'
import { subscribeDark } from './theme'
import type { Appearance, Theme } from './typst-types'

const hex2 = (n: number) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, '0')

/** A CSS colour as `#rrggbb` (alpha dropped): hex in any length or `rgb()`/`rgba()`; `fallback` for anything else. */
export function hexColor(css: string, fallback: string): string {
  const c = css.trim().toLowerCase()
  const h = /^#([0-9a-f]{3,8})$/.exec(c)?.[1]
  if (h && (h.length === 3 || h.length === 4)) return `#${h[0]}${h[0]}${h[1]}${h[1]}${h[2]}${h[2]}`
  if (h && (h.length === 6 || h.length === 8)) return `#${h.slice(0, 6)}`
  const rgb = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)/.exec(c)
  if (rgb) return `#${hex2(+rgb[1]!)}${hex2(+rgb[2]!)}${hex2(+rgb[3]!)}`
  return fallback
}

const GENERIC = /^(serif|sans-serif|monospace|cursive|fantasy|math|emoji|fangsong|system-ui|ui-[a-z-]+|-apple-[a-z-]+|blinkmacsystemfont)$/i

/**
 * The concrete family names of a CSS font stack (generic families and platform keywords dropped), comma-joined: typst
 * gets them as a fallback list and uses the first one the engine has (250 §1 `Theme.font`). `null` when none is left.
 */
export function fontFamilies(stack: string): string | null {
  const names = stack
    .split(',')
    .map((f) => f.trim().replace(/^["']|["']$/g, ''))
    .filter((f) => f && !GENERIC.test(f))
  return names.length ? names.join(', ') : null
}

const MONO = 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace'

/**
 * The typst theme of `el`'s palette (the app root by default; a snapshot frame for a channel picture): text in the
 * foreground token, links in the accent, rules in the tertiary ink, the root font size in pt (1 px = 0.75 pt).
 */
export function typstTheme(el: HTMLElement = document.documentElement, appearance?: Appearance): Theme {
  const t = diagramTokens(el)
  const s = getComputedStyle(el)
  const v = (name: string) => s.getPropertyValue(name).trim()
  const dark = appearance ? appearance === 'dark' : document.documentElement.classList.contains('dark')
  const px = parseFloat(getComputedStyle(document.documentElement).fontSize)
  return {
    appearance: dark ? 'dark' : 'light',
    fg: hexColor(t.foreground, dark ? '#e8dcc8' : '#1a1612'),
    bg: hexColor(t.background, dark ? '#12100e' : '#e8dcc8'),
    accent: hexColor(t.accent, dark ? '#52a2cc' : '#1d5f82'),
    muted: hexColor(v('--fg-tertiary') || t.mutedForeground, dark ? '#9a8b72' : '#8f7f6a'),
    font: fontFamilies(t.font),
    monoFont: fontFamilies(v('--font-mono') || MONO),
    sizePt: Number.isFinite(px) && px > 0 ? px * 0.75 : 12,
  }
}

/** A stable string per theme: the client cache keys a compile by source and this. */
export const themeKey = (t: Theme): string => [t.appearance, t.fg, t.bg, t.accent, t.muted, t.font, t.monoFont, t.sizePt].join('|')

const isDark = () => document.documentElement.classList.contains('dark')

/** The current typst theme: the app's (re-read when `.dark` flips), or the snapshot frame's forced palette. */
export function useTypstTheme(): Theme {
  const snap = useSnapshot()
  const dark = useSyncExternalStore(subscribeDark, isDark, () => false)
  // `dark` is the re-read trigger: the tokens resolve off the live stylesheet.
  return useMemo(() => (snap ? typstTheme(snap.root, snap.appearance) : typstTheme()), [dark, snap])
}
