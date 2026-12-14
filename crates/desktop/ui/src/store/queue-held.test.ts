// A `hold_queue` Stop keeps queued inputs out of the drain: `QueueHeld` flags them, a release / discard / withdraw clears
// the flag or the chip, a later turn leaves them held (engine: "leaving the held ones held"), a reload keeps the flag.
import { expect, test } from 'vitest'
import { FRESH } from '@/components/chat/slash'
import { apply, empty, type Ctx } from './reduce'
import { useSessions } from './sessions'

const S = 'held-session'
const ctx = (): Ctx => ({ sent: new Set(), now: 0 })
const queue = (...ids: string[]) =>
  ids.reduce(
    (s, id) => apply(s, { type: 'InputQueued', session: S, id, text: `msg ${id}`, defer: false }, ctx()),
    empty(S),
  )
const held = (s: { queued: { id: string; held?: boolean }[] }) => s.queued.filter((q) => q.held).map((q) => q.id)

test('QueueHeld flags exactly the named inputs; others stay plain', () => {
  const s = apply(queue('a', 'b', 'c'), { type: 'QueueHeld', session: S, ids: ['a', 'c'] }, ctx())
  expect(held(s)).toEqual(['a', 'c'])
  expect(s.queued.map((q) => q.id)).toEqual(['a', 'b', 'c'])
})

test('QueueReleased clears the flag and keeps the chip until InputInjected moves it', () => {
  const heldAll = apply(queue('a', 'b'), { type: 'QueueHeld', session: S, ids: ['a', 'b'] }, ctx())
  const s = apply(heldAll, { type: 'QueueReleased', session: S, ids: ['a'] }, ctx())
  expect(held(s)).toEqual(['b'])
  expect(s.queued.map((q) => q.id)).toEqual(['a', 'b'])
})

test('a partial QueueReleased un-holds only the named ids; the rest stay held, in order', () => {
  const heldAll = apply(queue('a', 'b', 'c', 'd'), { type: 'QueueHeld', session: S, ids: ['a', 'b', 'c'] }, ctx())
  const s = apply(heldAll, { type: 'QueueReleased', session: S, ids: ['c', 'a'] }, ctx())
  expect(held(s)).toEqual(['b'])
  expect(s.queued.map((q) => q.id)).toEqual(['a', 'b', 'c', 'd'])
})

test('a discard (InputWithdrawn) and a withdraw drop a held chip', () => {
  const s = apply(queue('a', 'b'), { type: 'QueueHeld', session: S, ids: ['a', 'b'] }, ctx())
  const after = apply(s, { type: 'InputWithdrawn', session: S, id: 'a' }, ctx())
  expect(after.queued.map((q) => q.id)).toEqual(['b'])
  expect(held(after)).toEqual(['b'])
})

test('a turn that starts meanwhile (a new input) leaves held inputs held; releasing then injecting one removes it', () => {
  let s = apply(queue('a'), { type: 'QueueHeld', session: S, ids: ['a'] }, ctx())
  s = apply(s, { type: 'TurnStarted', session: S, turn: 'T2', text: 'a fresh message', model: 'm', turn_seq: 4 }, ctx())
  expect(held(s)).toEqual(['a'])
  s = apply(s, { type: 'QueueReleased', session: S, ids: ['a'] }, ctx())
  s = apply(s, { type: 'InputInjected', session: S, id: 'a', turn: 'T3' }, ctx())
  expect(s.queued).toEqual([])
})

test('an event for ids not queued changes nothing (same slice back)', () => {
  const s = queue('a')
  expect(apply(s, { type: 'QueueHeld', session: S, ids: ['zzz'] }, ctx())).toBe(s)
  expect(apply(s, { type: 'QueueReleased', session: S, ids: ['a'] }, ctx())).toBe(s)
})

test('the loaded queue snapshot carries held, and a reload keeps the flag', () => {
  const st = useSessions.getState()
  st.loadHistory(S, { ...FRESH, queued: [{ id: 'q1', text: 'one', held: true }, { id: 'q2', text: 'two' }] }, 'replace')
  expect(held(useSessions.getState().sessions[S]!)).toEqual(['q1'])
  st.applyEvents([{ type: 'QueueReleased', session: S, ids: ['q1'] }])
  expect(held(useSessions.getState().sessions[S]!)).toEqual([])
})
