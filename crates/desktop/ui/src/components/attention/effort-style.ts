// Design 248 §3.2: stable 10-colour mineral palette and glyph per effort hue (0..10).
// Theme tokens only (`--project-*` in `styles.css`), zero hex literals.
import { PROJECT_COLOR_KEYS, type ProjectColorKey } from '@/lib/project-style'

export const EFFORT_GLYPHS = ['◆', '▲', '●', '■', '✦', '◈', '▼', '★', '▲', '◆'] as const

const BG_BY_KEY: Record<ProjectColorKey, string> = {
  ochre: 'bg-project-ochre',
  carnelian: 'bg-project-carnelian',
  malachite: 'bg-project-malachite',
  faience: 'bg-project-faience',
  lapis: 'bg-project-lapis',
  nile: 'bg-project-nile',
  umber: 'bg-project-umber',
  slate: 'bg-project-slate',
  sand: 'bg-project-sand',
  plum: 'bg-project-plum',
}

const slot = (hue: number): number => {
  const n = Math.trunc(Number.isFinite(hue) ? hue : 0)
  return ((n % PROJECT_COLOR_KEYS.length) + PROJECT_COLOR_KEYS.length) % PROJECT_COLOR_KEYS.length
}

/** Palette key for an effort's hue slot (`0..10`). */
export function effortColorKey(hue: number): ProjectColorKey {
  return PROJECT_COLOR_KEYS[slot(hue)] ?? 'slate'
}

/** CSS variable reference (`var(--project-<key>)`) for left accent bars and borders. */
export function effortColorVar(hue: number): string {
  return `var(--project-${effortColorKey(hue)})`
}

/** Tailwind background utility class (`bg-project-<key>`) for glyph badges and dots. */
export function effortBgClass(hue: number): string {
  return BG_BY_KEY[effortColorKey(hue)]
}

/** Distinct geometric glyph for an effort's hue slot (`0..10`). */
export function effortGlyph(hue: number): string {
  return EFFORT_GLYPHS[slot(hue)] ?? '◆'
}
