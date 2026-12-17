// 240 §6.1: `WindowViewer` unit tests:
// - Letterbox `object-contain` coordinate projection & gutter click ignore
// - `isVisibleHost` resize gating, 150 ms debounce, <4 px delta filter, <160×120 min box guard
// - Clamping badge, capability-driven Take-control toggle vs read-only HID badge (`!background_input`)
// - Disabled Sync-size tooltip when `!capabilities.resize`
// - Wayland `"Pick a window…"` (`wl-pick`) button
// - OS-specific Send Keys menus for `macos`, `windows`, `linux-x11`, and `linux-wayland`

import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { isVisibleHost } from '@/components/chat/TerminalViewer'
import {
  DESKTOP_MULTI_CLICK_DIST_PX,
  DESKTOP_MULTI_CLICK_MS,
  HID_REQUIRED_TOOLTIP,
  RESIZE_DEBOUNCE_MS,
  RESIZE_DISABLED_TOOLTIP,
  WindowToolbar,
  type WindowToolbarProps,
  codecPillLabel,
  computeLetterboxRect,
  createClickTracker,
  createResizeScheduler,
  formatLockedMessage,
  isSessionLockedError,
  lockedMachineLabel,
  mapClientPointToWindow,
  sendKeysForPlatform,
} from './WindowViewer'
import { ERROR_CODE_SESSION_LOCKED, type WindowCapabilities } from './wire'

function baseToolbarProps(overrides: Partial<WindowToolbarProps> = {}): WindowToolbarProps {
  const capabilities: WindowCapabilities = {
    background_input: true,
    resize: true,
    virtual_display: true,
    take_control: true,
    encoder: 'videotoolbox',
    platform: 'macos',
  }
  return {
    conn: 'connected',
    codec: 'avc1',
    scale: 2,
    logicalW: 1200,
    logicalH: 800,
    clamped: false,
    interactive: true,
    controlMode: 'pid',
    degradedInplace: false,
    capabilities,
    syncSize: true,
    sameMachine: true,
    showPickWindow: false,
    showKeyboardToggle: false,
    keyboardOpen: false,
    showTouchModeToggle: false,
    touchMode: 'direct',
    onToggleTouchMode: vi.fn(),
    onToggleControlMode: vi.fn(),
    onToggleSyncSize: vi.fn(),
    onSendChord: vi.fn(),
    onPopOutFocus: vi.fn(),
    onPickWindow: vi.fn(),
    onToggleKeyboard: vi.fn(),
    onReconnect: vi.fn(),
    ...overrides,
  }
}

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})

describe('letterbox object-contain pointer mapping (§4.2)', () => {
  test('computes pillarboxed rect and projects interior points to window-local logical coordinates', () => {
    // Container 1000×500, logical window 500×500 → scale=1, drawW=500, drawH=500, drawX=250, drawY=0
    const rect = computeLetterboxRect(1000, 500, 500, 500)
    expect(rect).toEqual({ drawX: 250, drawY: 0, drawW: 500, drawH: 500, scale: 1 })

    const container = { left: 100, top: 50, width: 1000, height: 500 }
    // Left gutter (clientX = 100 + 249 = 349) → ignored
    expect(mapClientPointToWindow(349, 200, container, 500, 500)).toBeNull()
    // Right gutter (clientX = 100 + 751 = 851) → ignored
    expect(mapClientPointToWindow(851, 200, container, 500, 500)).toBeNull()
    // Top-left corner of painted area (clientX = 350, clientY = 50) → (0, 0)
    expect(mapClientPointToWindow(350, 50, container, 500, 500)).toEqual({ x: 0, y: 0 })
    // Center of painted area (clientX = 600, clientY = 300) → (250, 250)
    expect(mapClientPointToWindow(600, 300, container, 500, 500)).toEqual({ x: 250, y: 250 })
    // Bottom-right corner of painted area (clientX = 850, clientY = 550) → (500, 500)
    expect(mapClientPointToWindow(850, 550, container, 500, 500)).toEqual({ x: 500, y: 500 })
  })

  test('computes letterboxed (top/bottom bars) rect with fractional scale and ignores top/bottom gutters', () => {
    // Container 800×600, logical window 1600×800 → scale=0.5, drawW=800, drawH=400, drawX=0, drawY=100
    const rect = computeLetterboxRect(800, 600, 1600, 800)
    expect(rect).toEqual({ drawX: 0, drawY: 100, drawW: 800, drawH: 400, scale: 0.5 })

    const container = { left: 0, top: 0, width: 800, height: 600 }
    // Top gutter
    expect(mapClientPointToWindow(400, 99, container, 1600, 800)).toBeNull()
    // Bottom gutter
    expect(mapClientPointToWindow(400, 501, container, 1600, 800)).toBeNull()
    // Center (400, 300) → (800, 400)
    expect(mapClientPointToWindow(400, 300, container, 1600, 800)).toEqual({ x: 800, y: 400 })
  })

  test('scales up small windows to fit container (h-full w-full object-contain) and respects decoded aspect ratio', () => {
    // Container 1200×600, logical window 400×300 → scale=2, drawW=800, drawH=600, drawX=200, drawY=0
    const container = { left: 0, top: 0, width: 1200, height: 600 }
    expect(mapClientPointToWindow(199, 300, container, 400, 300)).toBeNull()
    expect(mapClientPointToWindow(1001, 300, container, 400, 300)).toBeNull()
    expect(mapClientPointToWindow(200, 0, container, 400, 300)).toEqual({ x: 0, y: 0 })
    expect(mapClientPointToWindow(600, 300, container, 400, 300)).toEqual({ x: 200, y: 150 })
    expect(mapClientPointToWindow(1000, 600, container, 400, 300)).toEqual({ x: 400, y: 300 })

    // Decoded bitmap aspect ratio (800×600 HiDPI) projects identically onto 400×300 logical coords.
    expect(mapClientPointToWindow(600, 300, container, 400, 300, 800, 600)).toEqual({ x: 200, y: 150 })
  })
})

