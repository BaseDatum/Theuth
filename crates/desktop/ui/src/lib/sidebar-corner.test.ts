import { expect, test } from 'vitest'
import { cornerPad, headerToggle } from './sidebar-corner'

const desktop = { isMobile: false, rail: false }

test('a desktop header clears the traffic lights only where the sidebar leaves the corner uncovered', () => {
  expect(cornerPad({ ...desktop, open: true })).toBeUndefined()
  expect(cornerPad({ ...desktop, open: false })).toBe('pl-20')
  expect(cornerPad({ ...desktop, open: false, rail: true })).toBe('pl-6')
})

test('below 768 px the sidebar is a Sheet: the corner is the header’s whatever the desktop open state says', () => {
  // `open` is the desktop sidebar's state (persisted expanded); a phone-width window has no sidebar column to cover it.
  for (const open of [true, false]) {
    const s = { open, isMobile: true, rail: false }
    expect(headerToggle(s)).toBe(true)
    expect(cornerPad(s)).toBe('pl-20')
  }
})
