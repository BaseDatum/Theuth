import { describe, expect, it } from 'vitest'
import { mkCard } from './fixtures/testing'
import { assignLod, culled, emptyLodState, naturalLod, stepCullBatch, type LodState } from './lod'
import type { Card } from './model'

const VIEW: [number, number, number, number] = [0, 0, 1000, 800]
const snap = { v: 1, at: 0, theme: 'light' as const }
const page = (id: string, x: number, extra: Partial<Card> = {}) => mkCard(id, x, 0, 300, 600, { kind: 'page', ...extra })

describe('LOD (§8.5)', () => {
  it('240 px on screen → live; below → snapshot when one exists, else chip; under 60 px → chip', () => {
    const c = mkCard('c', 0, 0, 300, 200, { kind: 'note' })
    expect(naturalLod(c, 0.8, VIEW)).toBe('live') // 240 px
    expect(naturalLod(c, 0.79, VIEW)).toBe('chip')
    expect(naturalLod({ ...c, snap }, 0.79, VIEW)).toBe('snapshot')
    expect(naturalLod({ ...c, snap }, 0.19, VIEW)).toBe('chip') // 57 px
    expect(naturalLod({ ...c, snap }, 0.2, VIEW)).toBe('snapshot') // 60 px
  })

  it('cheap kinds (sticky, excerpt, diagram, image) are live from 60 px: a sticky reads as text at zoom 1', () => {
    for (const kind of ['sticky', 'excerpt', 'diagram', 'image'] as const) {
      const c = mkCard('c', 0, 0, 220, 150, { kind })
      expect(naturalLod(c, 1, VIEW)).toBe('live')
      expect(naturalLod(c, 0.27, VIEW)).toBe('chip') // 59 px
    }
  })

  it('live only within 1.5× the view (0.25 margin each side); web is never live', () => {
    expect(naturalLod(mkCard('n', 1249, 0, 300, 200), 1, VIEW)).toBe('live')
    expect(naturalLod(mkCard('f', 1251, 0, 300, 200), 1, VIEW)).toBe('chip')
    expect(naturalLod(mkCard('l', -549, 0, 300, 200), 1, VIEW)).toBe('live')
    expect(naturalLod(mkCard('fl', -551, 0, 300, 200), 1, VIEW)).toBe('chip')
    expect(naturalLod(mkCard('w', 0, 0, 300, 200, { kind: 'web', snap }), 1, VIEW)).toBe('snapshot')
  })

  it('budget 4 (iPad) and 8 (desktop): biggest first, the rest fall back', () => {
    const cards = Array.from({ length: 10 }, (_, i) => page(`p${i}`, i * 50, { w: 300 + i, snap }))
    for (const budget of [4, 8]) {
      const { lod } = assignLod(cards, { zoom: 1, view: VIEW, budget, entered: null, now: 0, state: emptyLodState() })
      const live = cards.filter((c) => lod[c.id] === 'live').map((c) => c.id)
      expect(live).toHaveLength(budget)
      expect(live).toContain('p9')
      expect(cards.filter((c) => lod[c.id] === 'snapshot')).toHaveLength(10 - budget)
    }
    // Stickies, excerpts, and images are not budgeted.
    const cheap = Array.from({ length: 12 }, (_, i) => mkCard(`s${i}`, i * 10, 0, 300, 200))
    const { lod } = assignLod(cheap, { zoom: 1, view: VIEW, budget: 4, entered: null, now: 0, state: emptyLodState() })
    expect(Object.values(lod).every((l) => l === 'live')).toBe(true)
  })

  it('budgets note, diagram, diff, and session cards alongside pages and falls back over budget', () => {
    for (const kind of ['note', 'diagram', 'diff', 'session'] as const) {
      const cards = Array.from({ length: 7 }, (_, i) => mkCard(`${kind}-${i}`, i * 40, 0, 300 + i, 200, { kind, snap }))
      const { lod } = assignLod(cards, { zoom: 1, view: VIEW, budget: 4, entered: `${kind}-0`, now: 0, state: emptyLodState() })
      const live = cards.filter((c) => lod[c.id] === 'live').map((c) => c.id)
      expect(live).toHaveLength(4)
      expect(live).toContain(`${kind}-0`) // entered always wins a live slot
      expect(live).toContain(`${kind}-6`) // largest remaining
      expect(cards.filter((c) => lod[c.id] === 'snapshot')).toHaveLength(3)
    }
  })

  it('30 s demotion: a live page nobody entered goes to its snapshot; entering brings it back; pin keeps it', () => {
    const p = page('p', 0, { snap })
    const pinned = page('q', 400, { snap, pin: true })
    let state: LodState = emptyLodState()
    const at = (now: number, entered: string | null = null) => {
      const r = assignLod([p, pinned], { zoom: 1, view: VIEW, budget: 4, entered, now, state })
      state = r.state
      return r.lod
    }
    expect(at(0)).toEqual({ p: 'live', q: 'live' })
    expect(at(29_999).p).toBe('live')
    expect(at(30_000)).toEqual({ p: 'snapshot', q: 'live' })
    expect(at(31_000).p).toBe('snapshot') // stays demoted
    expect(at(32_000, 'p').p).toBe('live')
    expect(at(40_000).p).toBe('live') // entered at 32 s: 30 s from there
    expect(at(62_000).p).toBe('snapshot')
  })

  it('a page with no snapshot is not demoted to a chip', () => {
    const p = page('p', 0)
    const r = assignLod([p], { zoom: 1, view: VIEW, budget: 4, entered: null, now: 60_000, state: { since: { p: 0 }, demoted: {} } })
    expect(r.lod.p).toBe('live')
  })

  it('culled: shells non-live cards outside reach(view), but keeps live, in-reach, entered, selected, spot, anchored, and pending-fit cards', () => {
    const far = mkCard('far', 2000, 0, 300, 200, { kind: 'page', snap })
    const near = mkCard('near', 1100, 0, 300, 200, { kind: 'page', snap }) // off viewport (1000) but inside reach (1250)
    // Off-reach and not live → culled to lightweight shell.
    expect(culled(far, VIEW, { lod: 'snapshot' })).toBe(true)
    expect(culled(far, VIEW, { lod: 'chip' })).toBe(true)
    // Inside reach(view) (even if off the exact viewport edge) → never culled.
    expect(culled(near, VIEW, { lod: 'snapshot' })).toBe(false)
    expect(culled(near, VIEW, { lod: 'live' })).toBe(false)
    // Live cards → never culled even if far.
    expect(culled(far, VIEW, { lod: 'live' })).toBe(false)
    // Special states → never culled even if far & non-live.
    expect(culled(far, VIEW, { lod: 'chip', entered: true })).toBe(false)
    expect(culled(far, VIEW, { lod: 'chip', selected: true })).toBe(false)
    expect(culled(far, VIEW, { lod: 'chip', spot: true })).toBe(false)
    expect(culled(far, VIEW, { lod: 'chip', anchored: true })).toBe(false)
    expect(culled({ ...far, fit: true }, VIEW, { lod: 'chip' })).toBe(false)
    expect(culled({ ...far, placeholder: 'working' }, VIEW, { lod: 'chip' })).toBe(false)
    // Unmeasured viewport (0×0) → never culled.
    expect(culled(far, [0, 0, 0, 0], { lod: 'chip' })).toBe(false)
  })

  it('stepCullBatch splits large cull/uncull flips into bounded batches and prioritizes urgent/live cards first', () => {
    const prev: Record<string, true> = {}
    const target: Record<string, true> = {}
    const cards = Array.from({ length: 120 }, (_, i) => mkCard(`c${i}`, i * 100, 0, 200, 150))
    for (const c of cards) prev[c.id] = true // all 120 were culled; target un-culls all 120
    const urgent = new Set(['c119'])

    const s1 = stepCullBatch(prev, target, cards, VIEW, urgent, 40)
    expect(s1.done).toBe(false)
    // Urgent card unculls on the very first batch even though it's farthest from center
    expect(s1.next.c119).toBeUndefined()
    // Closest card unculls on the first batch
    expect(s1.next.c5).toBeUndefined()
    // Still bounded: at least 70 cards remain culled after 1 step of 40
    expect(Object.keys(s1.next).length).toBeGreaterThanOrEqual(70)

    let cur = s1.next
    let steps = 1
    while (steps < 10) {
      const next = stepCullBatch(cur, target, cards, VIEW, urgent, 40)
      cur = next.next
      steps++
      if (next.done) break
    }
    expect(cur).toEqual(target)
    expect(steps).toBeLessThanOrEqual(4)
  })
})
