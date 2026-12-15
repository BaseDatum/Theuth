import { expect, test } from 'vitest'
import { formatTokenDelta, formatTokens, groupLabel, stateLabel } from './format'
import { nameProblem } from './draft'

test('formatTokens: the engine count as a short label', () => {
  expect(formatTokens(14200)).toBe('14.2k tok')
  expect(formatTokens(842)).toBe('842 tok')
  expect(formatTokens(0)).toBe('0 tok')
  expect(formatTokens(3000)).toBe('3k tok')
  expect(formatTokens(1_250_000)).toBe('1.3M tok')
  expect(formatTokens(999_990)).toBe('1M tok')
  expect(formatTokens(Number.NaN)).toBe('— tok')
})

test('formatTokenDelta: signed delta formatting', () => {
  expect(formatTokenDelta(2400)).toBe('+2.4k tok')
  expect(formatTokenDelta(-800)).toBe('-800 tok')
  expect(formatTokenDelta(0)).toBe('0 tok')
  expect(formatTokenDelta(Number.NaN)).toBe('— tok')
})

test('groupLabel derives a readable name from the id and prefers the engine label', () => {
  expect(groupLabel('web_search')).toBe('Web search')
  expect(groupLabel('svg-image')).toBe('Svg image')
  expect(groupLabel('files', 'Files and folders')).toBe('Files and folders')
  expect(groupLabel('files', '  ')).toBe('Files')
})

test('stateLabel names the three states', () => {
  expect(['included', 'on_request', 'off'].map((s) => stateLabel(s as 'off'))).toEqual(['Included', 'On request', 'Off'])
})

test('nameProblem: the engine rule, plus unique', () => {
  expect(nameProblem('', [])).toMatch(/name/)
  expect(nameProblem('Bad', [])).toMatch(/lowercase/)
  expect(nameProblem('-x', [])).toMatch(/lowercase/)
  expect(nameProblem('a'.repeat(65), [])).toMatch(/64/)
  expect(nameProblem('ok_name-1', [])).toBeNull()
  expect(nameProblem('ok', ['ok'])).toMatch(/already exists/)
})