describe('desktop multi-click tracker (PointerEvent.detail === 0)', () => {
  test('counts consecutive single, double, and triple clicks and pairs pointerup with pointerdown', () => {
    const tracker = createClickTracker()

    expect(tracker.onPointerDown('left', 100, 100, 1000, 0)).toBe(1)
    expect(tracker.onPointerUp('left', 0)).toBe(1)

    // Second click within interval and distance threshold -> double click (2)
    expect(tracker.onPointerDown('left', 103, 102, 1200, 0)).toBe(2)
    expect(tracker.onPointerUp('left', 0)).toBe(2)

    // Third click within interval and distance threshold -> triple click (3)
    expect(tracker.onPointerDown('left', 101, 101, 1400, 0)).toBe(3)
    expect(tracker.onPointerUp('left', 0)).toBe(3)

    // Exceeding interval resets to 1
    expect(tracker.onPointerDown('left', 101, 101, 1400 + DESKTOP_MULTI_CLICK_MS + 1, 0)).toBe(1)
    expect(tracker.onPointerUp('left', 0)).toBe(1)

    // Exceeding distance threshold resets to 1
    expect(
      tracker.onPointerDown('left', 101 + DESKTOP_MULTI_CLICK_DIST_PX + 2, 101, 1400 + DESKTOP_MULTI_CLICK_MS + 100, 0),
    ).toBe(1)
    expect(tracker.onPointerUp('left', 0)).toBe(1)

    // Switching mouse button resets to 1
    expect(tracker.onPointerDown('right', 101 + DESKTOP_MULTI_CLICK_DIST_PX + 2, 101, 1400 + DESKTOP_MULTI_CLICK_MS + 150, 0)).toBe(1)
    expect(tracker.onPointerUp('right', 0)).toBe(1)
  })
})

