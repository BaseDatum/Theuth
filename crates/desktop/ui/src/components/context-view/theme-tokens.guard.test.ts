// The Context View & Prompt View UI takes every colour from the theme (`var(--…)`, Tailwind token utilities),
// so it follows light and dark themes automatically. This guard fails on any raw colour literal in any .ts/.tsx
// under components/context-view (tests included): a hex, an rgb()/rgba()/hsl() call, or a Tailwind `bg-[#…]` utility.
import { readdirSync, readFileSync } from 'node:fs'
import { dirname, join, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from 'vitest'

const ROOT = dirname(fileURLToPath(import.meta.url))
const ALLOW = /\/\/\s*theme-guard-allow:\s*\S/

const HEX = /(?<![&\w])(?<!url\()#[0-9a-fA-F]{3,8}\b/
const FN = /\b(?:rgba?|hsla?)\(/
const ARBITRARY =
  /\b(?:bg|text|border|fill|stroke|ring|outline|shadow|from|via|to|divide|decoration|accent|caret)-\[#/
const RULES: [string, RegExp][] = [
  ['hex colour', HEX],
  ['colour function (rgb, rgba, hsl)', FN],
  ['arbitrary #colour utility', ARBITRARY],
]

function stripComments(src: string): string {
  const out = [...src]
  const blank = (from: number, to: number) => {
    for (let k = from; k < to; k++) if (out[k] !== '\n') out[k] = ' '
  }
  const stack: ('brace' | 'expr')[] = []
  let tmpl = false
  let prev = ''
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

function violations(src: string): string[] {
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
  readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? walk(join(dir, e.name)) : /\.tsx?$/.test(e.name) ? [join(dir, e.name)] : [],
  )

test('no raw colour literal under components/context-view: theme tokens only', () => {
  const files = walk(ROOT)
  expect(files.length).toBeGreaterThanOrEqual(7)
  const bad = files.flatMap((f) =>
    violations(readFileSync(f, 'utf8')).map((v) => `${relative(ROOT, f)}:${v}`),
  )
  expect(
    bad,
    `raw colours (use var(--token) or a token utility; \`// theme-guard-allow: <reason>\` opts a line out):\n${bad.join('\n')}`,
  ).toEqual([])
})
