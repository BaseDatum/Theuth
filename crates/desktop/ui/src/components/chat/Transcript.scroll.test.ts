import '../settings/test-dom'
import type { VirtualItem } from '@tanstack/react-virtual'
import { describe, expect, test } from 'vitest'
import { computePrependOverflow, mergeVisibleAndDeferred, nextStuckOnScroll, REPIN_GAP } from './Transcript'

const item = (index: number, key = `k${index}`): VirtualItem => ({
  key,
  index,
  start: index * 100,
  end: (index + 1) * 100,
  size: 100,
  lane: 0,
})

describe('Transcript scroll-pinning and anchor helpers', () => {
  test('nextStuckOnScroll: any upward user scroll immediately unsticks even within 80 px or REPIN_GAP', () => {
    // User at bottom (top=900), scrolls up 5 px (gap=5 <= 24 and <= 80): MUST immediately unstick!
    expect(nextStuckOnScroll(true, 900, 895, 5)).toBe(false)
    expect(nextStuckOnScroll(true, 900, 840, 60)).toBe(false)
  })

  test('nextStuckOnScroll: downward scroll re-pins ONLY when gap <= REPIN_GAP (24 px)', () => {
    expect(REPIN_GAP).toBe(24)
    expect(nextStuckOnScroll(false, 800, 870, 30)).toBe(false)
    expect(nextStuckOnScroll(false, 870, 876, 24)).toBe(true)
    expect(nextStuckOnScroll(false, 876, 900, 0)).toBe(true)
  })

  test('nextStuckOnScroll: unchanged scrollTop (content growth / viewport shrink) never flips stuck from true to false', () => {
    // Content grew by 300 px while pinned (gap is now 300, top did not change): stays pinned!
    expect(nextStuckOnScroll(true, 900, 900, 300)).toBe(true)
    // Unstuck and content grew with unchanged top: stays unstuck!
    expect(nextStuckOnScroll(false, 400, 400, 10)).toBe(false)
  })

  test('computePrependOverflow: returns positive remainder only when prepended height exceeds slack', () => {
    expect(computePrependOverflow(1200, 2000)).toBe(0)
    expect(computePrependOverflow(2000, 2000)).toBe(0)
    expect(computePrependOverflow(3400, 2000)).toBe(1400)
    expect(computePrependOverflow(500, 0)).toBe(500)
  })

  test('mergeVisibleAndDeferred: produces ONE sorted keyed array with no duplicates across urgent and deferred ranges', () => {
    const cache = Array.from({ length: 10 }, (_, i) => item(i))
    const indexOf = new Map(cache.map((it) => [String(it.key), it.index]))
    // Visible window [4..6], deferred lookahead includes overlapping index 5 plus lookahead 1, 2, 8, 9
    const merged = mergeVisibleAndDeferred(cache, 4, 6, ['k8', 'k2', 'k5', 'k1', 'k9'], indexOf, cache)
    expect(merged.map((it) => it.index)).toEqual([1, 2, 4, 5, 6, 8, 9])

    // When index 2 crosses into urgent [2..6], it stays in the exact same unified array at the exact same key order.
    const nextMerged = mergeVisibleAndDeferred(cache, 2, 6, ['k8', 'k1', 'k9'], indexOf, cache)
    expect(nextMerged.map((it) => it.index)).toEqual([1, 2, 3, 4, 5, 6, 8, 9])
  })
})
