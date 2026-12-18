import { afterEach, describe, expect, it } from 'vitest'
import {
  SNAPSHOT_MAX_BYTES,
  buildSnapshot,
  isStale,
  markLive,
  parseSnapshot,
  rememberPage,
  resetBootSnapshot,
  sessionOfHref,
  setBootSnapshot,
} from './boot-snapshot'
import { canMountBeforeInfo } from '@/store/connection'
import { resetStartupMarks, snapshotStale } from './startup-marks'

afterEach(() => {
  resetBootSnapshot()
  resetStartupMarks()
})

describe('boot snapshot (254 P3)', () => {
  it('carries the open session and its last page', () => {
    rememberPage('s1', { history: [{ kind: 'user', text: 'hi' }] })
    const snap = buildSnapshot({ engine: 'local', engineId: '/d', href: '/c/s1', sessions: [{ id: 's1' }, { id: 's2' }] })
    expect(snap?.session).toBe('s1')
    expect(snap?.page).toEqual({ history: [{ kind: 'user', text: 'hi' }] })
    expect(parseSnapshot(JSON.parse(JSON.stringify(snap)), 'local')).toMatchObject({ session: 's1', href: '/c/s1' })
  })

  it('drops a page too large to keep, never the sidebar', () => {
    rememberPage('big', { history: ['x'.repeat(SNAPSHOT_MAX_BYTES)] })
    const snap = buildSnapshot({ engine: 'local', engineId: null, href: '/c/big', sessions: [{ id: 'big' }] })
    expect(snap?.page).toBeNull()
    expect(snap?.sessions).toHaveLength(1)
  })

  it('refuses snapshots of another engine or version', () => {
    expect(parseSnapshot({ v: 1, engine: 'other', sessions: [] }, 'local')).toBeNull()
    expect(parseSnapshot({ v: 99, engine: 'local', sessions: [] }, 'local')).toBeNull()
    expect(parseSnapshot({ v: 1, engine: 'local', sessions: [], href: 'https://x' }, 'local')).toBeNull()
  })

  it('is stale until the engine answers, and the marks say so', () => {
    setBootSnapshot({ v: 1, engine: 'local', engine_id: '/d', at: 0, href: '/', sessions: [], session: null, page: null })
    expect(isStale()).toBe(true)
    expect(snapshotStale()).toBe(true)
    markLive('/d')
    expect(isStale()).toBe(false)
    expect(snapshotStale()).toBe(false)
  })

  it('reads the session out of a chat route', () => {
    expect(sessionOfHref('/c/abc?seq=3')).toBe('abc')
    expect(sessionOfHref('/agents')).toBeNull()
    expect(sessionOfHref(null)).toBeNull()
  })

  it('lets the desktop engine mount before info only with a snapshot', () => {
    expect(canMountBeforeInfo('local', [], true, false)).toBe(false)
    expect(canMountBeforeInfo('local', [], false, false, true)).toBe(true)
  })
})
