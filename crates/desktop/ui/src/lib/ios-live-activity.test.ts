import { beforeEach, describe, expect, test, vi } from 'vitest'

const state = vi.hoisted(() => ({
  ios: true,
  invokes: [] as { cmd: string; args: unknown }[],
  listener: null as (() => void) | null,
}))

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (cmd: string, args: unknown) => {
    state.invokes.push({ cmd, args })
    return Promise.resolve(null)
  },
}))
vi.mock('@tauri-apps/api/event', () => ({
  listen: (_name: string, cb: () => void) => {
    state.listener = cb
    return Promise.resolve(() => {
      state.listener = null
    })
  },
}))
vi.mock('@/lib/platform', () => ({ isIos: () => state.ios }))

import {
  activityMode,
  buildReport,
  installLiveActivityListener,
  onAudioStop,
  routeSession,
  runStops,
  send,
} from './ios-live-activity'

const base = {
  nativeCall: false,
  owners: new Map(),
  pathname: '/c/s-route',
  title: (s: string) => ({ 's-route': 'Groceries', 's-talk': 'Planning call' })[s],
  isPrivate: () => false,
}

describe('ios live activity (web half)', () => {
  beforeEach(() => {
    state.ios = true
    state.invokes = []
  })

  test('mode follows the holders by priority; a native call wins', () => {
    expect(activityMode(new Set(), false)).toBeNull()
    expect(activityMode(new Set(['speak']), false)).toBe('speak')
    expect(activityMode(new Set(['speak', 'record']), false)).toBe('record')
    expect(activityMode(new Set(['speak', 'dictate', 'record']), false)).toBe('dictate')
    expect(activityMode(new Set(['dictate', 'talk']), false)).toBe('talk')
    expect(activityMode(new Set(), true)).toBe('call')
  })

  test('route session parsing', () => {
    expect(routeSession('/c/01a24229-195c')).toBe('01a24229-195c')
    expect(routeSession('/c/abc/def')).toBe('abc')
    expect(routeSession('/tasks/1')).toBeNull()
    expect(routeSession('/c/')).toBeNull()
  })

  test('report: owner first, else the chat on screen; private titles never leave', () => {
    expect(buildReport({ ...base, uses: new Set(['dictate']) })).toEqual({ mode: 'dictate', session: 's-route', title: 'Groceries' })
    const owners = new Map([['talk', 's-talk']] as const)
    expect(buildReport({ ...base, uses: new Set(['talk']), owners })).toEqual({ mode: 'talk', session: 's-talk', title: 'Planning call' })
    expect(buildReport({ ...base, uses: new Set(['record']), isPrivate: () => true })).toEqual({ mode: 'record', session: 's-route', title: null })
    expect(buildReport({ ...base, uses: new Set() })).toEqual({ mode: null, session: null, title: null })
  })

  test('audio stops → a null report reaches the native bridge; repeats are dropped', () => {
    send({ mode: 'dictate', session: 's1', title: 'A' })
    send({ mode: 'dictate', session: 's1', title: 'A' })
    send({ mode: null, session: null, title: null })
    expect(state.invokes).toEqual([
      { cmd: 'ios_live_activity_set', args: { mode: 'dictate', session: 's1', title: 'A' } },
      { cmd: 'ios_live_activity_set', args: { mode: null, session: null, title: null } },
    ])
  })

  test('off iOS nothing is sent', () => {
    state.ios = false
    send({ mode: 'speak', session: null, title: null })
    expect(state.invokes).toEqual([])
  })

  test('Stop runs every registered stop, even after one throws', async () => {
    const calls: string[] = []
    const offA = onAudioStop(() => {
      calls.push('a')
      throw new Error('boom')
    })
    const offB = onAudioStop(() => calls.push('b'))
    const un = installLiveActivityListener()
    await Promise.resolve()
    state.listener?.()
    expect(calls).toEqual(['a', 'b'])
    offA()
    runStops()
    expect(calls).toEqual(['a', 'b', 'b'])
    offB()
    un()
  })
})
