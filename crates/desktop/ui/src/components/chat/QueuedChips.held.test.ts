// Held chips (a "Stop and hold queue" kept them out of the drain): the `Held` label, Send now / Discard, Send all /
// Discard all, in-flight disabling and the inline failure. Real chips over `makeApi` with a recording socket.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { type Api, makeApi } from '@/rpc/bindings/client'
import { useSessions } from '@/store/sessions'
import { QueuedChips } from './QueuedChips'
import { FRESH } from './slash'

const h0 = vi.hoisted(() => ({ api: null as unknown }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@/lib/mobile', () => ({ usePointerCoarse: () => false }))

const S = 'held-chips'
const wire = vi.fn<(method: string, params: unknown[]) => Promise<unknown>>()
let root: Root
let host: HTMLDivElement

const button = (text: string) => [...host.querySelectorAll('button')].find((b) => b.textContent === text)
const buttons = (text: string) => [...host.querySelectorAll('button')].filter((b) => b.textContent === text)
const click = (el: Element | undefined) => act(async () => void (el as HTMLElement | undefined)?.click())
const queue = (...rows: { id: string; text: string; held?: boolean }[]) =>
  act(async () => useSessions.getState().loadHistory(S, { ...FRESH, running: false, queued: rows }, 'replace'))

beforeEach(async () => {
  wire.mockReset().mockResolvedValue([])
  h0.api = makeApi({ call: <T>(method: string, params: unknown[]) => wire(method, params) as Promise<T> }) as Api
  useSessions.setState({ sessions: {} })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () =>
    root.render(h(QueryClientProvider, { client: new QueryClient() }, h(QueuedChips, { session: S, onEdit: () => undefined }))),
  )
})
afterEach(() => {
  act(() => root.unmount())
  host.remove()
})

test('a plain queue shows no Held label and no held buttons', async () => {
  await queue({ id: 'a', text: 'one' })
  expect(host.textContent).toContain('one')
  expect(host.textContent).not.toContain('Held')
  expect(button('Send now')).toBeUndefined()
  expect(button('Discard')).toBeUndefined()
})

test('a lone held chip shows Held, Send now and Discard; they call queue_release_held(session, [id]) and queue_discard_held(session, [id])', async () => {
  await queue({ id: 'a', text: 'one', held: true })
  expect(host.textContent).toContain('Held')
  expect(host.querySelector('[data-held]')).not.toBeNull()
  expect(button('Send all')).toBeUndefined()
  await click(button('Send now'))
  await click(button('Discard'))
  expect(wire.mock.calls).toEqual([
    ['queue_release_held', [S, ['a']]],
    ['queue_discard_held', [S, ['a']]],
  ])
})

test('Click-to-edit still withdraws a held chip into the box (the engine withdraws held inputs)', async () => {
  await queue({ id: 'a', text: 'one', held: true })
  wire.mockResolvedValue('one')
  await click(host.querySelector('button[title="Edit"]') ?? undefined)
  expect(wire.mock.calls).toEqual([['withdraw', [S, 'a']]])
})

test('while a call is in flight every held button is disabled; they come back when it settles', async () => {
  await queue({ id: 'a', text: 'one', held: true })
  let settle: (v: unknown) => void = () => {}
  wire.mockReturnValue(new Promise((r) => (settle = r)))
  await click(button('Send now'))
  expect(button('Send now')?.disabled).toBe(true)
  expect(button('Discard')?.disabled).toBe(true)
  await click(button('Send now'))
  expect(wire).toHaveBeenCalledTimes(1)
  await act(async () => settle([]))
  expect(button('Send now')?.disabled).toBe(false)
  expect(button('Discard')?.disabled).toBe(false)
})

test('a failed call shows its message inline as role=alert and re-enables the buttons; the next try clears it', async () => {
  await queue({ id: 'a', text: 'one', held: true })
  wire.mockRejectedValueOnce(new Error('engine said no'))
  await click(button('Discard'))
  const alert = host.querySelector('[role="alert"]')
  expect(alert?.textContent).toBe('engine said no')
  expect(button('Discard')?.disabled).toBe(false)
  await click(button('Discard'))
  expect(host.querySelector('[role="alert"]')).toBeNull()
})

test('two held chips: Send all releases all (session only, ids absent), Discard all omits ids; every held chip has its own Send now and Discard', async () => {
  await queue({ id: 'a', text: 'one', held: true }, { id: 'b', text: 'two', held: true }, { id: 'c', text: 'three' })
  expect(buttons('Send now')).toHaveLength(2)
  expect(buttons('Discard')).toHaveLength(2)
  await click(button('Send all'))
  await click(button('Discard all'))
  await click(buttons('Discard')[1])
  expect(wire.mock.calls).toEqual([
    ['queue_release_held', [S]],
    ['queue_discard_held', [S]],
    ['queue_discard_held', [S, ['b']]],
  ])
})

test('with several held, each chip Send now releases exactly its own id; the others stay Held until the engine reports the release', async () => {
  await queue({ id: 'a', text: 'one', held: true }, { id: 'b', text: 'two', held: true }, { id: 'c', text: 'three', held: true })
  expect(buttons('Send now')).toHaveLength(3)
  await click(buttons('Send now')[1])
  await click(buttons('Send now')[2])
  await click(buttons('Send now')[0])
  expect(wire.mock.calls).toEqual([
    ['queue_release_held', [S, ['b']]],
    ['queue_release_held', [S, ['c']]],
    ['queue_release_held', [S, ['a']]],
  ])
  expect(host.querySelectorAll('[data-held]')).toHaveLength(3)
  await act(async () => useSessions.getState().applyEvents([{ type: 'QueueReleased', session: S, ids: ['b'] }]))
  expect(host.querySelectorAll('[data-held]')).toHaveLength(2)
  expect(host.textContent).toContain('2 held')
  expect(buttons('Send now')).toHaveLength(2)
})

test('a per-chip Send now in flight disables every held button (Send all included); a failure shows role=alert and leaves the chip held', async () => {
  await queue({ id: 'a', text: 'one', held: true }, { id: 'b', text: 'two', held: true })
  let fail: (e: Error) => void = () => {}
  wire.mockReturnValueOnce(new Promise((_, r) => (fail = r)))
  await click(buttons('Send now')[0])
  for (const label of ['Send now', 'Discard']) for (const b of buttons(label)) expect(b.disabled).toBe(true)
  expect(button('Send all')?.disabled).toBe(true)
  expect(button('Discard all')?.disabled).toBe(true)
  await act(async () => fail(new Error('already delivered')))
  expect(host.querySelector('[role="alert"]')?.textContent).toBe('already delivered')
  expect(host.querySelectorAll('[data-held]')).toHaveLength(2)
  expect(buttons('Send now').every((b) => !b.disabled)).toBe(true)
})

test('the live chip keeps the queued hint, a held last chip does not steal it', async () => {
  await queue({ id: 'a', text: 'one' }, { id: 'b', text: 'two', held: true })
  const chips = [...host.querySelectorAll('[class*="rounded-full"]')].map((c) => c.textContent ?? '')
  expect(chips.find((c) => c.includes('one'))).toContain('queued')
  expect(chips.find((c) => c.includes('two'))).not.toContain('queued')
})

/** A button's accessible name as a screen reader computes it here: `aria-label`, else its text minus `aria-hidden` parts. */
const accessibleName = (el: Element): string => {
  const label = el.getAttribute('aria-label')
  if (label) return label
  const walk = (n: Node): string =>
    n.nodeType === Node.TEXT_NODE
      ? (n.textContent ?? '')
      : n instanceof Element && n.getAttribute('aria-hidden') === 'true'
        ? ''
        : [...n.childNodes].map(walk).join('')
  return walk(el).replace(/\s+/g, ' ').trim()
}
const byRole = (role: 'button', name: RegExp) =>
  [...host.querySelectorAll(`button, [role="${role}"]`)].filter((el) => name.test(accessibleName(el)))

test('a held chip has an accessible name that announces Held with its message; a plain chip does not', async () => {
  await queue({ id: 'a', text: 'hold this one', held: true }, { id: 'b', text: 'plain one' })
  expect(byRole('button', /^Held: .*hold this one/)).toHaveLength(1)
  expect(byRole('button', /plain one/).map(accessibleName)).not.toContainEqual(expect.stringMatching(/Held/))
  // The visible marker is not announced a second time.
  expect(byRole('button', /^Held$/)).toHaveLength(0)
})
