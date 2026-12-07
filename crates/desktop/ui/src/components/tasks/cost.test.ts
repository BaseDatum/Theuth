import { describe, expect, test } from 'vitest'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { THREE_SESSIONS, THREE_SESSION_COST } from './cost.fixtures'
import { costChipText, costLine, costTitle, flagBadgeText, flagText, fmtTokens, fmtTokensExact, taskCost, taskCostFlag } from './cost'

const bare = { id: 'x' } as Task

describe('fmtTokens', () => {
  test('plain below 1000, k with one decimal under 100k, whole k to 999k, M above', () => {
    expect([0, 7, 999].map(fmtTokens)).toEqual(['0', '7', '999'])
    expect([1000, 1234, 12_345, 99_949].map(fmtTokens)).toEqual(['1k', '1.2k', '12.3k', '99.9k'])
    expect([100_000, 182_431, 999_400].map(fmtTokens)).toEqual(['100k', '182k', '999k'])
    expect([1_000_000, 3_400_000, 12_600_000].map(fmtTokens)).toEqual(['1M', '3.4M', '12.6M'])
  })
  test('a value that rounds up to 1000k reads 1M, never 1000k', () => {
    expect(fmtTokens(999_960)).toBe('1M')
  })
  test('the tooltip total is exact, grouped', () => {
    expect(fmtTokensExact(182_431)).toBe('182,431')
    expect(fmtTokensExact(12)).toBe('12')
  })
})

describe('costLine / costChipText', () => {
  test('the three-session rollup sums the sessions and reads in one line', () => {
    const sum = THREE_SESSIONS.reduce((a, s) => ({ calls: a.calls + s.calls, tokens: a.tokens + s.input_tokens + s.output_tokens }), { calls: 0, tokens: 0 })
    expect(sum).toEqual({ calls: 17, tokens: 182_000 })
    expect(costLine(THREE_SESSION_COST)).toBe('17 calls · 182k tokens · 2 children')
    expect(costChipText(THREE_SESSION_COST)).toBe('182k tok · 17 calls · 2 children')
  })
  test('singular and plural, and zero children are left out', () => {
    expect(costLine({ calls: 1, input_tokens: 1, output_tokens: 0, children: 1, sessions: 1 })).toBe('1 call · 1 token · 1 child')
    expect(costLine({ calls: 14, input_tokens: 100_000, output_tokens: 82_000, children: 0, sessions: 1 })).toBe('14 calls · 182k tokens')
    expect(costChipText({ calls: 1, input_tokens: 400, output_tokens: 0, children: 0, sessions: 1 })).toBe('400 tok · 1 call')
    expect(costChipText({ calls: 17, input_tokens: 150_000, output_tokens: 32_000, children: 0, sessions: 1 })).toBe('182k tok · 17 calls')
    expect(costChipText({ calls: 17, input_tokens: 150_000, output_tokens: 32_000, children: 1, sessions: 1 })).toBe('182k tok · 17 calls · 1 child')
  })
  test('null renders nothing', () => {
    expect(costLine(null)).toBeNull()
    expect(costChipText(null)).toBeNull()
    expect(costTitle(null)).toBeNull()
  })
  test('the chip needs at least one call', () => {
    expect(costChipText({ calls: 0, input_tokens: 5, output_tokens: 5, children: 0, sessions: 1 })).toBeNull()
  })
  test('the tooltip adds the exact token split to the line', () => {
    expect(costTitle(THREE_SESSION_COST)).toBe('17 calls · 182k tokens · 2 children (182,000 tokens: 150,000 in, 32,000 out)')
  })
})

describe('flagText', () => {
  test('names the basis it compared and the median, ratio to one decimal', () => {
    expect(flagText({ ratio: 7.2, median: 75_000, basis: 'tokens' })).toBe("7.2x the median token use of this owner's done tasks (median 75k tokens)")
    expect(flagText({ ratio: 5.25, median: 5, basis: 'calls' })).toBe("5.3x the median model calls of this owner's done tasks (median 5 calls)")
    expect(flagText({ ratio: 6, median: 1, basis: 'calls' })).toBe("6.0x the median model calls of this owner's done tasks (median 1 call)")
  })
  test('the badge is the short form', () => {
    expect(flagBadgeText({ ratio: 7.2, median: 75_000, basis: 'tokens' })).toBe('Costly 7.2x')
  })
})

describe('accessors', () => {
  test('read the optional wire fields; absent or null is null', () => {
    expect(taskCost(bare)).toBeNull()
    expect(taskCostFlag(bare)).toBeNull()
    expect(taskCost({ ...bare, cost: null, cost_flag: null } as Task)).toBeNull()
    expect(taskCost({ ...bare, cost: THREE_SESSION_COST } as Task)).toEqual(THREE_SESSION_COST)
    expect(taskCostFlag({ ...bare, cost_flag: { ratio: 5.2, median: 9, basis: 'calls' } } as Task)).toEqual({ ratio: 5.2, median: 9, basis: 'calls' })
  })
  test('a malformed payload is treated as unknown, never rendered', () => {
    expect(taskCost({ ...bare, cost: 'lots' } as unknown as Task)).toBeNull()
    expect(taskCost({ ...bare, cost: { calls: 'x' } } as unknown as Task)).toBeNull()
    expect(taskCostFlag({ ...bare, cost_flag: { ratio: Number.NaN, median: 1, basis: 'tokens' } } as Task)).toBeNull()
    expect(taskCostFlag({ ...bare, cost_flag: { ratio: 5.2, median: 1, basis: 7 } } as unknown as Task)).toBeNull()
  })
  test('a flag with an unknown basis is kept and reads neutrally, never hidden', () => {
    const f = taskCostFlag({ ...bare, cost_flag: { ratio: 5.2, median: 1, basis: 'dollars' } } as unknown as Task)
    expect(f).toEqual({ ratio: 5.2, median: 1, basis: 'dollars' })
    expect(flagText(f!)).toBe("5.2x the median model use of this owner's done tasks (median 1)")
  })
})
