import { readFileSync } from 'node:fs'
import { Folder, Rocket } from 'lucide-react'
import { expect, test } from 'vitest'
import { COLORS, ICONS, LEGACY_COLORS, PROJECT_COLOR_KEYS, bgColorFor, colorFor, iconFor, resolveColorKey } from './project-style'

test('allow-listed keys resolve; unknown or unset keys fall back to the neutral glyph and colour', () => {
  expect(iconFor('Rocket')).toBe(Rocket)
  expect(iconFor('Skull')).toBe(Folder)
  expect(iconFor(null)).toBe(Folder)
  expect(colorFor('faience')).toBe('text-project-faience')
  expect(colorFor('#ff0000')).toBe('text-fg-tertiary')
  expect(colorFor(undefined)).toBe('text-fg-tertiary')
})

test('resolveColorKey and bgColorFor normalize mineral and legacy keys and reject unknown values', () => {
  expect([...PROJECT_COLOR_KEYS]).toEqual(Object.keys(COLORS))
  expect(resolveColorKey('faience')).toBe('faience')
  expect(resolveColorKey('  LAPIS  ')).toBe('lapis')
  expect(resolveColorKey('teal')).toBe('faience')
  expect(resolveColorKey(' Pink ')).toBe('plum')
  expect(resolveColorKey('')).toBeUndefined()
  expect(resolveColorKey('   ')).toBeUndefined()
  expect(resolveColorKey(null)).toBeUndefined()
  expect(resolveColorKey(undefined)).toBeUndefined()
  expect(resolveColorKey('#ff0000')).toBeUndefined()
  expect(resolveColorKey('toString')).toBeUndefined()

  expect(bgColorFor('ochre')).toBe('bg-project-ochre')
  expect(bgColorFor('  BLUE ')).toBe('bg-project-lapis')
  expect(bgColorFor('#ff0000')).toBeUndefined()
  expect(bgColorFor(null)).toBeUndefined()
  expect(bgColorFor(undefined)).toBeUndefined()
})

test('legacy Tailwind keys render as their mineral replacement', () => {
  expect(colorFor('teal')).toBe(COLORS.faience)
  expect(colorFor('pink')).toBe(COLORS.plum)
  for (const target of Object.values(LEGACY_COLORS)) expect(COLORS).toHaveProperty(target)
})

test('the key sets are the server allow-list (crates/agent/src/project.rs ICONS / COLORS)', () => {
  const rs = readFileSync(new URL('../../../../agent/src/project.rs', import.meta.url), 'utf8')
  const list = (name: string) => [...rs.match(new RegExp(`pub const ${name}: &\\[&str\\] = &\\[([^\\]]*)\\]`))![1]!.matchAll(/"([^"]+)"/g)].map((m) => m[1])
  expect(Object.keys(ICONS)).toEqual(list('ICONS'))
  expect([...Object.keys(COLORS), ...Object.keys(LEGACY_COLORS)]).toEqual(list('COLORS'))
})