describe('isVisibleHost-gated, 150 ms debounced resize scheduler (§4.2)', () => {
  test('gates on isVisibleHost (inactive [inert] Trellis panes never emit resize)', () => {
    vi.useFakeTimers()
    const onResize = vi.fn()
    let inert = true
    const fakeEl = {
      clientWidth: 800,
      clientHeight: 600,
      closest: (sel: string) => (sel === '[inert]' && inert ? {} : null),
    } as unknown as HTMLElement

    const scheduler = createResizeScheduler({
      isVisible: () => isVisibleHost(fakeEl),
      canResize: () => true,
      initialWidth: 640,
      initialHeight: 480,
      onResize,
    })

    // While inside an [inert] Trellis pane, resize is completely suppressed.
    scheduler.observe(800, 600)
    vi.advanceTimersByTime(RESIZE_DEBOUNCE_MS + 50)
    expect(onResize).not.toHaveBeenCalled()

    // Once active (not inert), resize debounces 150 ms and emits rounded dimensions.
    inert = false
    scheduler.observe(800.4, 600.2)
    vi.advanceTimersByTime(RESIZE_DEBOUNCE_MS - 10)
    expect(onResize).not.toHaveBeenCalled()
    vi.advanceTimersByTime(10)
    expect(onResize).toHaveBeenCalledTimes(1)
    expect(onResize).toHaveBeenCalledWith(800, 600)
  })

  test('ignores deltas < 4 px, containers < 160×120, and rapid bursts until 150 ms settle', () => {
    vi.useFakeTimers()
    const onResize = vi.fn()
    const scheduler = createResizeScheduler({
      isVisible: () => true,
      canResize: () => true,
      initialWidth: 800,
      initialHeight: 600,
      onResize,
    })

    // Small container (< 160×120) ignored.
    scheduler.observe(150, 100)
    vi.advanceTimersByTime(RESIZE_DEBOUNCE_MS + 10)
    expect(onResize).not.toHaveBeenCalled()

    // Sub-threshold delta (3 px) ignored.
    scheduler.observe(803, 602)
    vi.advanceTimersByTime(RESIZE_DEBOUNCE_MS + 10)
    expect(onResize).not.toHaveBeenCalled()

    // Rapid drag collapses into one final resize after 150 ms settle.
    scheduler.observe(900, 650)
    vi.advanceTimersByTime(80)
    scheduler.observe(950, 700)
    vi.advanceTimersByTime(80)
    scheduler.observe(1024, 768)
    vi.advanceTimersByTime(RESIZE_DEBOUNCE_MS - 1)
    expect(onResize).not.toHaveBeenCalled()
    vi.advanceTimersByTime(1)
    expect(onResize).toHaveBeenCalledTimes(1)
    expect(onResize).toHaveBeenCalledWith(1024, 768)
  })

  test('cancels pending resize if canResize becomes false before debounce fires', () => {
    vi.useFakeTimers()
    let allowed = true
    const onResize = vi.fn()
    const scheduler = createResizeScheduler({
      isVisible: () => true,
      canResize: () => allowed,
      initialWidth: 800,
      initialHeight: 600,
      onResize,
    })

    scheduler.observe(1000, 700)
    allowed = false
    vi.advanceTimersByTime(RESIZE_DEBOUNCE_MS + 10)
    expect(onResize).not.toHaveBeenCalled()
  })
})

