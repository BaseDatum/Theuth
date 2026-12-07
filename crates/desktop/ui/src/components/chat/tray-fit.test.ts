import { expect, test } from 'vitest'
import { isSwipeDown, trayCapped, trayMaxHeight } from './tray-fit'

test('the drawer is capped to the room between the header and the line, never past half the band', () => {
  // 330 px of chat column above the line, the shell reaches 20 px below it and keeps 8 px under the header.
  expect(trayMaxHeight(844, 330)).toBe(342)
  // Roomy pane (a desktop window): half the band stays the cap, as before.
  expect(trayMaxHeight(844, 600)).toBe(422)
  expect(trayMaxHeight(1000, 900)).toBe(500)
  // A pane squeezed by a tall composer or the keyboard still shows one card header.
  expect(trayMaxHeight(844, 20)).toBe(72)
  expect(trayMaxHeight(300, 400)).toBe(150)
})

test('the drawer is capped only when its stack is taller than the cap', () => {
  expect(trayCapped(776, 342)).toBe(true)
  expect(trayCapped(342, 342)).toBe(false)
  expect(trayCapped(120, 342)).toBe(false)
})

test('a swipe down is mostly vertical and long enough; taps, drags up and sideways drags are not', () => {
  expect(isSwipeDown(0, 40)).toBe(true)
  expect(isSwipeDown(6, 30)).toBe(true)
  expect(isSwipeDown(0, 8)).toBe(false)
  expect(isSwipeDown(0, -40)).toBe(false)
  expect(isSwipeDown(60, 40)).toBe(false)
})
