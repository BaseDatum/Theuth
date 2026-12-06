import { describe, expect, test } from 'vitest'
import {
  DOUBLE_TAP_MS,
  DRAG_HOLD_MS,
  LONG_PRESS_MS,
  SCROLL_SUPPRESS_MS,
  TAP_MAX_MS,
  TRACKPAD_FAST_SPEED,
  TRACKPAD_GAIN_MAX,
  TRACKPAD_GAIN_MIN,
  TRACKPAD_SLOW_SPEED,
  type PointerSample,
  type TrackpadAction,
  createTrackpad,
  trackpadGain,
} from './trackpadGestures'

// 1000×500 window, 1 point per px, cursor starts at the centre (500, 250).
function setup(pointsPerPx = 1) {
  const tp = createTrackpad({ bounds: () => ({ w: 1000, h: 500 }), pointsPerPx: () => pointsPerPx })
  const feed = (id: number, type: PointerSample['type'], x: number, y: number, t: number): TrackpadAction[] =>
    tp.feed({ id, type, x, y, t })
  return { tp, feed }
}

describe('trackpadGain', () => {
  test('constants', () => {
    expect([TRACKPAD_SLOW_SPEED, TRACKPAD_FAST_SPEED, TRACKPAD_GAIN_MIN, TRACKPAD_GAIN_MAX]).toEqual([0.3, 2.0, 1.0, 3.0])
  })
  test('slow = 1, fast = 3, ramp is linear', () => {
    expect(trackpadGain(0)).toBe(1)
    expect(trackpadGain(0.29)).toBe(1)
    expect(trackpadGain(0.3)).toBe(1)
    expect(trackpadGain(2.0)).toBe(3)
    expect(trackpadGain(10)).toBe(3)
    expect(trackpadGain((0.3 + 2.0) / 2)).toBeCloseTo(2, 10)
  })
})

describe('relative cursor movement', () => {
  test('cursor does not jump to the finger; it moves by the finger delta', () => {
    const { tp, feed } = setup()
    feed(1, 'down', 50, 50, 0)
    // 20 px over 200 ms = 0.1 px/ms -> gain 1
    const out = feed(1, 'move', 70, 50, 200)
    expect(out).toEqual([{ kind: 'move', x: 520, y: 250 }])
    expect(tp.cursor()).toEqual({ x: 0.52, y: 0.5 })
    const out2 = feed(1, 'move', 70, 80, 400)
    expect(out2).toEqual([{ kind: 'move', x: 520, y: 280 }])
  })

  test('movement within the tap slop does not move the cursor', () => {
    const { feed } = setup()
    feed(1, 'down', 50, 50, 0)
    expect(feed(1, 'move', 54, 50, 50)).toEqual([])
  })

  test('scales by window points per displayed px', () => {
    const { feed } = setup(2)
    feed(1, 'down', 0, 0, 0)
    expect(feed(1, 'move', 20, 0, 200)).toEqual([{ kind: 'move', x: 540, y: 250 }])
  })

  test('acceleration: fast flick uses gain 3, midpoint uses gain 2', () => {
    const fast = setup()
    fast.feed(1, 'down', 0, 0, 0)
    // 100 px in 10 ms = 10 px/ms -> gain 3
    expect(fast.feed(1, 'move', 100, 0, 10)).toEqual([{ kind: 'move', x: 800, y: 250 }])
    const mid = setup()
    mid.feed(1, 'down', 0, 0, 0)
    // 100 px in 100/1.15 ms = 1.15 px/ms -> gain 2
    expect(mid.feed(1, 'move', 100, 0, 100 / 1.15)).toEqual([{ kind: 'move', x: expect.closeTo(700, 5), y: 250 }])
  })

  test('clamped to the window at every edge', () => {
    const { tp, feed } = setup()
    feed(1, 'down', 0, 0, 0)
    feed(1, 'move', 5000, 0, 10)
    expect(tp.cursor().x).toBe(1)
    feed(1, 'move', -50000, 0, 20)
    expect(tp.cursor().x).toBe(0)
    feed(1, 'move', -50000, 9000, 30)
    expect(tp.cursor().y).toBe(1)
    feed(1, 'move', -50000, -90000, 40)
    expect(tp.cursor().y).toBe(0)
  })
})

