// Design 250 §4: a ```typst fence typeset by the engine — the page SVG drawn at its pt size and sanitised, the error card
// naming line:col, the dimmed source while streaming, and a fresh compile when the theme flips.
import '../settings/test-dom'
import { act } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { CompileOutput } from '@/lib/typst-types'
import { fontFamilies, hexColor } from '@/lib/typst-theme'
import { sanitizeSvg, TypstFence } from './TypstBlock'

const api = { typst_compile: vi.fn<(source: string, layout: string, theme: { appearance: string }) => Promise<CompileOutput>>() }
vi.mock('@/store/connection', () => ({ useConnection: (pick: (s: { api: unknown }) => unknown) => pick({ api }) }))

const SVG = '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="90pt" height="30pt" viewBox="0 0 90 30"><path id="g1" d="M0 0L1 1"/><use xlink:href="#g1"/></svg>'
const ok = (svg = SVG): CompileOutput => ({
  key: 'k',
  ok: true,
  pages: [{ index: 0, hash: 'h', widthPt: 90, heightPt: 30, svg }],
  diagnostics: [],
  notes: [],
  slides: false,
  cached: false,
  millis: 3,
})
const broken: CompileOutput = {
  ...ok(),
  ok: false,
  pages: [],
  diagnostics: [
    { severity: 'error', message: 'unknown variable: foo', hints: ['did you mean `for`?'], file: null, line: 2, col: 4, endLine: 2, endCol: 7 },
    { severity: 'warning', message: 'unknown font family: x', hints: [], file: 'theme preamble', line: 2, col: 39, endLine: 2, endCol: 40 },
  ],
}

let root: Root
let host: HTMLElement
const tick = () => new Promise<void>((r) => setTimeout(r, 0))
async function mount(code: string, isIncomplete = false) {
  await act(async () => {
    root.render(<TypstFence code={code} language="typst" isIncomplete={isIncomplete} />)
    await tick()
  })
}

beforeEach(() => {
  api.typst_compile.mockReset()
  document.documentElement.classList.remove('dark')
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
})
afterEach(() => {
  act(() => root.unmount())
  host.remove()
})

test('a closed fence compiles inline under the theme and draws the page at its pt size (1 pt = 4/3 px)', async () => {
  api.typst_compile.mockResolvedValue(ok())
  await mount('$ x^2 $ // render')
  expect(api.typst_compile).toHaveBeenCalledWith('$ x^2 $ // render', 'inline', expect.objectContaining({ appearance: 'light' }))
  const page = host.querySelector<HTMLElement>('[data-typst-page="0"]')!
  expect(page.style.width).toBe('120px')
  expect(page.querySelector('svg use')?.getAttribute('xlink:href')).toBe('#g1')
})

test('a streaming fence shows its source dimmed and does not compile', async () => {
  await mount('$ x = (-b', true)
  expect(host.querySelector('[data-streamdown="typst-pending"]')?.textContent).toBe('$ x = (-b')
  expect(api.typst_compile).not.toHaveBeenCalled()
})

test('a failing compile shows line:col, the hint, and the source with that line marked', async () => {
  api.typst_compile.mockResolvedValue(broken)
  await mount('= Title\n#foo(1)\n')
  const card = host.querySelector('[data-streamdown="typst-error"]')!
  expect(card.textContent).toContain('2:4 unknown variable: foo')
  expect(card.textContent).toContain('hint: did you mean `for`?')
  expect(card.textContent).not.toContain('more')
  const toggle = [...card.querySelectorAll('button')].find((b) => b.textContent === 'show source')!
  await act(async () => toggle.click())
  expect(card.querySelector('[data-marked]')?.textContent).toBe('2#foo(1)')
})

test('flipping the theme compiles again under the dark palette', async () => {
  api.typst_compile.mockResolvedValue(ok())
  await mount('$ a + b $ // flip')
  expect(api.typst_compile).toHaveBeenCalledTimes(1)
  await act(async () => {
    document.documentElement.classList.add('dark')
    await tick()
    await tick()
  })
  expect(api.typst_compile).toHaveBeenCalledTimes(2)
  expect(api.typst_compile.mock.calls[1]![2].appearance).toBe('dark')
})

test('sanitizeSvg strips scripts, foreignObject, handlers and external references; keeps fragments and inline images', () => {
  const dirty =
    '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" onload="alert(1)">' +
    '<script>alert(2)</script><foreignObject><div xmlns="http://www.w3.org/1999/xhtml">x</div></foreignObject>' +
    '<a href="https://evil.example/"><rect onclick="alert(3)" style="fill:url(https://evil.example/p)"/></a>' +
    '<use xlink:href="#g1"/><image href="data:image/png;base64,AAAA"/><image href="https://evil.example/i.png"/>' +
    '<style>@import url(https://evil.example/s.css); .a{fill:url(#grad)}</style></svg>'
  const clean = sanitizeSvg(dirty)
  expect(clean).not.toMatch(/script|foreignObject|onload|onclick|evil\.example|alert/)
  expect(clean).toContain('xlink:href="#g1"')
  expect(clean).toContain('href="data:image/png;base64,AAAA"')
  expect(clean).toContain('url(#grad)')
  expect(sanitizeSvg('<html><body>not svg</body></html>')).toBe('')
})

test('theme helpers: CSS colours to #rrggbb, a CSS font stack to concrete families', () => {
  expect(hexColor('#abc', '#000000')).toBe('#aabbcc')
  expect(hexColor('#d4c4a880', '#000000')).toBe('#d4c4a8')
  expect(hexColor('rgb(18, 16, 14)', '#000000')).toBe('#12100e')
  expect(hexColor('oklch(0.5 0.1 200)', '#123456')).toBe('#123456')
  expect(fontFamilies('-apple-system-body, ui-sans-serif, -apple-system, system-ui, "Segoe UI", Helvetica, Arial, sans-serif')).toBe('Segoe UI, Helvetica, Arial')
  expect(fontFamilies('ui-monospace, monospace')).toBeNull()
})
