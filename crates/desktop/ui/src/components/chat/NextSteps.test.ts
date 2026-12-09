import { readFileSync } from 'node:fs'
import { isValidElement, type ReactElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import type { Usage } from '@/rpc/bindings/event.agent_2eevents.output'
import type { AgentEvent as ReceiverAgentEvent } from '@/rpc/bindings/event.agent_2eevents.receiver'
import { receiveTopic } from '@/rpc/bindings/receive'
import { apply as applyWire, empty, type Ctx } from '@/store/reduce'
import type { SessionSlice } from '@/store/sessions'
import { useSessions } from '@/store/sessions'
import type { UiEvent as WireEvent } from '@/store/ui-events'
import { NextSteps, type NextStepsGate, nextSteps, useNextPick } from './NextSteps'

const S = 'sess'
const T = 'turn'
const usage: Usage = { prompt: 10, completion: 5, cached: 0 }
const ctx = (): Ctx => ({ sent: new Set(), now: 0 })
const apply = (s: SessionSlice, e: ReceiverAgentEvent) => applyWire(s, receiveTopic('agent.events@1', e) as WireEvent, ctx())
const ITEMS = ['Add a test for the empty case', 'Show me the diff']

const started = (s: SessionSlice) => apply(s, { type: 'TurnStarted', session: S, turn: T, text: 'hi', model: 'm', turn_seq: 1 })
const finished = (s: SessionSlice) => apply(s, { type: 'TurnFinished', session: S, turn: T, stop_reason: 'stop', usage, context: 1 })
const suggested = (s: SessionSlice, items = ITEMS) => apply(s, { type: 'Suggestions', session: S, turn: T, items })

test('Suggestions after a turn land on the slice without a transcript row; the next turn clears them', () => {
  const done = finished(started(empty(S)))
  const s = suggested(done)
  expect(s.suggestions).toEqual(ITEMS)
  expect(s.entries).toBe(done.entries)
  expect(s.live).toBe(done.live)
  expect(started(s).suggestions).toBeUndefined()
})

test('Suggestions that arrive while a turn runs are stale and dropped; an empty list changes nothing', () => {
  const running = started(empty(S))
  expect(suggested(running)).toBe(running)
  const idle = finished(running)
  expect(suggested(idle, [])).toBe(idle)
})

test('TurnResumed (a turn running again after a restart) clears them too', () => {
  const s = suggested(finished(started(empty(S))))
  const resumed = apply(s, {
    type: 'TurnResumed',
    session: S,
    turn: T,
    kind: 'interrupted',
    interrupted_at: new Date(0).toISOString(),
    resumed_at: new Date(0).toISOString(),
    partial_dropped: false,
  } as ReceiverAgentEvent)
  expect(resumed.suggestions).toBeUndefined()
})

const gate = (g: Partial<NextStepsGate>): NextStepsGate => ({ suggestions: ITEMS, running: false, ...g })

test('the block shows for an idle root chat and hides while a turn runs, on watch-only, advisor and child chats', () => {
  expect(nextSteps(gate({}))).toEqual(ITEMS)
  expect(nextSteps(gate({ kind: 'ask' }))).toEqual(ITEMS)
  expect(nextSteps(gate({ running: true }))).toBeNull()
  expect(nextSteps(gate({ watching: true }))).toBeNull()
  expect(nextSteps(gate({ kind: 'observed' }))).toBeNull()
  expect(nextSteps(gate({ kind: 'advisor' }))).toBeNull()
  expect(nextSteps(gate({ parent: 'p' }))).toBeNull()
  expect(nextSteps(gate({ suggestions: [] }))).toBeNull()
  expect(nextSteps(gate({ suggestions: undefined }))).toBeNull()
})

test('typing, a held paste or a parked skill keeps them: the gate has no draft input, and the slice keeps them', () => {
  // Composer state never reaches the gate; only a send (dismissSuggestions) or a turn start drops them.
  expect(Object.keys(gate({}))).toEqual(['suggestions', 'running'])
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  expect(src).not.toMatch(/drafting:/)
  const s = suggested(finished(started(empty(S))))
  const queued = apply(s, { type: 'InputQueued', session: S, id: 'q', text: 'later', defer: true })
  expect(queued.suggestions).toEqual(ITEMS)
})

/** Every element of a rendered function-component tree, depth first (no DOM in these tests). */
function elements(node: ReactNode): ReactElement<Record<string, unknown>>[] {
  if (Array.isArray(node)) return node.flatMap(elements)
  if (!isValidElement<Record<string, unknown>>(node)) return []
  return [node, ...elements(node.props.children as ReactNode)]
}

test('the block: a faint "Next:" label and one plain text row per suggestion, full text as the tooltip', () => {
  const html = renderToStaticMarkup(NextSteps({ items: ITEMS, onPick: () => {}, hint: true }))
  expect(html).toContain('>Next:<')
  expect(html).not.toContain('What&#x27;s next?')
  for (const item of ITEMS) expect(html).toContain(`title="${item}"`)
  expect(html.match(/<button/g)).toHaveLength(2)
  // No filled bubble: no border, no resting background; hover/focus tints and the text truncates on one line.
  expect(html).not.toMatch(/class="[^"]*\bborder\b/)
  expect(html).not.toMatch(/class="[^"]*(?<!:)bg-layer-2/)
  expect(html).toContain('hover:bg-foreground/6')
  expect(html).toContain('focus-visible:bg-foreground/6')
  expect(html).toContain('truncate')
  expect(html.match(/↵ send/g)).toHaveLength(2)
  expect(html).toContain('opacity-0')
})

