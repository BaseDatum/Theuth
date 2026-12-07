import '@/components/settings/test-dom'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, expect, test } from 'vitest'
import { Shortcuts } from './Shortcuts'

const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
const origUA = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent')

function setPlatform(mac: boolean) {
  Object.defineProperty(navigator, 'platform', { configurable: true, value: mac ? 'MacIntel' : 'Linux x86_64' })
  Object.defineProperty(navigator, 'userAgent', { configurable: true, value: mac ? 'Macintosh' : 'X11; Linux x86_64' })
}

beforeEach(() => localStorage.clear())
afterEach(() => {
  if (origPlatform) Object.defineProperty(Navigator.prototype, 'platform', origPlatform)
  if (origUA) Object.defineProperty(Navigator.prototype, 'userAgent', origUA)
})

/** The value of the read-only field in the row labelled `name`. */
const chordOf = (html: string, name: string): string | undefined =>
  new RegExp(`${name}</[^>]+>(?:(?!<input).)*<input[^>]*value="([^"]*)"`, 's').exec(html)?.[1]

test('Settings › Shortcuts lists Close tile with ⌥⌘W on macOS, in the first group with the others', () => {
  setPlatform(true)
  const html = renderToStaticMarkup(createElement(Shortcuts))
  expect(chordOf(html, 'Close tile')).toBe('⌥⌘W')
  expect(chordOf(html, 'Search')).toBe('⌘K')
  expect(html.indexOf('Close tile')).toBeGreaterThan(html.indexOf('Show shortcuts'))
  expect(html.indexOf('Close tile')).toBeLessThan(html.indexOf('>Composer<'))
})

test('Close tile is Ctrl+Alt+W elsewhere (Trellis’s own keymap)', () => {
  setPlatform(false)
  expect(chordOf(renderToStaticMarkup(createElement(Shortcuts)), 'Close tile')).toBe('Ctrl+Alt+W')
})
