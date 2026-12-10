import '../settings/test-dom'
process.env.TZ = 'UTC'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { ResumeState } from '@/rpc/bindings/method.agent.output'
import { active } from '@/store/engine-scope'
import { resumeFromLoaded } from '@/store/reduce'
import { dispatch } from '@/store/sessions'
import { COUNTDOWN_TICK_MS, ResumeBanner } from './ResumeBanner'

// 1068: the parked-on-a-usage-limit line, through the real store and reducer: `TurnSuspended{usage_limit, resume_at}` in,
// the banner's text out. Only the kill switch, the mesh and the RPC client are stubbed.
const pause = vi.hoisted(() => ({ available: true, paused: false, unknown: false }))
vi.mock('@/store/pause-all', async (original) => ({ ...(await original<object>()), usePauseAll: () => pause }))
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: undefined }) }))
vi.mock('@/components/hud/queries', () => ({ useAttentionActions: () => ({ resume: { isPending: false, mutate: vi.fn() } }) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({}) }))

const S = 'sess'
const T = 'turn'
const NOW = new Date('2026-12-09T08:00:00Z')
const AT = '2026-12-09T09:15:00Z'
const hhmm = (iso: string) => new Date(iso).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
const usage = { prompt: 1, completion: 1, cached: 0 }

const send = (e: object) => act(() => dispatch([{ key: 'agent.events@1', event: { session: S, turn: T, ...e } }] as never))
const park = (extra: object = { resume_at: AT }) => send({ type: 'TurnSuspended', reason: 'usage_limit', ...extra })

let root: Root
let host: HTMLElement
const line = () => host.querySelector('[role=status]')?.textContent ?? null
const mount = async () => {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root.render(h(ResumeBanner, { session: S })))
}

beforeEach(() => {
  vi.useFakeTimers()
  vi.setSystemTime(NOW)
  Object.assign(pause, { available: true, paused: false, unknown: false })
  active().sessions.setState({ sessions: {} })
})
afterEach(async () => {
  await act(async () => root?.unmount())
  host?.remove()
  vi.useRealTimers()
})

test('parked on a usage limit: "Paused · resumes HH:MM" with the muted countdown', async () => {
  await park()
  await mount()
  expect(hhmm(AT)).toMatch(/\b09:15\b/)
  expect(line()).toBe(`Paused · resumes ${hhmm(AT)} · in 1 h 15 min`)
  expect(host.querySelector('[role=status] span')?.className).toContain('text-fg-tertiary')
})

test('a resume_at on another day names the weekday', async () => {
  await park({ resume_at: '2026-12-10T09:15:00Z' })
  await mount()
  expect(line()).toMatch(/^Paused · resumes Thu .*09:15/)
})

test('not parked: no banner at all; another suspend reason keeps its text', async () => {
  await mount()
  expect(host.querySelector('[role=status]')).toBeNull()
  expect(host.innerHTML).toBe('')
  await send({ type: 'TurnSuspended', reason: 'shutdown' })
  expect(line()).toMatch(/^Paused for an update at /)
  expect(line()).toMatch(/resumes after the restart$/)
  await send({ type: 'TurnSuspended', reason: 'ios_background', resume_at: AT })
  expect(line()).toMatch(/^Paused for an update at /)
})

test('hidden once the turn resumes', async () => {
  await park()
  await mount()
  expect(line()).toContain('Paused · resumes')
  await send({ type: 'TurnResumed', kind: 'suspended', cause: 'usage_limit', interrupted_at: AT, from: null })
  expect(host.querySelector('[role=status]')).toBeNull()
  expect(host.innerHTML).toBe('')
})

test('hidden when the session is stopped (TurnFinished cancelled) and when the owner starts a new turn', async () => {
  await park()
  await mount()
  await send({ type: 'TurnFinished', stop_reason: 'cancelled', usage, context: 0 })
  expect(host.innerHTML).toBe('')
  await park()
  expect(line()).toContain('Paused · resumes')
  await send({ type: 'TurnStarted', turn: 'next', text: 'go', model: 'm', turn_seq: 2 })
  expect(host.innerHTML).toBe('')
})