test('the ↵ send hint is never rendered on touch', () => {
  const html = renderToStaticMarkup(NextSteps({ items: ITEMS, onPick: () => {}, hint: false }))
  expect(html).not.toContain('↵ send')
})

test('on touch the rows are roomier: 40 px tall, 14 px text, 4 px apart; desktop stays compact', () => {
  const roomy = renderToStaticMarkup(NextSteps({ items: ITEMS, onPick: () => {}, roomy: true }))
  expect(roomy).toContain('min-h-10 py-2 text-[14px]')
  expect(roomy).toContain('flex flex-col gap-1')
  const compact = renderToStaticMarkup(NextSteps({ items: ITEMS, onPick: () => {}, roomy: false }))
  expect(compact).toContain('py-[5px] text-[13px]')
  expect(compact).not.toContain('min-h-10')
})

test('clicking a chip hands its exact text to the pick handler', () => {
  const onPick = vi.fn()
  const buttons = elements(NextSteps({ items: ITEMS, onPick })).filter((e) => e.type === 'button')
  ;(buttons[1]?.props.onClick as () => void)()
  expect(onPick).toHaveBeenCalledWith('Show me the diff')
})

test('a pick is handed to the session composer once', () => {
  useNextPick.getState().pick(S, 'Show me the diff')
  expect(useNextPick.getState().take(S)).toBe('Show me the diff')
  expect(useNextPick.getState().take(S)).toBeUndefined()
})

test('the composer sends a pick at once through its own submit, and any send drops the suggestions', () => {
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  const effect = src.slice(src.indexOf('const item = useNextPick.getState().take(session)'), src.indexOf('const item = useNextPick.getState().take(session)') + 200)
  expect(effect).toContain('void submit(undefined, false, item)')
  expect(src).toContain('const line = spoken ?? typed ?? text.trim()')
  // Every submit (typed, spoken or a pick) dismisses before it sends.
  const submitStart = src.indexOf('  const submit = async')
  const submitEnd = src.indexOf('\n  }\n', submitStart)
  expect(submitStart).toBeGreaterThan(-1)
  expect(submitEnd).toBeGreaterThan(submitStart)
  const submit = src.slice(submitStart, submitEnd)
  expect(submit).toContain('dismissSuggestions(session)')
})

test('the suggestions are the transcript\'s last scrolling item, not a block pinned above the composer', () => {
  const route = readFileSync(new URL('./LiveSession.tsx', import.meta.url), 'utf8')
  expect(route).not.toContain('NextSteps')
  expect(route).toMatch(/<Transcript\s+key=\{`t:\$\{session\}`\}\s+session=\{session\}\s+next=\{!watching\}/)
  expect(route.indexOf('<Transcript')).toBeLessThan(route.indexOf('<BackgroundArea'))
  const t = readFileSync(new URL('./Transcript.tsx', import.meta.url), 'utf8')
  const body = t.slice(t.indexOf('export function Transcript('))
  // Inside the scroller (`ref={ref}`), after the virtual column (`ref={column}`) that holds every message, before the
  // scroller closes (the Ruler and the scroll-to-bottom button are its siblings, outside).
  const scroller = body.indexOf('<div ref={ref} onScroll={onScroll}')
  const slot = body.indexOf('<NextSteps items={suggestions}')
  expect(scroller).toBeGreaterThan(-1)
  expect(body.indexOf('ref={column}')).toBeGreaterThan(scroller)
  expect(slot).toBeGreaterThan(body.indexOf('</MeasuredContext>'))
  expect(slot).toBeLessThan(body.indexOf('<Ruler'))
  // Read by the Transcript itself, so their arrival re-renders it and the pin effect (`followContent`) sees the growth.
  expect(body).toContain('const suggestions = useNextSteps(session, !suggest)')
  expect(body).toContain('height.current = followContent(el, stuck.current, height.current)')
  // Only the chat view opts in: talk and the compact panels never show them.
  for (const f of ['../../routes/talk.$session.tsx', '../notes/NoteChat.tsx']) expect(readFileSync(new URL(f, import.meta.url), 'utf8')).not.toContain('next=')
})

test('dismissSuggestions drops the chips of that session only', () => {
  const a = { ...empty('a'), suggestions: ITEMS }
  const b = { ...empty('b'), suggestions: ITEMS }
  useSessions.setState({ sessions: { a, b } })
  useSessions.getState().dismissSuggestions('a')
  expect(useSessions.getState().sessions.a?.suggestions).toBeUndefined()
  expect(useSessions.getState().sessions.b?.suggestions).toEqual(ITEMS)
})
