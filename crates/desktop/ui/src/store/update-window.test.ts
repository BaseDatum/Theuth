import '../components/settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { INITIAL } from '@/lib/link-status'
import { LOCAL, useEngines } from '@/link/engines'
import { useLinkFailure } from '@/components/link/LinkFailure'
import { DEFAULT_WINDOW_MIN, WINDOW_SETTING, engineUpdating, useEngineUpdating, useUpdateWindow, windowMs } from './update-window'

const store = useUpdateWindow
const NOW = 1_700_000_000_000

beforeEach(() => {
  localStorage.clear()
  vi.useFakeTimers()
  vi.setSystemTime(NOW)
  store.setState({ windows: {}, tick: 0, ownerRefused: false })
})
afterEach(() => vi.useRealTimers())

test('a window holds back the disconnect UI of its own engine only, until it settles or runs out', () => {
  store.getState().begin('', '2.44.1', '2.44.2', NOW + 10 * 60_000, { engine: 'phone-engine', name: 'mac-studio' })
  expect(engineUpdating(store.getState().windows, 'phone-engine', NOW + 1)).toBe(true)
  expect(engineUpdating(store.getState().windows, 'other-engine', NOW + 1)).toBe(false)
  // A window for a node reached through the mesh (no engine of this device) holds nothing back.
  store.getState().begin('xeus', '2.44.1', '2.44.2', NOW + 10 * 60_000)
  expect(engineUpdating(store.getState().windows, 'xeus', NOW + 1)).toBe(false)
  expect(engineUpdating(store.getState().windows, 'phone-engine', NOW + 10 * 60_000)).toBe(false)
  store.getState().settle('', { kind: 'rejoined', at: NOW + 5, version: '2.44.2' })
  expect(engineUpdating(store.getState().windows, 'phone-engine', NOW + 10)).toBe(false)
})

test('the window length is ten minutes unless ui.node-update-window-min says a sane number', () => {
  expect(windowMs()).toBe(DEFAULT_WINDOW_MIN * 60_000)
  localStorage.setItem(WINDOW_SETTING, '3')
  expect(windowMs()).toBe(3 * 60_000)
  for (const bad of ['0', '-5', 'soon', '5000', '']) {
    localStorage.setItem(WINDOW_SETTING, bad)
    expect(windowMs()).toBe(DEFAULT_WINDOW_MIN * 60_000)
  }
})

test('a deadline passing re-evaluates the subscribers, so the quiet ends on time', () => {
  const seen: number[] = []
  const off = store.subscribe((s) => seen.push(s.tick))
  store.getState().begin('', null, null, NOW + 5_000, { engine: 'e' })
  vi.advanceTimersByTime(5_002)
  expect(seen.at(-1)).toBeGreaterThan(0)
  expect(engineUpdating(store.getState().windows, 'e')).toBe(false)
  off()
})

test('an open window survives a reload; an expired one does not', async () => {
  store.getState().begin('', '1', '2', NOW + 60_000, { engine: 'e' })
  store.getState().begin('old', '1', '2', NOW + 1_000, { engine: 'old-e' })
  vi.setSystemTime(NOW + 2_000)
  vi.resetModules()
  const fresh = await import('./update-window')
  expect(Object.keys(fresh.useUpdateWindow.getState().windows)).toEqual([''])
})

test('useLinkFailure names no failure for an engine inside its window, and does again after it', async () => {
  useEngines.setState({
    engines: [{ id: 'e1', name: 'Studio', relayHost: 'r', secure: true, pairedAt: 1, lastSeen: 1, order: 0, kind: 'engine' }],
    link: { e1: { ...INITIAL, phase: 'lost', attempts: 3, retryAt: NOW + 4_000, sticky: 'engine-gone' } },
  })
  const Probe = () => h('i', { 'data-f': useLinkFailure('e1')?.kind ?? 'none' })
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const kind = () => host.querySelector('i')?.getAttribute('data-f')
  await act(async () => root.render(h(Probe)))
  expect(kind()).toBe('engine-gone')
  await act(async () => store.getState().begin('', '1', '2', NOW + 60_000, { engine: 'e1' }))
  expect(kind()).toBe('none')
  // The window runs out: the timer bumps the store, the hook re-evaluates, the failure is named again.
  await act(async () => void vi.advanceTimersByTime(61_000))
  expect(kind()).toBe('engine-gone')
  await act(async () => root.unmount())
  useEngines.setState({ engines: [], link: {}, active: LOCAL })
})

test('staggered windows each end on their own deadline: the timer re-arms for the next open one', async () => {
  useEngines.setState({ engines: [], link: {}, active: LOCAL })
  const seen: Record<string, boolean> = {}
  const Probe = () => {
    for (const id of ['a', 'b', 'c']) seen[id] = useEngineUpdating(id)
    return null
  }
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(h(Probe)))
  await act(async () => {
    store.getState().begin('peer-a', '1', '2', NOW + 61_500, { engine: 'a' })
    store.getState().begin('peer-b', '1', '2', NOW + 121_500, { engine: 'b' })
  })
  expect([seen.a, seen.b, seen.c]).toEqual([true, true, false])
  // A third window opened after the first timer was armed, its deadline between the other two.
  await act(async () => store.getState().begin('peer-c', '1', '2', NOW + 91_500, { engine: 'c' }))
  expect([seen.a, seen.b, seen.c]).toEqual([true, true, true])
  await act(async () => void vi.advanceTimersByTime(62_000))
  expect([seen.a, seen.b, seen.c]).toEqual([false, true, true])
  await act(async () => void vi.advanceTimersByTime(30_000))
  expect([seen.a, seen.b, seen.c]).toEqual([false, true, false])
  // On the base the timer is never re-armed after the first expiry, so b stays true past its deadline.
  await act(async () => void vi.advanceTimersByTime(30_000))
  expect([seen.a, seen.b, seen.c]).toEqual([false, false, false])
  await act(async () => root.unmount())
})
