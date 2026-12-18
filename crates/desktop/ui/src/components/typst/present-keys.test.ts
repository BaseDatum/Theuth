import { describe, expect, it } from 'vitest'
import { presentAction } from './present-keys'
import { swipeStep } from './present-swipe'

describe('presentAction', () => {
  it('moves forward and back by one with every presenter key', () => {
    for (const key of ['ArrowRight', 'ArrowDown', 'PageDown', ' ', 'Enter']) expect(presentAction({ key }, 2, 5)).toEqual({ type: 'go', index: 3 })
    for (const key of ['ArrowLeft', 'ArrowUp', 'PageUp', 'Backspace']) expect(presentAction({ key }, 2, 5)).toEqual({ type: 'go', index: 1 })
  })

  it('jumps to the ends and clamps at both bounds', () => {
    expect(presentAction({ key: 'Home' }, 3, 5)).toEqual({ type: 'go', index: 0 })
    expect(presentAction({ key: 'End' }, 0, 5)).toEqual({ type: 'go', index: 4 })
    expect(presentAction({ key: 'ArrowRight' }, 4, 5)).toEqual({ type: 'go', index: 4 })
    expect(presentAction({ key: 'ArrowLeft' }, 0, 5)).toEqual({ type: 'go', index: 0 })
    expect(presentAction({ key: 'End' }, 0, 0)).toEqual({ type: 'go', index: 0 })
  })

  it('exits on Esc and toggles notes and thumbnails', () => {
    expect(presentAction({ key: 'Escape' }, 1, 5)).toEqual({ type: 'exit' })
    expect(presentAction({ key: 'n' }, 1, 5)).toEqual({ type: 'notes' })
    expect(presentAction({ key: 'N' }, 1, 5)).toEqual({ type: 'notes' })
    expect(presentAction({ key: 't' }, 1, 5)).toEqual({ type: 'strip' })
  })

  it('leaves chords and unbound keys to the app', () => {
    expect(presentAction({ key: 'ArrowRight', metaKey: true }, 1, 5)).toBeNull()
    expect(presentAction({ key: 'n', ctrlKey: true }, 1, 5)).toBeNull()
    expect(presentAction({ key: 'ArrowLeft', altKey: true }, 1, 5)).toBeNull()
    expect(presentAction({ key: 'x' }, 1, 5)).toBeNull()
    expect(presentAction({ key: 'constructor' }, 1, 5)).toBeNull()
  })
})

describe('swipeStep', () => {
  it('turns forward on a left swipe and back on a right swipe', () => {
    expect(swipeStep(-120, 10, 400)).toBe(1)
    expect(swipeStep(120, -10, 400)).toBe(-1)
  })

  it('ignores short and mostly vertical gestures', () => {
    expect(swipeStep(-30, 0, 400)).toBe(0)
    expect(swipeStep(-100, 90, 400)).toBe(0)
    // On a wide stage the threshold scales with it.
    expect(swipeStep(-100, 0, 2000)).toBe(0)
    expect(swipeStep(-200, 0, 2000)).toBe(1)
  })
})