test('hidden while the kill switch is engaged; back when it is released; unknown does not hide', async () => {
  await park()
  pause.paused = true
  await mount()
  expect(host.innerHTML).toBe('')
  pause.unknown = true
  await act(async () => root.render(h(ResumeBanner, { session: S })))
  expect(line()).toContain('Paused · resumes')
  Object.assign(pause, { unknown: false, paused: false })
  await act(async () => root.render(h(ResumeBanner, { session: S })))
  expect(line()).toContain('Paused · resumes')
})

test('the countdown ticks every 30 s, reads resuming… at the reset, never negative, and its interval dies on unmount', async () => {
  await park({ resume_at: '2026-12-09T08:12:00Z' })
  await mount()
  expect(line()).toBe(`Paused · resumes ${hhmm('2026-12-09T08:12:00Z')} · in 12 min`)
  await act(async () => vi.advanceTimersByTime(COUNTDOWN_TICK_MS * 2 * 5))
  expect(line()).toMatch(/· in 7 min$/)
  await act(async () => vi.advanceTimersByTime(COUNTDOWN_TICK_MS * 2 * 7))
  expect(line()).toMatch(/· resuming…$/)
  await act(async () => vi.advanceTimersByTime(10 * 60_000))
  expect(line()).toMatch(/· resuming…$/)
  expect(vi.getTimerCount()).toBe(1)
  await act(async () => root.unmount())
  expect(vi.getTimerCount()).toBe(0)
  root = createRoot(host)
})

test('the countdown timer is stopped while the page is hidden and restarts when visible', async () => {
  await park({ resume_at: '2026-12-09T08:12:00Z' })
  await mount()
  expect(vi.getTimerCount()).toBe(1)
  const vis = vi.spyOn(document, 'visibilityState', 'get')
  vis.mockReturnValue('hidden')
  await act(async () => void document.dispatchEvent(new Event('visibilitychange')))
  expect(vi.getTimerCount()).toBe(0)
  vi.setSystemTime(new Date('2026-12-09T08:06:00Z'))
  vis.mockReturnValue('visible')
  await act(async () => void document.dispatchEvent(new Event('visibilitychange')))
  expect(vi.getTimerCount()).toBe(1)
  expect(line()).toMatch(/· in 6 min$/)
  vis.mockRestore()
})

test('no resume_at: waits for the reset, no time and no countdown', async () => {
  await park({ resume_at: null })
  await mount()
  expect(line()).toBe('Paused · waiting for the usage limit to reset')
  expect(vi.getTimerCount()).toBe(0)
  await act(async () => root.unmount())
  root = createRoot(host)
  await park({})
  await act(async () => root.render(h(ResumeBanner, { session: S })))
  expect(line()).toBe('Paused · waiting for the usage limit to reset')
})

test('a replica keeps "Paused on <owner> — resumes there"', async () => {
  // The view of who runs the session rides the banner (`whose`): a relayed park on a followed owner stays a replica's.
  await send({ type: 'TurnSuspended', reason: 'shutdown' })
  await send({ type: 'SessionOwnerChanged', owner: 'a', here: false, moved_from: null })
  await park()
  await mount()
  expect(line()).toBe('Paused on a — resumes there')
  expect(host.querySelector('[role=status] span')).toBeNull()
  expect(vi.getTimerCount()).toBe(0)
})

test('a reload (Loaded.resume) carries the park: its resume_at feeds the line; a closed turn ends it', async () => {
  const row = { turn: T, kind: 'suspended', cause: 'usage_limit', resume_at: AT, interrupted_at: '2026-12-09T07:59:00Z', resumed: false, here: true, owner: null, report: null } satisfies ResumeState
  const banner = resumeFromLoaded(undefined, row)
  expect(banner).toMatchObject({ cause: 'usage_limit', resumeAt: Date.parse(AT), resumed: false })
  // Same turn, a banner from the live event that lacked the time: the row fills it in.
  expect(resumeFromLoaded({ turn: T, kind: 'suspended', at: 0, resumed: false, here: true, cause: 'usage_limit' }, row)?.resumeAt).toBe(Date.parse(AT))
  // No row any more (stopped or ran): the parked line is over.
  expect(resumeFromLoaded(banner, undefined)).toMatchObject({ resumed: true })
})
