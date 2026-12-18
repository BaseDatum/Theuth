import { describe, expect, test } from 'vitest'
import {
  CANCEL_DOWN_PX,
  CANCEL_X_PX,
  DRAG_UP_PX,
  dragProgress,
  HOLD_MS,
  SEND_IDLE,
  type SendGestureCaps,
  stepSendGesture,
  TAP_SLOP_PX,
} from './send-gesture'

const BUSY_LOG: SendGestureCaps = {
  running: true,
  canTap: true,
  canInterrupt: true,
  canFork: true,
  forkRefusal: null,
}

const BUSY_REFUSED: SendGestureCaps = {
  running: true,
  canTap: true,
  canInterrupt: true,
  canFork: false,
  forkRefusal: 'desk streams require log memory mode',
}

const BUSY_QUEUED_EMPTY: SendGestureCaps = {
  running: true,
  canTap: false,
  canInterrupt: true,
  canFork: false,
  forkRefusal: null,
}

const IDLE_LOG: SendGestureCaps = {
  running: false,
  canTap: true,
  canInterrupt: false,
  canFork: true,
  forkRefusal: null,
}

const IDLE_NO_FORK: SendGestureCaps = {
  running: false,
  canTap: true,
  canInterrupt: false,
  canFork: false,
  forkRefusal: 'desk streams require log memory mode',
}