describe('capability-driven WindowToolbar & OS Send Keys (§4.2)', () => {
  test('renders interactive Take control toggle on macOS, codec pill, and clamping badge', () => {
    const html = renderToStaticMarkup(
      createElement(
        WindowToolbar,
        baseToolbarProps({
          codec: 'avc1',
          scale: 2,
          logicalW: 800,
          logicalH: 600,
          clamped: true,
          controlMode: 'pid',
        }),
      ),
    )
    expect(html).toContain('H.264 · 2×')
    expect(html).toContain('800×600 · clamped')
    expect(html).toContain('data-window-take-control="pid"')
    expect(html).not.toContain('data-window-hid-readonly')
    expect(html).toContain('data-window-sync-size="on"')
  })

  test('replaces Take control toggle with read-only HID/Seat-cursor badge when !background_input', () => {
    const caps: WindowCapabilities = {
      background_input: false,
      resize: true,
      virtual_display: false,
      take_control: true,
      encoder: 'openh264',
      platform: 'linux-x11',
    }
    const localHtml = renderToStaticMarkup(
      createElement(
        WindowToolbar,
        baseToolbarProps({
          capabilities: caps,
          controlMode: 'hid',
          degradedInplace: true,
          sameMachine: true,
        }),
      ),
    )
    expect(localHtml).toContain('data-window-hid-readonly')
    expect(localHtml).toContain('Seat cursor (HID)')
    expect(localHtml).toContain(HID_REQUIRED_TOOLTIP)
    expect(localHtml).toContain('in-place')
    expect(localHtml).not.toContain('data-window-take-control')

    const remoteHtml = renderToStaticMarkup(
      createElement(
        WindowToolbar,
        baseToolbarProps({
          capabilities: caps,
          controlMode: 'hid',
          sameMachine: false,
        }),
      ),
    )
    expect(remoteHtml).toContain('Take control (HID)')
  })

  test('disables Sync size with explanatory tooltip when !capabilities.resize and renders Wayland Pick a window…', () => {
    const gnomeCaps: WindowCapabilities = {
      background_input: false,
      resize: false,
      virtual_display: false,
      take_control: true,
      encoder: 'vaapi',
      platform: 'linux-wayland',
    }
    const html = renderToStaticMarkup(
      createElement(
        WindowToolbar,
        baseToolbarProps({
          capabilities: gnomeCaps,
          controlMode: 'hid',
          showPickWindow: true,
        }),
      ),
    )
    expect(html).toContain('data-window-sync-size="disabled"')
    expect(html).toContain(RESIZE_DISABLED_TOOLTIP)
    expect(html).toContain('disabled=""')
    expect(html).toContain('data-window-pick')
    expect(html).toContain('Pick a window…')
  })

  test('returns OS-appropriate Send Keys menus for macOS, Windows, and Linux', () => {
    expect(sendKeysForPlatform('macos').map((k) => k.label)).toEqual([
      'Esc',
      'Cmd+Tab',
      'Cmd+C',
      'Cmd+V',
      'Cmd+Z',
      'Cmd+W',
      'Ctrl+C',
    ])
    expect(sendKeysForPlatform('windows').map((k) => k.label)).toEqual([
      'Esc',
      'Alt+Tab',
      'Ctrl+C',
      'Ctrl+V',
      'Ctrl+Z',
      'Ctrl+W',
      'Alt+F4',
    ])
    expect(sendKeysForPlatform('linux-x11').map((k) => k.label)).toEqual([
      'Esc',
      'Alt+Tab',
      'Ctrl+C',
      'Ctrl+V',
      'Ctrl+Z',
      'Ctrl+W',
    ])
    expect(sendKeysForPlatform('linux-wayland').map((k) => k.label)).toEqual([
      'Esc',
      'Alt+Tab',
      'Ctrl+C',
      'Ctrl+V',
      'Ctrl+Z',
      'Ctrl+W',
    ])
  })

  test('formats codec pill labels accurately', () => {
    expect(codecPillLabel('avc1', 2)).toBe('H.264 · 2×')
    expect(codecPillLabel('hvc1', 1)).toBe('HEVC')
    expect(codecPillLabel('jpeg', 1)).toBe('JPEG')
  })

  test('classifies session_locked frames and formats accurate locked copy without permission denied', () => {
    expect(
      isSessionLockedError({
        message: 'P50 is locked — unlock it to view; the view resumes automatically',
        recoverable: true,
        code: ERROR_CODE_SESSION_LOCKED,
      }),
    ).toBe(true)
    expect(
      isSessionLockedError({
        message: 'Windows session locked or UAC Secure Desktop active',
        recoverable: true,
      }),
    ).toBe(true)
    expect(
      isSessionLockedError({
        message: 'monitor hmon-10001 could not be captured (E_INVALIDARG 0x80070057)',
        recoverable: false,
      }),
    ).toBe(false)

    expect(lockedMachineLabel('P50 Desktop', '69ceb45674')).toBe('P50')
    expect(lockedMachineLabel('P50 · \\\\.\\DISPLAY1', '69ceb45674')).toBe('P50')
    expect(lockedMachineLabel('Desktop', 'P50')).toBe('P50')
    expect(lockedMachineLabel('Desktop', '69ceb45674')).toBeNull()

    expect(formatLockedMessage('P50 Desktop', '69ceb45674', 'DESKTOP-123 is locked')).toBe(
      'P50 is locked — unlock it to view; the view resumes automatically',
    )
    expect(formatLockedMessage('Desktop', undefined, 'P50 is locked — unlock it to view; the view resumes automatically')).toBe(
      'P50 is locked — unlock it to view; the view resumes automatically',
    )
    expect(formatLockedMessage('Desktop', undefined, '')).toBe(
      'This machine is locked — unlock it to view; the view resumes automatically',
    )

    const lockedToolbar = renderToStaticMarkup(
      createElement(
        WindowToolbar,
        baseToolbarProps({
          isDesktop: true,
          locked: true,
          desktopCanControl: false,
        }),
      ),
    )
    expect(lockedToolbar).toContain('data-window-status="locked"')
    expect(lockedToolbar).toContain('data-desktop-control-state="locked"')
    expect(lockedToolbar).toContain('>locked<')
  })
})
