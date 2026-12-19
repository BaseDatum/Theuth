import '@/components/settings/test-dom'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { Link, Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test } from 'vitest'
import { installBackspaceGuard } from './backspace-guard'

// The bug: after a click outside the chat composer, Backspace/Delete took the app back a route. Nothing in the app binds
// it — WKWebView keeps WebKit's legacy default action (`EventHandler::defaultBackspaceEventHandler`): an unhandled,
// unmodified Backspace keydown on a non-editable target runs `backForward().goBack()`, and the router's entries are the
// page's history. jsdom has no such default, so `press` below plays it: after dispatch, if nobody cancelled the event
// and the target does not edit text, history goes back. (Forward Delete has no navigation default in WebKit; it is
// modelled the same way because the owner's Mac "delete" key and its fn-Delete must both do nothing outside a field.)

type Router = ReturnType<typeof createRouter>
let router: Router
let host: HTMLElement
let unmount = async () => {}
let uninstall = () => {}
// jsdom does not implement it; the router's scroll restoration calls it on every navigation.
window.scrollTo = () => {}

/** A shell like the app's: a nav, a chat composer, an editor, a checkbox, and the routed page. */
async function mountShell() {
  const root = createRootRoute({
    component: () =>
      h('div', { 'data-shell': '' },
        h('nav', null, h(Link, { to: '/a' }, 'A'), h(Link, { to: '/b' }, 'B')),
        h('main', null, h(Outlet)),
        h('div', { contentEditable: true, suppressContentEditableWarning: true, 'data-editor': '' }, 'note text'),
        h('input', { type: 'checkbox', 'aria-label': 'toggle' }),
        h('textarea', { 'aria-label': 'composer', defaultValue: 'hello' })),
  })
  const a = createRoute({ getParentRoute: () => root, path: '/a', component: () => h('p', { 'data-page': 'a' }, 'A') })
  const b = createRoute({ getParentRoute: () => root, path: '/b', component: () => h('p', { 'data-page': 'b' }, 'B') })
  router = createRouter({ routeTree: root.addChildren([a, b]), history: createMemoryHistory({ initialEntries: ['/a'] }) }) as unknown as Router
  host = document.body.appendChild(document.createElement('div'))
  const app = createRoot(host)
  unmount = async () => {
    await act(async () => app.unmount())
    host.remove()
  }
  await act(async () => app.render(h(RouterProvider, { router: router as never })))
  await act(async () => void (await router.navigate({ to: '/b' as never })))
  expect(router.state.location.pathname).toBe('/b')
}

/** WebKit's editor owns Backspace in editable text (it deletes); anywhere else the default is the history move. */
const editsText = (el: EventTarget) =>
  el instanceof HTMLTextAreaElement || (el instanceof HTMLInputElement && el.type === 'text') || (el instanceof HTMLElement && el.closest('[contenteditable="true"]') !== null)

/** Dispatch a keydown the way the webview delivers it, then play WKWebView's default action. */
async function press(target: EventTarget, key: 'Backspace' | 'Delete', init: KeyboardEventInit = {}) {
  const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, composed: true, ...init })
  await act(async () => {
    target.dispatchEvent(e)
    if (!e.defaultPrevented && !e.metaKey && !e.ctrlKey && !e.altKey && !editsText(target)) {
      if (e.shiftKey) router.history.forward()
      else router.history.back()
    }
  })
  await act(async () => {})
  return e
}

beforeEach(async () => {
  // As `main.tsx` does at boot, before anything mounts.
  uninstall = installBackspaceGuard(window)
  await mountShell()
})
afterEach(async () => {
  uninstall()
  await unmount()
})

describe('Backspace / Delete outside a text field', () => {
  test.each(['Backspace', 'Delete'] as const)('%s on the body (focus left the composer) does not navigate', async (key) => {
    ;(document.activeElement as HTMLElement | null)?.blur()
    expect(document.activeElement).toBe(document.body)
    const e = await press(document.body, key)
    expect(router.state.location.pathname).toBe('/b')
    expect(host.querySelector('[data-page="b"]')).not.toBeNull()
    expect(e.defaultPrevented).toBe(true)
  })

  test.each(['Backspace', 'Delete'] as const)('%s on a focused non-editable control (a nav link, a checkbox) does not navigate', async (key) => {
    for (const el of [host.querySelector<HTMLElement>('nav a')!, host.querySelector<HTMLElement>('input[type=checkbox]')!]) {
      el.focus()
      const e = await press(el, key)
      expect(e.defaultPrevented).toBe(true)
      expect(router.state.location.pathname).toBe('/b')
    }
  })

  test('Shift+Backspace (WebKit: forward) does not navigate either', async () => {
    await act(async () => router.history.back())
    expect(router.state.location.pathname).toBe('/a')
    await press(document.body, 'Backspace', { shiftKey: true })
    expect(router.state.location.pathname).toBe('/a')
  })

  test.each(['Backspace', 'Delete'] as const)('%s in the composer textarea and in an editor keeps its default (deletes) and does not navigate', async (key) => {
    for (const el of [host.querySelector<HTMLElement>('textarea')!, host.querySelector<HTMLElement>('[data-editor]')!]) {
      el.focus()
      const e = await press(el, key)
      expect(e.defaultPrevented).toBe(false)
      expect(router.state.location.pathname).toBe('/b')
    }
  })

  test('a view that binds Backspace still receives it on its own element', async () => {
    const view = host.appendChild(document.createElement('div'))
    view.tabIndex = 0
    let backs = 0
    view.addEventListener('keydown', (e) => {
      if (e.key === 'Backspace') backs++
    })
    view.focus()
    await press(view, 'Backspace')
    expect(backs).toBe(1)
    await press(document.body, 'Backspace')
    expect(backs).toBe(1)
    expect(router.state.location.pathname).toBe('/b')
  })

  test('chords with ⌘/⌃/⌥ are left alone (menus and editors own them)', async () => {
    const e = await press(document.body, 'Backspace', { metaKey: true })
    expect(e.defaultPrevented).toBe(false)
  })
})

test('main.tsx installs the guard at boot, for every window', () => {
  const main = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', 'main.tsx'), 'utf8')
  expect(main).toMatch(/^installBackspaceGuard\(\)$/m)
})