describe('send-gesture state machine', () => {
  test('constants match expected feel', () => {
    expect(HOLD_MS).toBe(400)
    expect(DRAG_UP_PX).toBe(56)
    expect(CANCEL_X_PX).toBeGreaterThanOrEqual(60)
    expect(CANCEL_DOWN_PX).toBeGreaterThanOrEqual(36)
    expect(TAP_SLOP_PX).toBeGreaterThanOrEqual(8)
  })

  test('running: tap (down then up before hold) queues', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
    expect(s.phase).toBe('pressed')
    expect(v).toBeNull()

    ;[s, v] = stepSendGesture(s, { type: 'up', x: 103, y: 198 }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBe('queue')
  })

  test('running: moving beyond tap slop before hold cancels without firing', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100 + TAP_SLOP_PX + 4, y: 200 }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBeNull()

    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBeNull()
  })

  test('running: hold (400 ms) then release without dragging interrupts', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_LOG)
    expect(s.phase).toBe('held')
    expect(v).toBe('hold')
    expect(dragProgress(s)).toBe(0)

    ;[s, v] = stepSendGesture(s, { type: 'move', x: 102, y: 180 }, BUSY_LOG)
    expect(s.phase).toBe('held')
    expect(v).toBeNull()
    expect(dragProgress(s)).toBeCloseTo(20 / DRAG_UP_PX, 5)

    ;[s, v] = stepSendGesture(s, { type: 'up', x: 102, y: 180 }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBe('interrupt')
  })

  test('running: hold + drag up past threshold arms and release forks a new stream', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_LOG)
    expect(v).toBe('hold')

    // Just below threshold stays held
    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - (DRAG_UP_PX - 1) }, BUSY_LOG)
    expect(s.phase).toBe('held')
    expect(v).toBeNull()

    // Crossing threshold arms once
    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - DRAG_UP_PX }, BUSY_LOG)
    expect(s.phase).toBe('armed')
    expect(v).toBe('arm')
    expect(dragProgress(s)).toBe(1)

    // Staying above threshold does not re-emit 'arm'
    ;[s, v] = stepSendGesture(s, { type: 'move', x: 104, y: 200 - DRAG_UP_PX - 20 }, BUSY_LOG)
    expect(s.phase).toBe('armed')
    expect(v).toBeNull()

    ;[s, v] = stepSendGesture(s, { type: 'up', x: 104, y: 200 - DRAG_UP_PX - 20 }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBe('fork')
  })

  test('running: dragging back down below threshold returns to interrupt', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - DRAG_UP_PX - 10 }, BUSY_LOG)
    expect(s.phase).toBe('armed')

    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - 20 }, BUSY_LOG)
    expect(s.phase).toBe('held')
    expect(v).toBe('disarm')

    ;[s, v] = stepSendGesture(s, { type: 'up', x: 100, y: 200 - 20 }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBe('interrupt')
  })

  test('running: dragging well sideways (left or right) cancels and sends nothing', () => {
    for (const dir of [-1, 1]) {
      let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
      ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_LOG)
      ;[s, v] = stepSendGesture(s, { type: 'move', x: 100 + dir * CANCEL_X_PX, y: 190 }, BUSY_LOG)
      expect(s.phase).toBe('cancelled')
      expect(v).toBe('cancel')

      // Dragging back into range after cancelling does not re-arm
      ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - DRAG_UP_PX - 10 }, BUSY_LOG)
      expect(s.phase).toBe('cancelled')
      expect(v).toBeNull()

      ;[s, v] = stepSendGesture(s, { type: 'up', x: 100, y: 200 - DRAG_UP_PX - 10 }, BUSY_LOG)
      expect(s).toEqual(SEND_IDLE)
      expect(v).toBeNull()
    }
  })

  test('running: dragging well below button cancels and sends nothing', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 + CANCEL_DOWN_PX }, BUSY_LOG)
    expect(s.phase).toBe('cancelled')
    expect(v).toBe('cancel')

    ;[s, v] = stepSendGesture(s, { type: 'up', x: 100, y: 200 + CANCEL_DOWN_PX }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBeNull()
  })

  test('refused fork: dragging up enters refused state, releasing does nothing, dragging back down returns to interrupt', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_REFUSED)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_REFUSED)
    expect(s.phase).toBe('held')

    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - DRAG_UP_PX - 5 }, BUSY_REFUSED)
    expect(s.phase).toBe('refused')
    expect(v).toBeNull()

    // Releasing in refused state does nothing (safe no-op)
    const [released, rv] = stepSendGesture(s, { type: 'up', x: 100, y: 200 - DRAG_UP_PX - 5 }, BUSY_REFUSED)
    expect(released).toEqual(SEND_IDLE)
    expect(rv).toBeNull()

    // Dragging back down returns to held → interrupt
    let [s2, v2] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - 10 }, BUSY_REFUSED)
    expect(s2.phase).toBe('held')
    expect(v2).toBe('disarm')
    ;[s2, v2] = stepSendGesture(s2, { type: 'up', x: 100, y: 200 - 10 }, BUSY_REFUSED)
    expect(s2).toEqual(SEND_IDLE)
    expect(v2).toBe('interrupt')
  })

  test('running with empty box and queued steers: tap does nothing, hold + release interrupts (flushes)', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 50, y: 50 }, BUSY_QUEUED_EMPTY)
    ;[s, v] = stepSendGesture(s, { type: 'up', x: 50, y: 50 }, BUSY_QUEUED_EMPTY)
    expect(v).toBeNull()

    ;[s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 50, y: 50 }, BUSY_QUEUED_EMPTY)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_QUEUED_EMPTY)
    expect(s.phase).toBe('held')
    expect(v).toBe('hold')
    ;[s, v] = stepSendGesture(s, { type: 'up', x: 50, y: 50 }, BUSY_QUEUED_EMPTY)
    expect(v).toBe('interrupt')
  })

  test('idle with forking allowed: tap sends, hold + release sends, hold + drag up forks', () => {
    // Tap sends
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, IDLE_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'up', x: 100, y: 200 }, IDLE_LOG)
    expect(v).toBe('send')

    // Hold without drag sends
    ;[s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, IDLE_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, IDLE_LOG)
    expect(s.phase).toBe('held')
    expect(v).toBe('hold')
    ;[s, v] = stepSendGesture(s, { type: 'up', x: 100, y: 200 }, IDLE_LOG)
    expect(v).toBe('send')

    // Hold + drag up forks
    ;[s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, IDLE_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, IDLE_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'move', x: 100, y: 200 - DRAG_UP_PX }, IDLE_LOG)
    expect(s.phase).toBe('armed')
    expect(v).toBe('arm')
    ;[s, v] = stepSendGesture(s, { type: 'up', x: 100, y: 200 - DRAG_UP_PX }, IDLE_LOG)
    expect(v).toBe('fork')
  })

  test('idle without forking allowed: hold timer does nothing extra and release still sends', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, IDLE_NO_FORK)
    expect(s.phase).toBe('pressed')
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, IDLE_NO_FORK)
    expect(s.phase).toBe('pressed')
    expect(v).toBeNull()
    ;[s, v] = stepSendGesture(s, { type: 'up', x: 100, y: 200 }, IDLE_NO_FORK)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBe('send')
  })

  test('external cancel resets active gesture and emits cancel verb', () => {
    let [s, v] = stepSendGesture(SEND_IDLE, { type: 'down', x: 100, y: 200 }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'timer' }, BUSY_LOG)
    ;[s, v] = stepSendGesture(s, { type: 'cancel' }, BUSY_LOG)
    expect(s).toEqual(SEND_IDLE)
    expect(v).toBe('cancel')
  })
})
