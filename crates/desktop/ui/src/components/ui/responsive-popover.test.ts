import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test } from 'vitest'
import { ResponsivePopover } from './responsive-popover'
import { safeChromeStyle } from './safe-chrome'

const origMatchMedia = window.matchMedia
let root: ReturnType<typeof createRoot> | null = null
let host: HTMLElement | null = null

function setViewport({ mobile = false, coarse = false, kbInset }: { mobile?: boolean; coarse?: boolean; kbInset?: number }) {
  window.__theuthKbInset = kbInset
  window.matchMedia = ((query: string) => ({
    matches: (query.includes('max-width: 767px') && mobile) || (query.includes('pointer: coarse') && coarse),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia
}

afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  root = null
  host = null
  window.matchMedia = origMatchMedia
  window.__theuthKbInset = undefined
})

function mount(props: Partial<Parameters<typeof ResponsivePopover>[0]> = {}) {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  act(() =>
    root!.render(
      h(
        ResponsivePopover,
        {
          open: true,
          title: 'Actions',
          popoverClassName: 'w-64 p-1',
          trigger: h('button', { type: 'button', 'data-trigger': '' }, 'Open'),
          ...props,
        },
        h('div', { 'data-body': '' }, 'Hello'),
      ),
    ),
  )
}

test('ResponsivePopover renders a portaled Popover on desktop without overflow classes on PopoverContent', () => {
  setViewport({ mobile: false })
  mount()
  const content = document.querySelector<HTMLElement>('[data-slot="popover-content"]')
  expect(content).not.toBeNull()
  expect(document.querySelector('[data-slot="sheet-content"]')).toBeNull()
  expect(content!.className).toContain('max-w-[calc(100vw-1rem)]')
  expect(content!.className).toContain('w-64')
  // Liquid Glass rule: never place overflow-y-auto or overflow-hidden on PopoverContent itself.
  expect(content!.className.split(/\s+/)).not.toContain('overflow-y-auto')
  expect(content!.className.split(/\s+/)).not.toContain('overflow-hidden')
  expect(content!.querySelector('[data-body]')?.textContent).toBe('Hello')
})

test('ResponsivePopover renders a keyboard-aware bottom Sheet on mobile with inner scroll and safe-bottom clearance', () => {
  setViewport({ mobile: true, kbInset: 260 })
  mount({ showTitle: true })
  expect(document.querySelector('[data-slot="popover-content"]')).toBeNull()
  const sheet = document.querySelector<HTMLElement>('[data-slot="sheet-content"]')
  expect(sheet).not.toBeNull()
  expect(sheet!.className).toContain('max-h-[min(80dvh,calc(var(--visible-band,100dvh)-2rem))]')
  expect(sheet!.style.bottom).toBe('260px')
  // Safe-bottom is composed onto SheetContent even when p-0 is passed.
  expect(sheet!.style.paddingBottom).toBe('var(--safe-bottom)')
  // Title is visible when showTitle is set; close X button is omitted.
  const title = sheet!.querySelector('[data-slot="sheet-title"]')!
  expect(title.textContent).toBe('Actions')
  expect(title.className).not.toContain('sr-only')
  expect(sheet!.querySelector('[data-slot="sheet-close"]')).toBeNull()
  // Inner wrapper owns scrolling.
  const body = sheet!.querySelector('[data-body]')!
  expect(body.parentElement?.className).toContain('overflow-y-auto')
  expect(body.parentElement?.className).toContain('overscroll-contain')
})

const safeBottomPadding = (className: string | undefined, paddingBottom: string | undefined) =>
  safeChromeStyle(className, paddingBottom === undefined ? undefined : { paddingBottom }, ['bottom'])?.paddingBottom

test('safeChromeStyle composes caller pb/py/p classes with --safe-bottom without double-counting', () => {
  expect(safeBottomPadding(undefined, undefined)).toBe('var(--safe-bottom)')
  expect(safeBottomPadding('gap-3 px-4 pb-6', undefined)).toBe('calc(var(--spacing, 0.25rem) * 6 + var(--safe-bottom))')
  expect(safeBottomPadding('p-3', undefined)).toBe('calc(var(--spacing, 0.25rem) * 3 + var(--safe-bottom))')
  expect(safeBottomPadding('p-0', undefined)).toBe('var(--safe-bottom)')
  expect(safeBottomPadding('py-4 pb-0', undefined)).toBe('var(--safe-bottom)')
  expect(safeBottomPadding('px-4 md:pb-6', undefined)).toBe('var(--safe-bottom)')
  expect(safeBottomPadding('px-4 pb-[calc(1rem+var(--safe-bottom))]', undefined)).toBeUndefined()
  expect(safeBottomPadding('p-0', '12px')).toBe('calc(12px + var(--safe-bottom))')
  expect(safeBottomPadding('p-0', 'calc(1rem + var(--safe-bottom))')).toBe('calc(1rem + var(--safe-bottom))')
})
