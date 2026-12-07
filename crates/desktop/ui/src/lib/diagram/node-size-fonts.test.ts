import { expect, test, vi } from 'vitest'
import { boxText, nodeSize, PAD_X, subExtra, tagExtra, textWidth } from './elk'

// A canvas whose mono face is twice as wide as the app face, so a sub measured in the wrong family is visibly wrong.
const ctx = {
  font: '',
  measureText(text: string) {
    const px = Number.parseFloat(this.font)
    return { width: text.length * px * (this.font.includes('monospace') ? 0.6 : 0.3) }
  },
}
vi.stubGlobal('document', { createElement: () => ({ getContext: () => ctx }), documentElement: {} })
vi.stubGlobal('getComputedStyle', () => ({ getPropertyValue: () => '' }))

test('textWidth measures mono text in the monospace family and the rest in the app font', () => {
  expect(textWidth('abcdefghij', 10, true)).toBeCloseTo(60)
  expect(textWidth('abcdefghij', 10)).toBeCloseTo(30)
})

test('a sub is measured in mono, not in the app font', () => {
  const size = nodeSize('Tasks', [subExtra('abcdefghijkl')])
  expect(size.w).toBeGreaterThanOrEqual(12 * 11 * 0.6 + 2 * PAD_X)
  // Measured in the app face it would have needed half of that.
  expect(size.w).toBeGreaterThan(12 * 11 * 0.3 + 2 * PAD_X + 20)
})

test('a tag is measured in mono as well, with its chip padding', () => {
  const size = nodeSize('Tasks', [tagExtra('abcdefghijkl')])
  expect(size.w).toBeGreaterThanOrEqual(12 * 10 * 0.6 + 8 + 2 * PAD_X)
})

test('wrapping uses the mono measure: it takes more lines than the same text would in the app face', () => {
  const sub = 'alpha beta gamma delta epsilon zeta eta theta iota kappa'
  const lines = boxText('Tasks', [subExtra(sub)]).extras[0]!.lines
  const cap = textWidth('0'.repeat(24))
  for (const l of lines) expect(textWidth(l, 11, true)).toBeLessThanOrEqual(cap)
  expect(lines.length).toBeGreaterThan(Math.ceil(textWidth(sub, 11) / cap))
})