describe('taps', () => {
  test('tap = left click at the CURSOR, not at the finger', () => {
    const { feed } = setup()
    feed(1, 'down', 10, 10, 0)
    expect(feed(1, 'up', 10, 10, 100)).toEqual([
      { kind: 'mouse_down', x: 500, y: 250, button: 'left', click_count: 1 },
      { kind: 'mouse_up', x: 500, y: 250, button: 'left', click_count: 1 },
    ])
  })

  test('a slow press is not a tap', () => {
    const { feed } = setup()
    feed(1, 'down', 10, 10, 0)
    expect(feed(1, 'up', 10, 10, TAP_MAX_MS)).toEqual([])
  })

  test('two taps within 300 ms and 30 px double-click at the cursor', () => {
    const { feed } = setup()
    feed(1, 'down', 10, 10, 0)
    feed(1, 'up', 10, 10, 50)
    feed(1, 'down', 25, 10, 50 + DOUBLE_TAP_MS - 10)
    expect(feed(1, 'up', 25, 10, 50 + DOUBLE_TAP_MS + 20)).toEqual([
      { kind: 'mouse_down', x: 500, y: 250, button: 'left', click_count: 2 },
      { kind: 'mouse_up', x: 500, y: 250, button: 'left', click_count: 2 },
    ])
  })

  test('second tap too late or too far is a single click again', () => {
    const late = setup()
    late.feed(1, 'down', 10, 10, 0)
    late.feed(1, 'up', 10, 10, 50)
    late.feed(1, 'down', 10, 10, 50 + DOUBLE_TAP_MS + 1)
    expect(late.feed(1, 'up', 10, 10, 50 + DOUBLE_TAP_MS + 60).map((a) => (a.kind === 'mouse_down' ? a.click_count : 0))).toEqual([1, 0])
    const far = setup()
    far.feed(1, 'down', 10, 10, 0)
    far.feed(1, 'up', 10, 10, 50)
    far.feed(1, 'down', 200, 10, 100)
    expect(far.feed(1, 'up', 200, 10, 150).map((a) => (a.kind === 'mouse_down' ? a.click_count : 0))).toEqual([1, 0])
  })

  test('two-finger tap = right click at the cursor, fired once at the first lift', () => {
    const { feed } = setup()
    feed(1, 'down', 100, 100, 0)
    feed(2, 'down', 160, 100, 20)
    expect(feed(2, 'up', 160, 100, 120)).toEqual([
      { kind: 'mouse_down', x: 500, y: 250, button: 'right', click_count: 1 },
      { kind: 'mouse_up', x: 500, y: 250, button: 'right', click_count: 1 },
    ])
    expect(feed(1, 'up', 100, 100, 125)).toEqual([])
  })
})

describe('long press', () => {
  test('held still 450 ms = right click; the release does not left-click', () => {
    const { tp, feed } = setup()
    feed(1, 'down', 10, 10, 0)
    expect(tp.nextDeadline()).toBe(LONG_PRESS_MS)
    expect(tp.tick(LONG_PRESS_MS - 1)).toEqual([])
    expect(tp.tick(LONG_PRESS_MS)).toEqual([
      { kind: 'mouse_down', x: 500, y: 250, button: 'right', click_count: 1 },
      { kind: 'mouse_up', x: 500, y: 250, button: 'right', click_count: 1 },
    ])
    expect(tp.nextDeadline()).toBeNull()
    expect(feed(1, 'up', 10, 10, 600)).toEqual([])
  })

  test('moving past the slop cancels the long press', () => {
    const { tp, feed } = setup()
    feed(1, 'down', 10, 10, 0)
    feed(1, 'move', 40, 10, 100)
    expect(tp.tick(LONG_PRESS_MS + 10)).toEqual([])
    expect(feed(1, 'up', 40, 10, 600)).toEqual([])
  })
})

describe('tap then drag', () => {
  test('second touch that moves: mouse_down at cursor, relative moves, mouse_up on release', () => {
    const { feed } = setup()
    feed(1, 'down', 10, 10, 0)
    feed(1, 'up', 10, 10, 50)
    feed(1, 'down', 300, 300, 150)
    const out = feed(1, 'move', 320, 300, 350)
    expect(out).toEqual([
      { kind: 'mouse_down', x: 500, y: 250, button: 'left', click_count: 1 },
      { kind: 'move', x: 520, y: 250 },
    ])
    expect(feed(1, 'up', 320, 300, 400)).toEqual([{ kind: 'mouse_up', x: 520, y: 250, button: 'left', click_count: 1 }])
  })

  test('second touch held 120 ms starts the drag without moving', () => {
    const { tp, feed } = setup()
    feed(1, 'down', 10, 10, 0)
    feed(1, 'up', 10, 10, 50)
    feed(1, 'down', 300, 300, 100)
    expect(tp.nextDeadline()).toBe(100 + DRAG_HOLD_MS)
    expect(tp.tick(100 + DRAG_HOLD_MS)).toEqual([{ kind: 'mouse_down', x: 500, y: 250, button: 'left', click_count: 1 }])
    expect(feed(1, 'up', 300, 300, 400)).toEqual([{ kind: 'mouse_up', x: 500, y: 250, button: 'left', click_count: 1 }])
  })
})

