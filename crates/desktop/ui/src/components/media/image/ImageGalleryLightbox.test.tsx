import '../../settings/test-dom'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test } from 'vitest'
import { ImageGalleryLightbox, type LightboxSlideItem } from './ImageGalleryLightbox'

const slide = (name: string): LightboxSlideItem => ({ src: `data:image/gif;base64,R0lGODlhAQABAAAAACw=#${name}`, title: name, filename: `${name}.png` })
const before = slide('before')
const after = slide('after')

let root: Root | undefined
let host: HTMLElement | undefined
async function open(slides: readonly LightboxSlideItem[], index = 0) {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(createElement(ImageGalleryLightbox, { open: true, index, slides, onClose: () => {} })))
  await act(async () => void (await new Promise((r) => setTimeout(r, 30))))
}
afterEach(async () => {
  await act(async () => root?.unmount())
  host?.remove()
  document.body.replaceChildren()
  root = host = undefined
})

const yarlRoot = () => document.querySelector<HTMLElement>('.yarl__root')!
const cssVar = (name: string) => yarlRoot().style.getPropertyValue(name)
/** On a desktop or web shell every `env(safe-area-inset-*)` is 0, so `--safe-*` is 0: read the variable as 0px. */
const withNoInsets = (value: string) => value.replace(/var\(--safe-(?:top|right|bottom|left)(?:,\s*0px)?\)/g, '0px').replace(/calc\(0px \+ (\d+)px\)/g, '$1px')
/** CSS shorthand `a b c d` -> four sides (split on spaces outside parentheses). */
const sides = (value: string) => {
  const p = value.trim().split(/\s+(?![^(]*\))/)
  return [p[0], p[1] ?? p[0], p[2] ?? p[0], p[3] ?? p[1] ?? p[0]]
}

test('toolbar clears the top safe-area inset (status bar, notch, Dynamic Island) on top of the default 8px', async () => {
  await open([before, after])
  const [top] = sides(cssVar('--yarl__toolbar_padding'))
  expect(top).toBe('calc(var(--safe-top, 0px) + 8px)')
})

test('toolbar and thumbnails respect the left and right insets in landscape', async () => {
  await open([before, after])
  const [, right, , left] = sides(cssVar('--yarl__toolbar_padding'))
  expect(right).toBe('calc(var(--safe-right, 0px) + 8px)')
  expect(left).toBe('calc(var(--safe-left, 0px) + 8px)')
  const [, tRight, , tLeft] = sides(cssVar('--yarl__thumbnails_container_padding'))
  expect(tRight).toBe('calc(var(--safe-right, 0px) + 16px)')
  expect(tLeft).toBe('calc(var(--safe-left, 0px) + 16px)')
  expect(document.querySelector<HTMLElement>('.yarl__navigation_prev')!.style.left).toBe('var(--safe-left, 0px)')
  expect(document.querySelector<HTMLElement>('.yarl__navigation_next')!.style.right).toBe('var(--safe-right, 0px)')
})

test('thumbnail strip clears the bottom inset (home indicator)', async () => {
  await open([before, after])
  const [, , bottom] = sides(cssVar('--yarl__thumbnails_container_padding'))
  expect(bottom).toBe('calc(var(--safe-bottom, 0px) + 16px)')
})

test('with no insets (desktop, web) every padding equals the lightbox library default', async () => {
  await open([before, after])
  expect(sides(withNoInsets(cssVar('--yarl__toolbar_padding')))).toEqual(['8px', '8px', '8px', '8px'])
  expect(sides(withNoInsets(cssVar('--yarl__thumbnails_container_padding')))).toEqual(['16px', '16px', '16px', '16px'])
  expect(document.querySelector<HTMLElement>('.yarl__navigation_prev')!.style.left).toBe('var(--safe-left, 0px)')
})

test('toolbar buttons are at least 44 x 44 CSS px', async () => {
  await open([before, after])
  const buttons = [...document.querySelectorAll<HTMLElement>('.yarl__toolbar .yarl__button')]
  expect(buttons.length).toBeGreaterThanOrEqual(3)
  for (const b of buttons) {
    expect(b.style.minWidth, b.getAttribute('aria-label') ?? '').toBe('44px')
    expect(b.style.minHeight).toBe('44px')
  }
})

test('a two-image compare lightbox lists each image once in the thumbnail strip', async () => {
  await open([before, after])
  const thumbs = [...document.querySelectorAll<HTMLElement>('.yarl__thumbnails_thumbnail')].filter((t) => t.querySelector('img'))
  expect(thumbs.map((t) => t.querySelector('img')!.getAttribute('src'))).toEqual([before.src, after.src])
})
