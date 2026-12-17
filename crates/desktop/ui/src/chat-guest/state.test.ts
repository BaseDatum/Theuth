import { describe, expect, test } from 'vitest'
import { initialState, reduce, type GuestState } from './state'
import type { GuestEntry, GuestEvent } from './types'

const welcome = (over: Partial<{ seq: number; running: boolean }> = {}) =>
  ({ t: 'welcome', guest: 'g_me', mode: 'interact', title: 'Plan', expires_ms: 9e12, running: false, seq: 10, viewers: 1, ...over }) as const

const user = (id: string, text: string, author: GuestEntry & { kind: 'user' } extends { author: infer A } ? A : never): GuestEntry =>
  ({ kind: 'user', id, at: 1, text, author, files: [] })

function run(...frames: Parameters<typeof reduce>[1][]): GuestState {
  return frames.reduce(reduce, initialState())
}

describe('guest transcript state', () => {
  test('history pages prepend in order and keep the older-page cursor', () => {
    const s = run(
      welcome(),
      { t: 'history', entries: [user('u2', 'two', { kind: 'owner' })], before: 'c1' },
      { t: 'history', entries: [user('u1', 'one', { kind: 'owner' })], before: null },
    )
    expect(s.rows.map((r) => r.key)).toEqual(['u:u1', 'u:u2'])
    expect(s.older).toBeNull()
  })

  test('assistant_text replaces the whole text of its message and turn_finished settles it', () => {
    let s = run(welcome(), { t: 'event', seq: 11, ev: { kind: 'turn_started', author: { kind: 'owner' } } })
    s = reduce(s, { t: 'event', seq: 12, ev: { kind: 'assistant_text', id: 'a1', text: 'Hel' } })
    s = reduce(s, { t: 'event', seq: 13, ev: { kind: 'assistant_text', id: 'a1', text: 'Hello' } })
    expect(s.rows).toHaveLength(1)
    expect(s.rows[0]).toMatchObject({ kind: 'assistant', text: 'Hello', streaming: true })
    s = reduce(s, { t: 'event', seq: 14, ev: { kind: 'turn_finished' } })
    expect(s.rows[0]).toMatchObject({ streaming: false })
    expect(s.running).toBe(false)
  })

  test('events at or below the last seen seq are ignored (resume replay overlap)', () => {
    let s = run(welcome(), { t: 'event', seq: 11, ev: { kind: 'assistant_text', id: 'a1', text: 'x' } })
    s = reduce(s, { t: 'event', seq: 11, ev: { kind: 'assistant_text', id: 'a1', text: 'stale' } })
    expect(s.rows[0]).toMatchObject({ text: 'x' })
    expect(s.seq).toBe(11)
  })

  test('a resumed welcome keeps the transcript and never moves seq backwards', () => {
    let s = run(welcome(), { t: 'event', seq: 15, ev: { kind: 'assistant_text', id: 'a1', text: 'x' } })
    s = reduce(s, welcome({ seq: 15 }))
    expect(s.rows).toHaveLength(1)
    expect(s.seq).toBe(15)
  })

  test('tool cards upsert by call_id; a later redaction replaces the card', () => {
    const tool: GuestEvent = { kind: 'tool', call_id: 'c1', name: 'shell', title: 'ls', status: 'running', args: {}, result: null, files: [] }
    let s = run(welcome(), { t: 'event', seq: 11, ev: tool })
    s = reduce(s, { t: 'event', seq: 12, ev: { ...tool, status: 'ok', result: 'a b' } })
    expect(s.rows).toHaveLength(1)
    expect(s.rows[0]).toMatchObject({ kind: 'tool', status: 'ok' })
    s = reduce(s, { t: 'event', seq: 13, ev: { kind: 'redacted', call_id: 'c1', label: 'Secret shown to the owner' } })
    expect(s.rows).toEqual([expect.objectContaining({ kind: 'redacted', key: 't:c1' })])
  })

  test('approval wait becomes a decided card on approval_done', () => {
    let s = run(welcome(), { t: 'event', seq: 11, ev: { kind: 'approval_wait', call_id: 'c9', tool: 'shell' } })
    expect(s.rows[0]).toMatchObject({ kind: 'approval', state: 'waiting', tool: 'shell' })
    s = reduce(s, { t: 'event', seq: 12, ev: { kind: 'approval_done', call_id: 'c9', allowed: false } })
    expect(s.rows[0]).toMatchObject({ state: 'denied' })
  })

  test('a local send shows at once, follows sent acks, and yields to the echoed user row', () => {
    let s = run(welcome())
    s = reduce(s, { t: 'local_send', id: 'x1', text: 'hi there' })
    expect(s.rows.at(-1)).toMatchObject({ kind: 'pending', state: 'sending', text: 'hi there' })
    s = reduce(s, { t: 'sent', id: 'x1', state: 'queued', reason: null })
    expect(s.rows.at(-1)).toMatchObject({ kind: 'pending', state: 'queued' })
    s = reduce(s, { t: 'event', seq: 11, ev: user('u5', 'hi there', { kind: 'guest', guest: 'g_me', name: 'Ana' }) as never })
    expect(s.rows.map((r) => r.kind)).toEqual(['user'])
  })

  test('a rejected send stays visible with its reason', () => {
    let s = run(welcome(), { t: 'local_send', id: 'x1', text: 'hi' })
    s = reduce(s, { t: 'sent', id: 'x1', state: 'rejected', reason: 'busy' })
    expect(s.rows.at(-1)).toMatchObject({ kind: 'pending', state: 'rejected', reason: 'busy' })
  })

  test('history rows already present from live events are not duplicated', () => {
    let s = run(welcome(), { t: 'event', seq: 11, ev: user('u3', 'live', { kind: 'owner' }) as never })
    s = reduce(s, { t: 'history', entries: [user('u2', 'old', { kind: 'owner' }), user('u3', 'live', { kind: 'owner' })], before: null })
    expect(s.rows.map((r) => r.key)).toEqual(['u:u2', 'u:u3'])
  })

  test('presence, title and queue count update the header state', () => {
    const s = run(
      welcome(),
      { t: 'presence', count: 2, viewers: [{ guest: 'g_me', name: 'Ana', me: true }, { guest: 'g_2', name: 'Bo', me: false }] },
      { t: 'event', seq: 11, ev: { kind: 'title', title: 'Renamed' } },
      { t: 'event', seq: 12, ev: { kind: 'queue', count: 2 } },
    )
    expect(s.viewers).toHaveLength(2)
    expect(s.count).toBe(2)
    expect(s.title).toBe('Renamed')
    expect(s.queue).toBe(2)
  })
})