describe('two-finger scroll', () => {
  test('scroll actions (direct-mode sign) at the cursor, and no click afterwards', () => {
    const { feed } = setup()
    feed(1, 'down', 100, 200, 0)
    feed(2, 'down', 160, 200, 10)
    const a = feed(1, 'move', 100, 170, 50)
    const b = feed(2, 'move', 160, 170, 50)
    const scrolls = [...a, ...b].filter((x) => x.kind === 'scroll')
    expect(scrolls.length).toBeGreaterThan(0)
    const total = scrolls.reduce((s, x) => s + (x.kind === 'scroll' ? x.dy : 0), 0)
    expect(total).toBe(30)
    expect(scrolls[0]).toMatchObject({ kind: 'scroll', x: 500, y: 250, dx: 0 })
    // Lift, then a stray tap right after: suppressed.
    expect(feed(1, 'up', 100, 170, 100)).toEqual([])
    expect(feed(2, 'up', 160, 170, 110)).toEqual([])
    feed(1, 'down', 100, 170, 110 + SCROLL_SUPPRESS_MS - 20)
    expect(feed(1, 'up', 100, 170, 110 + SCROLL_SUPPRESS_MS - 10)).toEqual([])
    // Later taps work again.
    feed(1, 'down', 100, 170, 1000)
    expect(feed(1, 'up', 100, 170, 1050).map((x) => x.kind)).toEqual(['mouse_down', 'mouse_up'])
  })

  test('the remaining finger after one lifts does not click or move the cursor', () => {
    const { tp, feed } = setup()
    feed(1, 'down', 100, 200, 0)
    feed(2, 'down', 160, 200, 10)
    feed(1, 'move', 100, 100, 50)
    feed(2, 'up', 160, 200, 60)
    expect(feed(1, 'move', 100, 50, 80)).toEqual([])
    expect(feed(1, 'up', 100, 50, 90)).toEqual([])
    expect(tp.cursor()).toEqual({ x: 0.5, y: 0.5 })
  })
})

describe('reset', () => {
  test('a third finger resets without clicking', () => {
    const { feed } = setup()
    feed(1, 'down', 100, 100, 0)
    feed(2, 'down', 160, 100, 10)
    feed(3, 'down', 220, 100, 20)
    expect(feed(3, 'up', 220, 100, 60)).toEqual([])
    expect(feed(2, 'up', 160, 100, 70)).toEqual([])
    expect(feed(1, 'up', 100, 100, 80)).toEqual([])
  })

  test('cancel resets without clicking and releases a held drag', () => {
    const { feed } = setup()
    feed(1, 'down', 10, 10, 0)
    expect(feed(1, 'cancel', 10, 10, 50)).toEqual([])
    expect(feed(1, 'up', 10, 10, 60)).toEqual([])

    const d = setup()
    d.feed(1, 'down', 10, 10, 0)
    d.feed(1, 'up', 10, 10, 50)
    d.feed(1, 'down', 10, 10, 100)
    d.tp.tick(100 + DRAG_HOLD_MS)
    expect(d.feed(1, 'cancel', 10, 10, 400)).toEqual([{ kind: 'mouse_up', x: 500, y: 250, button: 'left', click_count: 1 }])
  })
})

describe('cursor fraction -> window point (origin top-left, y never mirrored)', () => {
  // 1000×500 window: y fraction 0.2 is the point 100, 0.85 is 425 (the mirrors would be 400 and 75).
  test.each([
    [0.2, 100],
    [0.85, 425],
  ])('a tap with the cursor at y fraction %f clicks at y=%f, wherever the finger lands', (fy, y) => {
    const { tp, feed } = setup()
    tp.setCursor(0.3, fy)
    feed(1, 'down', 900, 480, 0)
    expect(feed(1, 'up', 900, 480, 50)).toEqual([
      { kind: 'mouse_down', x: 300, y, button: 'left', click_count: 1 },
      { kind: 'mouse_up', x: 300, y, button: 'left', click_count: 1 },
    ])
  })

  test('a hold-drag (text selection) presses, moves and releases at the cursor row', () => {
    const { tp, feed } = setup()
    tp.setCursor(0.3, 0.2)
    feed(1, 'down', 10, 10, 0)
    feed(1, 'up', 10, 10, 50)
    expect(feed(1, 'down', 400, 400, 100)).toEqual([])
    expect(tp.tick(100 + DRAG_HOLD_MS)).toEqual([{ kind: 'mouse_down', x: 300, y: 100, button: 'left', click_count: 1 }])
    // 20 px right at 0.1 px/ms: the cursor row stays 100.
    expect(feed(1, 'move', 420, 400, 300)).toEqual([{ kind: 'move', x: 320, y: 100 }])
    expect(feed(1, 'up', 420, 400, 320)).toEqual([{ kind: 'mouse_up', x: 320, y: 100, button: 'left', click_count: 1 }])
  })
})
