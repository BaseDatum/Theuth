import { expect, test } from 'vitest'
import { boxText, LINE_PX, nodeSize, PAD_X, PAD_Y, subExtra, tagExtra, textWidth, WRAP } from './elk'

// No DOM here: `textWidth` is 0.6 em per character, so a 13 px label char is 7.8 px and an 11 px mono char 6.6 px.
const CAP = textWidth('0'.repeat(WRAP))
const mono = (s: string, px: number) => textWidth(s, px, true)
const SENTENCE = 'the quick brown fox jumps over the lazy dog and keeps running through the field '

test('a sub wider than its label widens the node to the sub plus padding', () => {
  const sub = 'software + non-software'
  const size = nodeSize('Programs', [subExtra(sub)])
  expect(size.w).toBeGreaterThanOrEqual(mono(sub, 11) + 2 * PAD_X)
  expect(size.w).toBeGreaterThan(nodeSize('Programs').w)
})

test('every wrapped extra line fits inside the box minus padding', () => {
  for (const sub of ['4 tasks, in flight', 'format, approve drafts', 'Graphs view, stage lit', SENTENCE.repeat(2)]) {
    const t = boxText('Tasks', [subExtra(sub), tagExtra('stage')])
    for (const l of t.extras[0]!.lines) expect(mono(l, 11) + 2 * PAD_X).toBeLessThanOrEqual(t.size.w)
    for (const l of t.extras[1]!.lines) expect(mono(l, 10) + 8 + 2 * PAD_X).toBeLessThanOrEqual(t.size.w)
  }
})

test('a very long sub wraps at the label cap, adds one LINE_PX per wrapped line and never widens the node past it', () => {
  const base = nodeSize('Tasks')
  const t = boxText('Tasks', [subExtra(SENTENCE)])
  const lines = t.extras[0]!.lines
  expect(lines.length).toBeGreaterThanOrEqual(2)
  expect(t.size.h).toBe(Math.ceil((1 + lines.length) * LINE_PX + 2 * PAD_Y))
  expect(t.size.h - base.h).toBe(lines.length * LINE_PX)
  expect(t.size.w).toBeLessThanOrEqual(Math.ceil(CAP) + 2 * PAD_X)
  expect(t.extras[0]!.shortened).toBe(false)
})

test('an unbreakable word wider than the cap is broken by character, so the node stays within the cap', () => {
  const t = boxText('Tasks', [subExtra('x'.repeat(80))])
  expect(t.size.w).toBeLessThanOrEqual(Math.ceil(CAP) + 2 * PAD_X)
  expect(t.extras[0]!.lines.join('').replace('…', '').length).toBeLessThanOrEqual(80)
})

test('more lines than maxLines end in an ellipsis and are flagged for a tooltip', () => {
  const t = boxText('Tasks', [subExtra(SENTENCE.repeat(6))])
  const lines = t.extras[0]!.lines
  expect(lines).toHaveLength(3)
  expect(lines[2]!.endsWith('…')).toBe(true)
  expect(t.extras[0]!.shortened).toBe(true)
  expect(mono(lines[2]!, 11)).toBeLessThanOrEqual(CAP)
})

test('a tag is one chip row: measured with its padding in 10 px mono, cut with an ellipsis past the cap', () => {
  const short = boxText('Tasks', [tagExtra('SQL')])
  expect(short.extras[0]!.lines).toEqual(['SQL'])
  expect(short.size.h).toBe(Math.ceil(2 * LINE_PX + 2 * PAD_Y))
  const tag = 'A VERY LONG TAG THAT KEEPS GOING AND GOING '.repeat(3)
  const long = boxText('Tasks', [tagExtra(tag)])
  expect(long.extras[0]!.lines).toHaveLength(1)
  expect(long.extras[0]!.lines[0]!.endsWith('…')).toBe(true)
  expect(long.extras[0]!.shortened).toBe(true)
  expect(long.size.w).toBeLessThanOrEqual(Math.ceil(CAP) + 2 * PAD_X)
  const wide = nodeSize('Tasks', [tagExtra('x'.repeat(20))])
  expect(wide.w).toBeGreaterThanOrEqual(mono('x'.repeat(20), 10) + 8 + 2 * PAD_X)
})

test('innerW is the renderer\'s last resort: a line wider than the drawn box is clipped with an ellipsis', () => {
  const t = boxText('A', [subExtra('x'.repeat(30))], { innerW: 100 })
  const line = t.extras[0]!.lines[0]!
  expect(line.endsWith('…')).toBe(true)
  expect(mono(line, 11)).toBeLessThanOrEqual(100)
  expect(t.extras[0]!.shortened).toBe(true)
  const fits = boxText('A', [subExtra('x'.repeat(10))], { innerW: 100 })
  expect(fits.extras[0]!.shortened).toBe(false)
})

test('a node without extras, or with blank ones, sizes by its label alone', () => {
  expect(nodeSize('Tasks', [subExtra(''), tagExtra(undefined)])).toEqual(nodeSize('Tasks'))
  expect(nodeSize('ƒ f')).toEqual({ w: 64, h: 33 })
})

test('a diamond is wide enough for every row at its height: row width + 8 <= the diamond width there', () => {
  const sub = 'software + non-software'
  for (const [label, extras] of [['Healthy?', [subExtra(sub)]], ['Is the long running build healthy enough to ship now', [subExtra(sub), tagExtra('GATE')]], ['Ok?', []]] as const) {
    const t = boxText(label, extras, { diamond: true })
    const rows = [...t.label.map((l) => textWidth(l)), ...t.extras.flatMap((x, i) => x.lines.map((l) => textWidth(l, extras[i]!.px, true) + (extras[i]!.pad ?? 0)))]
    const b = t.size.h / 2 + 6
    rows.forEach((rowW, i) => {
      const d = Math.abs(i - (rows.length - 1) / 2) * LINE_PX + 6
      expect(rowW + 8).toBeLessThanOrEqual((t.size.w + 20) * (1 - d / b) + 1e-6)
    })
  }
  expect(nodeSize('Healthy?', [subExtra(sub)], { diamond: true }).w).toBeGreaterThan(nodeSize('Healthy?', [subExtra(sub)]).w)
})
