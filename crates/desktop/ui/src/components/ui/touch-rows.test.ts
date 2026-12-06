// `collisionPadding` needs the status-bar inset in px, and CSS `env()` has no JS API: the probe reads it back through
// computed style. jsdom has no `env()`, so the computed padding is stubbed the way WebKit reports it.
import '@/components/settings/test-dom'
import { afterEach, expect, test, vi } from 'vitest'
import { safeAreaTopPx } from './touch-rows'

afterEach(() => vi.restoreAllMocks())

test('safeAreaTopPx reads the probe element padding, re-reads when the window size changes, and leaves no probe behind', () => {
  const padding = vi.fn<(el: Element) => string>().mockReturnValue('47px')
  vi.spyOn(window, 'getComputedStyle').mockImplementation((el) => ({ paddingTop: padding(el) }) as CSSStyleDeclaration)
  const before = document.body.children.length
  window.innerWidth = 390
  expect(safeAreaTopPx()).toBe(47)
  expect(document.body.children.length).toBe(before)
  expect(safeAreaTopPx()).toBe(47)
  expect(padding).toHaveBeenCalledTimes(1)
  padding.mockReturnValue('0px')
  window.innerWidth = 844
  expect(safeAreaTopPx()).toBe(0)
  expect(padding).toHaveBeenCalledTimes(2)
})

test('safeAreaTopPx is 0 where env() is unsupported (empty computed padding)', () => {
  vi.spyOn(window, 'getComputedStyle').mockImplementation(() => ({ paddingTop: '' }) as CSSStyleDeclaration)
  window.innerWidth = 1024
  expect(safeAreaTopPx()).toBe(0)
})
