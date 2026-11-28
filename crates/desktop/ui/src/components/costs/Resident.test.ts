import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { CostsResident } from './Resident'

const env = vi.hoisted(() => ({ pathname: '/c/chat' }))
vi.mock('@tanstack/react-router', () => ({
  useRouterState: ({ select }: { select(s: { location: { pathname: string; search: object } }): unknown }) => select({ location: { pathname: env.pathname, search: {} } }),
}))
vi.mock('./CostsPage', () => ({ CostsPage: () => null }))

// Ours is an own property of `HTMLElement.prototype` over jsdom's `Element.prototype.clientWidth`; deleting it restores that.
const proto = HTMLElement.prototype as { clientWidth?: number }
afterEach(() => {
  delete proto.clientWidth
  vi.useRealTimers()
  document.body.innerHTML = ''
})

test('mounts lazily on first /costs visit, then stays resident with frozen width while hidden', async () => {
  vi.useFakeTimers()
  let column = 900
  Object.defineProperty(proto, 'clientWidth', { configurable: true, get: () => column })
  const root = createRoot(document.body.appendChild(document.createElement('div')))
  const go = (pathname: string) => act(async () => ((env.pathname = pathname), root.render(h(CostsResident))))
  await go('/c/chat')
  // Does NOT eagerly pre-render before /costs is visited.
  await act(async () => void vi.advanceTimersByTime(5_000))
  expect(document.querySelector('.absolute')).toBeNull()
  // Visiting /costs mounts it live at full column width.
  await go('/costs')
  const box = document.querySelector<HTMLElement>('.absolute')!
  expect(box).not.toBeNull()
  expect(box.hasAttribute('inert')).toBe(false)
  expect([box.style.width, box.style.right]).toEqual(['', ''])
  // Leaving pins the width it had so background resizes lay nothing out.
  await go('/c/chat')
  expect(box.hasAttribute('inert')).toBe(true)
  expect([box.style.width, box.style.right]).toEqual(['900px', 'auto'])
  // The sidebar toggles while away: the pinned width stays.
  column = 1100
  await go('/c/other')
  expect(box.style.width).toBe('900px')
  // Returning to /costs restores full column sizing.
  await go('/costs')
  expect(box.hasAttribute('inert')).toBe(false)
  expect([box.style.width, box.style.right]).toEqual(['', ''])
  // Leaving again pins the column's width as it is now.
  await go('/c/chat')
  expect([box.style.width, box.style.right]).toEqual(['1100px', 'auto'])
  await act(async () => root.unmount())
})
