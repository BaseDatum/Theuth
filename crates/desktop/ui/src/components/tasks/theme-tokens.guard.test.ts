// The Tasks UI takes every colour from the theme (`var(--…)`, Tailwind token utilities), so it follows light and dark.
// This fails on a raw colour literal in any .ts/.tsx under components/tasks (tests included): a hex, an rgb()/rgba()/hsl()
// call, or a Tailwind `bg-[#…]`-style arbitrary colour. A line may opt out with `// theme-guard-allow: <reason>`.
import { readdirSync, readFileSync } from 'node:fs'
import { dirname, join, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from 'vitest'

const ROOT = dirname(fileURLToPath(import.meta.url))
const ALLOW = /\/\/\s*theme-guard-allow:\s*\S/

// Not after `&` (an `&#123;` entity) or a word char (a URL fragment `/page#abc`); not `url(#id)`; a whole token.
const HEX = /(?<![&\w])(?<!url\()#[0-9a-fA-F]{3,8}\b/
const FN = /\b(?:rgba?|hsla?)\(/
const ARBITRARY = /\b(?:bg|text|border|fill|stroke|ring|outline|shadow|from|via|to|divide|decoration|accent|caret)-\[#/
const RULES: [string, RegExp][] = [
  ['hex colour', HEX],
  ['colour function (rgb, rgba, hsl)', FN],
  ['arbitrary #colour utility', ARBITRARY],
]

/**
 * The source with its JS comments blanked (same length and line breaks, so line numbers hold), strings and template
 * literals kept: a `//` inside a string is not a comment, and a template's `${…}` is code again.
 */
export function stripComments(src: string): string {
  const out = [...src]
  const blank = (from: number, to: number) => {
    for (let k = from; k < to; k++) if (out[k] !== '\n') out[k] = ' '
  }
  const stack: ('brace' | 'expr')[] = []
  let tmpl = false
  let prev = '' // the last significant (non-space, non-comment) code character, to tell a regex `/` from a divide
  for (let i = 0; i < src.length; ) {
    const c = src[i]!
    if (tmpl) {
      if (c === '\\') i += 2
      else if (c === '`') (tmpl = false), (prev = '`'), i++
      else if (c === '$' && src[i + 1] === '{') stack.push('expr'), (tmpl = false), (prev = '{'), (i += 2)
      else i++
      continue
    }
    if (c === '/' && src[i + 1] === '/') {
      const end = src.indexOf('\n', i)
      const to = end < 0 ? src.length : end
      blank(i, to)
      i = to
    } else if (c === '/' && src[i + 1] === '*') {
      const end = src.indexOf('*/', i + 2)
      const to = end < 0 ? src.length : end + 2
      blank(i, to)
      i = to
    } else if (c === '"' || c === "'") {
      let j = i + 1
      while (j < src.length && src[j] !== c && src[j] !== '\n') j += src[j] === '\\' ? 2 : 1
      prev = c
      i = j + 1
    } else if (c === '/' && (prev === '' || '(,=:[!&|?{};+-*%<>~^'.includes(prev))) {
      // a regex literal: skip to its closing `/`, a `/` inside a `[…]` class does not close it
      let j = i + 1
      let cls = false
      while (j < src.length && src[j] !== '\n' && (cls || src[j] !== '/')) {
        if (src[j] === '\\') j++
        else if (src[j] === '[') cls = true
        else if (src[j] === ']') cls = false
        j++
      }
      prev = '/'
      i = j + 1
    } else {
      if (c === '`') tmpl = true
      else if (c === '{') stack.push('brace')
      else if (c === '}') tmpl = stack.pop() === 'expr'
      if (!/\s/.test(c)) prev = c
      i++
    }
  }
  return out.join('')
}

/** `line: rule` for every raw colour literal in `src`, skipping comments and lines carrying `theme-guard-allow`. */
export function violations(src: string): string[] {
  const raw = src.split('\n')
  const hits: string[] = []
  stripComments(src)
    .split('\n')
    .forEach((line, n) => {
      const text = raw[n] ?? ''
      if (ALLOW.test(text)) return
      for (const [name, re] of RULES) if (re.test(line)) hits.push(`${n + 1}: ${name}: ${text.trim()}`)
    })
  return hits
}

const walk = (dir: string): string[] =>
  readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? walk(join(dir, e.name)) : /\.tsx?$/.test(e.name) ? [join(dir, e.name)] : []))

test('no raw colour literal under components/tasks: theme tokens only', () => {
  const files = walk(ROOT)
  expect(files.length).toBeGreaterThan(50)
  const bad = files.flatMap((f) => violations(readFileSync(f, 'utf8')).map((v) => `${relative(ROOT, f)}:${v}`))
  expect(bad, `raw colours (use var(--token) or a token utility; \`// theme-guard-allow: <reason>\` opts a line out):\n${bad.join('\n')}`).toEqual([])
})

// The scanner's own cases. The offending samples are built from pieces so this file passes its own scan.
const HASH = '#'
const fn = (name: string) => `${name}(1 2 3)`

test('flags hex colours of 3, 4, 6 and 8 digits, in strings and templates', () => {
  for (const hex of ['fff', 'ffff', 'c2410c', '16A34A80']) {
    expect(violations(`const a = '${HASH}${hex}'`)).toHaveLength(1)
    expect(violations(`const a = \`x ${'${'}y} ${HASH}${hex}\``)).toHaveLength(1)
  }
})

test('flags the colour functions and the arbitrary colour utilities', () => {
  for (const f of ['rgb', 'rgba', 'hsl', 'hsla']) expect(violations(`style={{ color: '${fn(f)}' }}`)).toHaveLength(1)
  expect(violations(`<i className="bg-[${HASH}c2410c] text-white" />`).length).toBeGreaterThan(0)
  expect(violations(`<i className="border-[${HASH}fff]" />`).length).toBeGreaterThan(0)
  expect(violations(`<i className="text-[${HASH}zzz]" />`)).toHaveLength(1)
})

test('lets entities, URL fragments, svg refs, non-hex words and tokens through', () => {
  expect(violations(`const a = '&${HASH}123;'`)).toEqual([])
  expect(violations(`const a = '/tasks/abc${HASH}fff'`)).toEqual([])
  expect(violations(`const a = 'https://x.dev/p${HASH}add'`)).toEqual([])
  expect(violations(`const a = 'url(${HASH}add)'`)).toEqual([])
  expect(violations(`const a = '${HASH}arrow' + '${HASH}zzzzzz' + '${HASH}12'`)).toEqual([])
  expect(violations(`const a = 'var(--status-success-fg)'; const b = 'color-mix(in srgb, var(--x) 12%, transparent)'`)).toEqual([])
  expect(violations(`const a = 'text-warning bg-warning-bg border-border-subtle'`)).toEqual([])
})

test('ignores JS comments, not a // inside a string', () => {
  expect(violations(`// was ${HASH}c2410c\nconst a = 1`)).toEqual([])
  expect(violations(`/* ${fn('rgb')}\n ${HASH}fff */ const a = 1`)).toEqual([])
  expect(violations(`const a = 1 // ${HASH}fff`)).toEqual([])
  expect(violations(`const u = 'http://x.dev'; const c = '${HASH}fff'`)).toHaveLength(1)
  expect(violations(`const r = /['"]/; const c = '${HASH}fff'`)).toHaveLength(1)
  expect(violations(`const t = \`a \${b ? \`c\` : ''}\`; const c = '${HASH}fff' // note`)).toHaveLength(1)
})

test('theme-guard-allow with a reason lets one line through; without a reason it does not', () => {
  expect(violations(`const a = '${HASH}fff' // theme-guard-allow: a test fixture`)).toEqual([])
  expect(violations(`const a = '${HASH}fff' // theme-guard-allow:`)).toHaveLength(1)
  expect(violations(`const a = '${HASH}fff'\nconst b = '${HASH}fff' // theme-guard-allow: x`)).toHaveLength(1)
})

test('reports the line number', () => {
  expect(violations(`const a = 1\n\nconst b = '${HASH}fff'`)[0]).toMatch(/^3: hex colour/)
})
