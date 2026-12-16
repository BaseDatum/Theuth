// 240 §4.2: Live native window pane viewer.
// Acquires a binary channel per environment (§3.7: loopback WS grant or Link Noise Mode 4),
// decodes video via WebCodecs (`WindowVideoDecoder`) with automatic JPEG fallback,
// maps letterbox `object-contain` pointer coordinates to window-local logical points,
// drives pane→window resize gated by `isVisibleHost` + `capabilities.resize` (150 ms debounce),
// renders capability-driven header controls, and supports iOS/touch gestures + soft keyboard.

import {
  AlertTriangle,
  AppWindow,
  ChevronDown,
  ExternalLink,
  Hand,
  Keyboard,
  Lock,
  Maximize2,
  Minimize2,
  Monitor,
  MousePointer2,
  MousePointerClick,
  RotateCcw,
  ZoomIn,
} from 'lucide-react'
import {
  type CSSProperties,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  type TouchEvent as ReactTouchEvent,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { isVisibleHost } from '@/components/chat/TerminalViewer'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { useIsMobile } from '@/hooks/use-mobile'
import { usePointerCoarse, useNeedsTerminalKeys } from '@/lib/mobile'
import { isMobile as isMobileShell } from '@/lib/platform'
import { cn } from '@/lib/utils'
import { LinkWindowChannel } from '@/link/window-channel'
import { useConnection } from '@/store/connection'
import { WindowVideoDecoder, probeCodecs } from './decoder'
import { useMoveGate } from './useMoveGate'
import {
  type ClientControlMsg,
  type CodecKind,
  type ControlMode,
  type DisplayDescriptor,
  ERROR_CODE_SESSION_LOCKED,
  type ErrorPayload,
  FrameFlags,
  FrameType,
  type GeometryPayload,
  type HostPlatform,
  type KeyModifiers,
  type MouseButton,
  type WindowCapabilities,
  type WindowInputEvent,
  type WindowOpenReply,
  type WindowOpenReq,
  decodeClosedPayload,
  decodeErrorPayload,
  decodeGeometryPayload,
  decodeWindowFrame,
  encodeClientControlFrame,
  isDesktopWindowId,
  windowRpc,
} from './wire'
import {
  type PointerSample,
  SCROLL_SUPPRESS_MS,
  type Trackpad,
  type TrackpadAction,
  createTrackpad,
} from './trackpadGestures'

// ---------------------------------------------------------------------------
// Letterbox & exact pointer coordinate mapping (§4.2)
// ---------------------------------------------------------------------------

export interface LetterboxRect {
  drawX: number
  drawY: number
  drawW: number
  drawH: number
  scale: number
}

export interface ContainerRect {
  left: number
  top: number
  width: number
  height: number
}

/** Compute the `object-contain` painted rectangle inside a container box. */
export function computeLetterboxRect(
  containerW: number,
  containerH: number,
  logicalW: number,
  logicalH: number,
): LetterboxRect {
  if (containerW <= 0 || containerH <= 0 || logicalW <= 0 || logicalH <= 0) {
    return { drawX: 0, drawY: 0, drawW: 0, drawH: 0, scale: 0 }
  }
  const scale = Math.min(containerW / logicalW, containerH / logicalH)
  const drawW = logicalW * scale
  const drawH = logicalH * scale
  const drawX = (containerW - drawW) / 2
  const drawY = (containerH - drawH) / 2
  return { drawX, drawY, drawW, drawH, scale }
}

/**
 * Project viewport client coordinates onto window-local logical points `[0..logicalW, 0..logicalH]`.
 * Uses `contentW × contentH` (defaults to `logicalW × logicalH`) to match the canvas's CSS
 * `object-contain` painted rectangle inside `containerRect`.
 * Returns `null` when the pointer lands in the letterbox gutter outside the painted rect.
 */
export function mapClientPointToWindow(
  clientX: number,
  clientY: number,
  containerRect: ContainerRect,
  logicalW: number,
  logicalH: number,
  contentW = logicalW,
  contentH = logicalH,
): { x: number; y: number } | null {
  if (logicalW <= 0 || logicalH <= 0) return null
  const { drawX, drawY, drawW, drawH } = computeLetterboxRect(
    containerRect.width,
    containerRect.height,
    contentW > 0 ? contentW : logicalW,
    contentH > 0 ? contentH : logicalH,
  )
  if (drawW <= 0 || drawH <= 0) return null
  const lx = clientX - containerRect.left
  const ly = clientY - containerRect.top
  if (lx < drawX || lx > drawX + drawW || ly < drawY || ly > drawY + drawH) {
    return null
  }
  return {
    x: ((lx - drawX) / drawW) * logicalW,
    y: ((ly - drawY) / drawH) * logicalH,
  }
}

// ---------------------------------------------------------------------------
// Desktop multi-click tracker (W3C PointerEvent.detail is always 0)
// ---------------------------------------------------------------------------

export const DESKTOP_MULTI_CLICK_MS = 500
export const DESKTOP_MULTI_CLICK_DIST_PX = 6

export interface ClickTracker {
  onPointerDown(button: MouseButton, clientX: number, clientY: number, now?: number, eventDetail?: number): number
  onPointerUp(button: MouseButton, eventDetail?: number): number
  reset(): void
}

/**
 * Tracks consecutive desktop mouse clicks (single / double / triple+) because W3C
 * `PointerEvent.detail` is always `0` on `pointerdown`/`pointerup`. Pairs each
 * `pointerup` with the exact `click_count` emitted by its matching `pointerdown`.
 */
export function createClickTracker(opts?: { maxIntervalMs?: number; maxDistPx?: number }): ClickTracker {
  const maxIntervalMs = opts?.maxIntervalMs ?? DESKTOP_MULTI_CLICK_MS
  const maxDistPx = opts?.maxDistPx ?? DESKTOP_MULTI_CLICK_DIST_PX
  let lastDownAt = -Infinity
  let lastButton: MouseButton | null = null
  let lastX = 0
  let lastY = 0
  let count = 0
  const downCounts = new Map<MouseButton, number>()

  return {
    onPointerDown(button, clientX, clientY, now = Date.now(), eventDetail = 0) {
      const consecutive =
        lastButton === button &&
        now - lastDownAt >= 0 &&
        now - lastDownAt <= maxIntervalMs &&
        Math.hypot(clientX - lastX, clientY - lastY) <= maxDistPx
      count = consecutive ? count + 1 : 1
      if (eventDetail > count) {
        count = eventDetail
      }
      lastDownAt = now
      lastButton = button
      lastX = clientX
      lastY = clientY
      downCounts.set(button, count)
      return count
    },
    onPointerUp(button, eventDetail = 0) {
      const active = downCounts.get(button)
      downCounts.delete(button)
      return active ?? Math.max(1, eventDetail || 1)
    },
    reset() {
      lastDownAt = -Infinity
      lastButton = null
      lastX = 0
      lastY = 0
      count = 0
      downCounts.clear()
    },
  }
}

// ---------------------------------------------------------------------------
// Debounced, visibility-gated pane → native window resize scheduler (§4.2)
// ---------------------------------------------------------------------------

export const RESIZE_DEBOUNCE_MS = 150
export const RESIZE_MIN_DELTA_PX = 4
export const RESIZE_MIN_WIDTH = 160
export const RESIZE_MIN_HEIGHT = 120

export interface ResizeSchedulerOptions {
  isVisible: () => boolean
  canResize: () => boolean
  onResize: (width: number, height: number) => void
  initialWidth?: number
  initialHeight?: number
  debounceMs?: number
}

export interface ResizeScheduler {
  observe(width: number, height: number): void
  syncActual(width: number, height: number): void
  cancel(): void
}

/**
 * Pure resize scheduler implementing §4.2's exact guards:
 * - Strictly gated by `isVisible()` (typically `isVisibleHost(el)`) so hidden/`[inert]` tabs never resize.
 * - Gated by `canResize()` (`capabilities.resize && syncSize`).
 * - Ignores containers smaller than `160×120`.
 * - Ignores deltas smaller than `4 px` against the last sent/known logical dimensions.
 * - Debounced `150 ms`.
 */
export function createResizeScheduler(opts: ResizeSchedulerOptions): ResizeScheduler {
  const delay = opts.debounceMs ?? RESIZE_DEBOUNCE_MS
  let timer: ReturnType<typeof setTimeout> | undefined
  let lastW = Math.round(opts.initialWidth ?? 0)
  let lastH = Math.round(opts.initialHeight ?? 0)

  const cancel = () => {
    if (timer !== undefined) {
      clearTimeout(timer)
      timer = undefined
    }
  }

  return {
    observe(rawW: number, rawH: number) {
      if (!opts.isVisible() || !opts.canResize()) {
        cancel()
        return
      }
      const w = Math.round(rawW)
      const h = Math.round(rawH)
      if (w < RESIZE_MIN_WIDTH || h < RESIZE_MIN_HEIGHT) {
        cancel()
        return
      }
      if (Math.abs(w - lastW) < RESIZE_MIN_DELTA_PX && Math.abs(h - lastH) < RESIZE_MIN_DELTA_PX) {
        return
      }
      cancel()
      timer = setTimeout(() => {
        timer = undefined
        if (!opts.isVisible() || !opts.canResize()) return
        if (Math.abs(w - lastW) < RESIZE_MIN_DELTA_PX && Math.abs(h - lastH) < RESIZE_MIN_DELTA_PX) return
        lastW = w
        lastH = h
        opts.onResize(w, h)
      }, delay)
    },
    syncActual(width: number, height: number) {
      if (width > 0 && height > 0) {
        lastW = Math.round(width)
        lastH = Math.round(height)
      }
    },
    cancel,
  }
}

// ---------------------------------------------------------------------------
// OS-appropriate Send Keys menu (§4.2)
// ---------------------------------------------------------------------------

export interface SendKeyItem {
  label: string
  chord: string
}

const MACOS_KEYS: readonly SendKeyItem[] = [
  { label: 'Esc', chord: 'escape' },
  { label: 'Cmd+Tab', chord: 'cmd+tab' },
  { label: 'Cmd+C', chord: 'cmd+c' },
  { label: 'Cmd+V', chord: 'cmd+v' },
  { label: 'Cmd+Z', chord: 'cmd+z' },
  { label: 'Cmd+W', chord: 'cmd+w' },
  { label: 'Ctrl+C', chord: 'ctrl+c' },
]

const WINDOWS_KEYS: readonly SendKeyItem[] = [
  { label: 'Esc', chord: 'escape' },
  { label: 'Alt+Tab', chord: 'alt+tab' },
  { label: 'Ctrl+C', chord: 'ctrl+c' },
  { label: 'Ctrl+V', chord: 'ctrl+v' },
  { label: 'Ctrl+Z', chord: 'ctrl+z' },
  { label: 'Ctrl+W', chord: 'ctrl+w' },
  { label: 'Alt+F4', chord: 'alt+f4' },
]

const LINUX_KEYS: readonly SendKeyItem[] = [
  { label: 'Esc', chord: 'escape' },
  { label: 'Alt+Tab', chord: 'alt+tab' },
  { label: 'Ctrl+C', chord: 'ctrl+c' },
  { label: 'Ctrl+V', chord: 'ctrl+v' },
  { label: 'Ctrl+Z', chord: 'ctrl+z' },
  { label: 'Ctrl+W', chord: 'ctrl+w' },
]

export function sendKeysForPlatform(platform: HostPlatform): readonly SendKeyItem[] {
  switch (platform) {
    case 'macos':
      return MACOS_KEYS
    case 'windows':
      return WINDOWS_KEYS
    case 'linux-x11':
    case 'linux-wayland':
      return LINUX_KEYS
  }
}

export function codecPillLabel(codec: CodecKind, scale: number): string {
  const name = codec === 'avc1' ? 'H.264' : codec === 'hvc1' ? 'HEVC' : 'JPEG'
  return scale > 1 ? `${name} · ${scale}×` : name
}

function closedReasonLabel(reason: string): string {
  switch (reason) {
    case 'window_closed':
      return 'Window was closed'
    case 'app_quit':
      return 'Application quit'
    case 'driver_exited':
      return 'Window host exited'
    case 'revoked':
      return 'Window access was revoked'
    default:
      return reason ? `Stream closed: ${reason}` : 'Stream closed'
  }
}

/** Whether a recoverable stream error frame represents a locked host session (e.g. Windows lock screen). */
export function isSessionLockedError(err: ErrorPayload): boolean {
  if (err.code === ERROR_CODE_SESSION_LOCKED) return true
  if (!err.recoverable) return false
  const lower = err.message.toLowerCase()
  return (
    lower.includes('session locked') ||
    lower.includes('session is locked') ||
    lower.includes('is locked — unlock')
  )
}

/** Extract a human-readable machine name from the viewer's initial title or friendly engine label. */
export function lockedMachineLabel(title?: string, engine?: string): string | null {
  const trimmedTitle = title?.trim() ?? ''
  if (trimmedTitle) {
    // e.g. "P50 Desktop" -> "P50"
    if (trimmedTitle.endsWith(' Desktop') && trimmedTitle.length > ' Desktop'.length) {
      return trimmedTitle.slice(0, -' Desktop'.length).trim() || null
    }
    // e.g. "P50 · \\.\DISPLAY1" -> "P50" (ignore generic "Desktop · ...")
    const sep = trimmedTitle.indexOf(' · ')
    if (sep > 0) {
      const prefix = trimmedTitle.slice(0, sep).trim()
      if (prefix && !/^desktop$/i.test(prefix)) return prefix
    }
  }
  const trimmedEngine = engine?.trim() ?? ''
  // Avoid surfacing opaque hex/UUID peer IDs when a friendly name is absent.
  if (
    trimmedEngine &&
    !/^(?:[0-9a-f]{8,}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/i.test(trimmedEngine)
  ) {
    return trimmedEngine
  }
  return null
}

/** Format the user-facing locked overlay copy, preferring the mesh node's friendly name. */
export function formatLockedMessage(title?: string, engine?: string, hostMessage?: string): string {
  const label = lockedMachineLabel(title, engine)
  if (label) {
    return `${label} is locked — unlock it to view; the view resumes automatically`
  }
  const trimmedHost = hostMessage?.trim() ?? ''
  if (trimmedHost && trimmedHost.toLowerCase().includes('unlock')) {
    return trimmedHost
  }
  return 'This machine is locked — unlock it to view; the view resumes automatically'
}

// ---------------------------------------------------------------------------
// Capability-driven header bar (§4.2) — exported for direct unit testing
// ---------------------------------------------------------------------------

export type WindowConnState = 'connecting' | 'connected' | 'reconnecting' | 'closed' | 'failed'

export interface WindowToolbarProps {
  conn: WindowConnState
  codec: CodecKind
  scale: number
  logicalW: number
  logicalH: number
  clamped: boolean
  interactive: boolean
  controlMode: ControlMode
  degradedInplace: boolean
  capabilities: WindowCapabilities | null
  syncSize: boolean
  sameMachine: boolean
  showPickWindow: boolean
  showKeyboardToggle: boolean
  keyboardOpen: boolean
  showTouchModeToggle: boolean
  touchMode: TouchMode
  /** Whole-desktop mode (`windowId` starts with `display-`): viewing is default, take control is explicit toggle. */
  isDesktop?: boolean
  /** True while the remote workstation session is locked and waiting for unlock to auto-resume. */
  locked?: boolean
  /** Whether the user has explicitly toggled Take control in whole-desktop mode. */
  desktopTakingControl?: boolean
  /** Whether the host permits taking control in whole-desktop mode (policy + OS input permission). */
  desktopCanControl?: boolean
  /** Displays reported by `desktop_status` for multi-monitor switching. */
  displays?: DisplayDescriptor[]
  /** Active canonical display id (`display-1`, `display-2`, ...). */
  activeDisplayId?: string
  /** Current viewport pinch-zoom scale (1..4). */
  zoom?: number
  onSelectDisplay?: (displayId: string) => void
  onToggleDesktopControl?: () => void
  onResetZoom?: () => void
  onToggleTouchMode: () => void
  onToggleControlMode: () => void
  onToggleSyncSize: () => void
  onSendChord: (chord: string) => void
  onPopOutFocus: () => void
  onPickWindow: () => void
  onToggleKeyboard: () => void
  onReconnect: () => void
}

export const TAKE_CONTROL_TOOLTIP = 'Using host hardware cursor for full DnD / toolkit compatibility'
export const HID_REQUIRED_TOOLTIP = 'This host platform or app requires hardware-cursor (HID) input'
export const RESIZE_DISABLED_TOOLTIP = 'Window resize is restricted by this compositor/host'

export function WindowToolbar(p: WindowToolbarProps) {
  const caps = p.capabilities
  const platform: HostPlatform = caps?.platform ?? 'macos'
  const keys = sendKeysForPlatform(platform)
  const isDesktop = Boolean(p.isDesktop)
  const desktopControlling = Boolean(isDesktop && p.desktopTakingControl && p.desktopCanControl)
  const canTakeControl = Boolean(p.interactive && caps?.take_control)
  const canBackground = caps?.background_input ?? true
  const canResize = caps?.resize ?? true
  const inPlace = !isDesktop && Boolean(p.degradedInplace || (caps && !caps.virtual_display))
  const displays = p.displays ?? []
  const activeDisplay =
    displays.find((d) => d.id === p.activeDisplayId) ??
    displays.find((d) => d.main) ??
    displays[0] ??
    null
  const zoom = p.zoom ?? 1

  const dotColor = p.locked
    ? 'bg-amber-500'
    : p.conn === 'connected'
      ? 'bg-emerald-500'
      : p.conn === 'failed' || p.conn === 'closed'
        ? 'bg-destructive'
        : 'bg-amber-500'

  return (
    <div
      data-window-toolbar=""
      data-desktop-mode={isDesktop || undefined}
      className={cn(
        'flex shrink-0 items-center gap-1.5 overflow-x-auto border-b border-border-subtle bg-elevated px-2 text-xs text-fg-secondary',
        p.showTouchModeToggle ? 'min-h-11' : 'h-9',
      )}
    >
      {/* Connection status dot + codec/encoder pill */}
      <span
        data-window-status={p.locked ? 'locked' : p.conn}
        className="inline-flex shrink-0 items-center gap-1.5"
        title={p.locked ? 'Locked — resumes automatically on unlock' : caps ? `Encoder: ${caps.encoder} (${caps.platform})` : p.conn}
      >
        <span className={cn('size-2 rounded-full', dotColor)} aria-hidden />
        <span
          data-window-codec={p.codec}
          className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[11px] text-foreground"
          title={caps ? `Encoder: ${caps.encoder}` : undefined}
        >
          {codecPillLabel(p.codec, p.scale)}
        </span>
      </span>

      {/* Whole-desktop viewing/controlling/locked state badge */}
      {isDesktop && (
        <span
          data-desktop-control-state={p.locked ? 'locked' : desktopControlling ? 'controlling' : 'viewing'}
          className={cn(
            'shrink-0 rounded px-1.5 py-0.5 text-[11px] font-medium',
            p.locked || desktopControlling
              ? 'bg-amber-500/20 text-amber-600 dark:text-amber-300'
              : 'bg-layer-2 text-fg-tertiary',
          )}
        >
          {p.locked ? 'locked' : desktopControlling ? 'controlling' : 'viewing'}
        </span>
      )}

      {inPlace && (
        <span
          data-window-inplace=""
          className="shrink-0 rounded bg-layer-2 px-1.5 py-0.5 text-[11px] text-fg-tertiary"
          title="Streaming in place without a virtual display"
        >
          in-place
        </span>
      )}

      {!isDesktop && p.clamped && p.logicalW > 0 && p.logicalH > 0 && (
        <span
          data-window-clamped=""
          className="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 font-mono text-[11px] text-amber-600 tabular-nums dark:text-amber-400"
          title="Native window clamped the requested size"
        >
          {Math.round(p.logicalW)}×{Math.round(p.logicalH)} · clamped
        </span>
      )}

      <div className="ml-auto flex shrink-0 items-center gap-1">
        {/* Multi-monitor Display Picker (whole-desktop mode) */}
        {isDesktop && displays.length > 1 && p.onSelectDisplay && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                size="xs"
                variant="outline"
                data-desktop-display-picker=""
                title="Switch monitor"
              >
                <Monitor className="size-3" />
                <span className="max-w-32 truncate">
                  {activeDisplay ? activeDisplay.name : 'Display'}
                </span>
                <ChevronDown className="size-3 opacity-60" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {displays.map((d) => {
                const selected = d.id === activeDisplay?.id
                return (
                  <DropdownMenuItem
                    key={d.id}
                    data-desktop-display-option={d.id}
                    onSelect={() => p.onSelectDisplay?.(d.id)}
                  >
                    <Monitor className="mr-1.5 size-3.5 shrink-0 text-fg-secondary" />
                    <span className="min-w-0 flex-1 truncate">
                      {d.name}
                      {d.main ? ' (Primary)' : ''}
                    </span>
                    <span className="ml-2 font-mono text-[11px] text-fg-tertiary">
                      {Math.round(d.width)}×{Math.round(d.height)}
                    </span>
                    {selected && <span className="ml-1.5 text-xs text-primary">●</span>}
                  </DropdownMenuItem>
                )
              })}
            </DropdownMenuContent>
          </DropdownMenu>
        )}

        {/* Zoom reset pill when pinched zoomed */}
        {isDesktop && zoom > 1.01 && p.onResetZoom && (
          <Button
            size="xs"
            variant="secondary"
            data-desktop-zoom-reset=""
            onClick={p.onResetZoom}
            title="Reset zoom to fit"
          >
            <ZoomIn className="size-3" />
            {zoom.toFixed(1)}×
          </Button>
        )}

        {/* Wayland "Pick a window…" action */}
        {!isDesktop && p.showPickWindow && (
          <Button
            size="xs"
            variant="outline"
            data-window-pick=""
            onClick={p.onPickWindow}
            title="Choose a window via the system Wayland portal picker"
          >
            <AppWindow className="size-3" />
            Pick a window…
          </Button>
        )}

        {/* Whole-desktop explicit Take control / Hand back toggle vs single-window control mode */}
        {isDesktop ? (
          <Button
            size="xs"
            data-desktop-take-control={desktopControlling ? 'on' : 'off'}
            variant={desktopControlling ? 'default' : 'outline'}
            className={cn(
              desktopControlling &&
                'border-amber-500/50 bg-amber-500 text-neutral-950 hover:bg-amber-400',
            )}
            disabled={!p.desktopCanControl || p.conn !== 'connected'}
            aria-pressed={desktopControlling}
            title={
              p.desktopCanControl
                ? desktopControlling
                  ? 'Hand back control (return to view-only)'
                  : 'Take control of pointer and keyboard on this desktop'
                : 'Control is unavailable (view-only policy or missing input permission)'
            }
            onClick={p.onToggleDesktopControl}
          >
            {desktopControlling ? <Hand className="size-3" /> : <MousePointerClick className="size-3" />}
            {desktopControlling ? 'Hand back' : 'Take control'}
          </Button>
        ) : caps && !canBackground ? (
          <span
            data-window-hid-readonly=""
            title={HID_REQUIRED_TOOLTIP}
            className={cn(
              'inline-flex h-6 shrink-0 items-center gap-1 rounded-md border px-2 text-[11px] font-medium',
              p.sameMachine
                ? 'border-amber-500/40 bg-amber-500/15 text-amber-700 dark:text-amber-300'
                : 'border-border-subtle bg-layer-2 text-fg-tertiary',
            )}
          >
            <MousePointerClick className="size-3" />
            {p.sameMachine ? 'Seat cursor (HID)' : 'Take control (HID)'}
          </span>
        ) : (
          <span title={TAKE_CONTROL_TOOLTIP}>
            <Button
              size="xs"
              data-window-take-control={p.controlMode}
              variant={p.controlMode === 'hid' ? 'default' : 'outline'}
              className={cn(
                p.controlMode === 'hid' &&
                  'border-amber-500/50 bg-amber-500 text-neutral-950 hover:bg-amber-400',
              )}
              disabled={!canTakeControl || p.conn !== 'connected'}
              aria-pressed={p.controlMode === 'hid'}
              onClick={p.onToggleControlMode}
            >
              <MousePointerClick className="size-3" />
              Take control
            </Button>
          </span>
        )}

        {/* Sync size toggle (single-window only) */}
        {!isDesktop && (
          <span
            data-window-sync-wrap=""
            title={canResize ? (p.syncSize ? 'Sync pane size to window (on)' : 'Scale to fit (Sync size off)') : RESIZE_DISABLED_TOOLTIP}
          >
            <Button
              size="xs"
              variant={p.syncSize && canResize ? 'secondary' : 'ghost'}
              data-window-sync-size={canResize ? (p.syncSize ? 'on' : 'off') : 'disabled'}
              disabled={!canResize}
              aria-pressed={canResize && p.syncSize}
              aria-label="Sync size"
              onClick={p.onToggleSyncSize}
            >
              {p.syncSize && canResize ? <Maximize2 className="size-3" /> : <Minimize2 className="size-3" />}
              Sync size
            </Button>
          </span>
        )}

        {/* OS-appropriate Send Keys menu */}
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              size="icon-xs"
              variant="ghost"
              data-window-send-keys={platform}
              aria-label="Send keys"
              title={`Send keys (${platform})`}
              disabled={!p.interactive || p.conn !== 'connected'}
            >
              <Keyboard />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            {keys.map((item) => (
              <DropdownMenuItem
                key={item.chord}
                disabled={!p.interactive || p.conn !== 'connected'}
                onSelect={() => p.onSendChord(item.chord)}
              >
                {item.label}
              </DropdownMenuItem>
            ))}
          </DropdownMenuContent>
        </DropdownMenu>

        {/* Soft keyboard toggle for iOS / touch devices */}
        {p.showKeyboardToggle && (
          <Button
            size="icon-xs"
            variant={p.keyboardOpen ? 'secondary' : 'ghost'}
            data-window-soft-keyboard=""
            aria-label="Toggle keyboard"
            aria-pressed={p.keyboardOpen}
            title="Toggle keyboard"
            disabled={!p.interactive || p.conn !== 'connected'}
            onClick={p.onToggleKeyboard}
          >
            <Keyboard />
          </Button>
        )}

        {/* Touch mode: direct touch vs trackpad (touch-primary devices only) */}
        {p.showTouchModeToggle && (
          <Button
            size="icon-xs"
            variant={p.touchMode === 'trackpad' ? 'secondary' : 'ghost'}
            className="min-h-11 min-w-11"
            data-window-touch-mode={p.touchMode}
            aria-label="Trackpad mode"
            aria-pressed={p.touchMode === 'trackpad'}
            title="Trackpad: drag moves a cursor, tap clicks at the cursor"
            disabled={isDesktop && !p.interactive}
            onClick={p.onToggleTouchMode}
          >
            <MousePointer2 className="size-5" />
          </Button>
        )}

        {/* Pop out / Focus native window on host (single-window only) */}
        {!isDesktop && (
          <Button
            size="icon-xs"
            variant="ghost"
            data-window-popout-focus=""
            aria-label="Pop out and focus window"
            title="Pop out / Focus native window"
            disabled={!p.interactive || p.conn !== 'connected'}
            onClick={p.onPopOutFocus}
          >
            <ExternalLink />
          </Button>
        )}

        {/* Reconnect */}
        <Button
          size="icon-xs"
          variant="ghost"
          data-window-reconnect=""
          aria-label="Reconnect"
          title="Reconnect"
          onClick={p.onReconnect}
        >
          <RotateCcw />
        </Button>
      </div>
    </div>
  )
}

// ---------------------------------------------------------------------------
// Binary channel interface shared by native loopback WS and LinkWindowChannel
// ---------------------------------------------------------------------------

interface BinaryWindowSocket {
  readonly readyState: number
  binaryType: BinaryType
  onopen: ((ev: Event) => void) | null
  onmessage: ((ev: MessageEvent) => void) | null
  onerror: ((ev: Event) => void) | null
  onclose: ((ev: CloseEvent) => void) | null
  send(data: ArrayBuffer | ArrayBufferView<ArrayBuffer> | string): void
  close(code?: number, reason?: string): void
}

const RETRY_MS = [1000, 2000, 4000, 8000, 15000]
const MAX_CONSECUTIVE_FAILURES = 5
const LONG_PRESS_MS = 450
const LONG_PRESS_MOVE_PX = 12
const DOUBLE_TAP_MS = 320
const DOUBLE_TAP_DIST_PX = 24

/** Per device; `direct` taps where the finger lands, `trackpad` drives a virtual cursor (`trackpadGestures`). */
export type TouchMode = 'direct' | 'trackpad'
const TOUCH_MODE_KEY = 'theuth.window.touchMode'
/** Activations closer than this are one (the first frame and the pane press arrive together). */
const FOCUS_GUARD_MS = 300

function readTouchMode(): TouchMode {
  try {
    return localStorage.getItem(TOUCH_MODE_KEY) === 'trackpad' ? 'trackpad' : 'direct'
  } catch {
    return 'direct'
  }
}

function writeTouchMode(mode: TouchMode): void {
  try {
    localStorage.setItem(TOUCH_MODE_KEY, mode)
  } catch {
    // Storage blocked or full: the choice lasts for this session only.
  }
}

function mouseButtonOf(button: number): MouseButton {
  if (button === 1) return 'middle'
  if (button === 2) return 'right'
  return 'left'
}

function modifiersOf(e: { shiftKey: boolean; ctrlKey: boolean; altKey: boolean; metaKey: boolean }): KeyModifiers {
  return { shift: e.shiftKey, ctrl: e.ctrlKey, alt: e.altKey, meta: e.metaKey }
}

// ---------------------------------------------------------------------------
// Main `WindowViewer` component
// ---------------------------------------------------------------------------

export interface WindowViewerProps {
  windowId: string
  title?: string
  app?: string
  engine?: string
  interactive?: boolean
  preferHevc?: boolean
  onTitleChange?: (title: string) => void
  /** This window's pane is the one the user is in: opening/activating it focuses the host window and parks its pointer in it. */
  active?: boolean
}

export function WindowViewer({
  windowId: initialWindowId,
  title: initialTitle,
  app: _initialApp,
  engine,
  interactive: propInteractive = true,
  preferHevc = false,
  onTitleChange,
  active = true,
}: WindowViewerProps) {
  const client = useConnection((s) => s.client)
  const isMobile = useIsMobile()
  const needsTouchKeys = useNeedsTerminalKeys()

  const [activeWindowId, setActiveWindowId] = useState(initialWindowId)
  const resolvedWindowIdRef = useRef(initialWindowId)
  const clickTrackerRef = useRef<ClickTracker>(createClickTracker())
  const isDesktopView = isDesktopWindowId(activeWindowId)
  const [desktopTakingControl, setDesktopTakingControl] = useState(false)
  const [displays, setDisplays] = useState<DisplayDescriptor[]>([])
  const [zoomState, setZoomState] = useState<{ zoom: number; panX: number; panY: number }>({
    zoom: 1,
    panX: 0,
    panY: 0,
  })
  const zoomStateRef = useRef(zoomState)
  zoomStateRef.current = zoomState

  useEffect(() => {
    setActiveWindowId(initialWindowId)
    resolvedWindowIdRef.current = initialWindowId
    clickTrackerRef.current.reset()
    firstFrameRef.current = false
    setFirstFrame(false)
    setDesktopTakingControl(false)
    setZoomState({ zoom: 1, panX: 0, panY: 0 })
  }, [initialWindowId])

  const [conn, setConn] = useState<WindowConnState>('connecting')
  const [attempt, setAttempt] = useState(0)
  const [forceJpeg, setForceJpeg] = useState(false)
  const [bannerError, setBannerError] = useState<{ message: string; recoverable: boolean } | null>(null)
  const [sessionLocked, setSessionLocked] = useState<string | null>(null)
  const [closedReason, setClosedReason] = useState<string | null>(null)

  const [codec, setCodec] = useState<CodecKind>('avc1')
  const [scale, setScale] = useState(1)
  const [logicalW, setLogicalW] = useState(0)
  const [logicalH, setLogicalH] = useState(0)
  const [clamped, setClamped] = useState(false)
  const [interactive, setInteractive] = useState(propInteractive)
  const [controlMode, setControlMode] = useState<ControlMode>('pid')
  const [degradedInplace, setDegradedInplace] = useState(false)
  const [capabilities, setCapabilities] = useState<WindowCapabilities | null>(null)
  const [syncSize, setSyncSize] = useState(() => !isMobile)
  const [keyboardOpen, setKeyboardOpen] = useState(false)
  const [stickyMod, setStickyMod] = useState<{ primary: boolean; alt: boolean }>({ primary: false, alt: false })
  const [emptyWaylandList, setEmptyWaylandList] = useState(false)
  const touchPrimary = usePointerCoarse() || isMobileShell()
  const [storedTouchMode, setTouchMode] = useState<TouchMode>(readTouchMode)
  // A mouse device never runs trackpad mode, whatever an earlier session stored.
  const touchMode: TouchMode = touchPrimary ? storedTouchMode : 'direct'
  const [cursor, setCursor] = useState({ x: 0.5, y: 0.5 })
  const [, setLayoutTick] = useState(0)
  const [firstFrame, setFirstFrame] = useState(false)
  const firstFrameRef = useRef(false)

  const containerRef = useRef<HTMLDivElement | null>(null)
  const canvasRef = useRef<HTMLCanvasElement | null>(null)
  const softInputRef = useRef<HTMLInputElement | null>(null)
  const socketRef = useRef<BinaryWindowSocket | null>(null)
  const streamIdRef = useRef<string | null>(null)
  const seqRef = useRef(1)
  const consecutiveFailuresRef = useRef(0)

  const logicalSizeRef = useRef({ w: 0, h: 0 })
  logicalSizeRef.current = { w: logicalW, h: logicalH }
  const decodedSizeRef = useRef({ w: 0, h: 0 })
  // Whole-desktop mode starts in view-only mode; zero input is sent until Take control is toggled.
  const effectiveInteractive =
    sessionLocked !== null ? false : isDesktopView ? interactive && desktopTakingControl : interactive
  const resizeCapRef = useRef(false)
  resizeCapRef.current = Boolean(
    !isDesktopView && capabilities?.resize && syncSize && conn === 'connected' && effectiveInteractive,
  )

  const rpc = useMemo(() => (client ? windowRpc(client) : null), [client])
  const sameMachine = Boolean(client?.loopback && !engine)

  // Fetch attached displays for the multi-monitor Display Picker in whole-desktop mode.
  useEffect(() => {
    if (!isDesktopView || !rpc) {
      setDisplays([])
      return
    }
    let cancelled = false
    void rpc
      .desktopStatus(engine ?? null, false)
      .then((status) => {
        if (!cancelled) setDisplays(status.displays ?? [])
      })
      .catch(() => undefined)
    return () => {
      cancelled = true
    }
  }, [isDesktopView, rpc, engine, attempt])

  const sendControl = useCallback((msg: ClientControlMsg): boolean => {
    const sock = socketRef.current
    if (!sock || sock.readyState !== 1) return false
    try {
      sock.send(encodeClientControlFrame(msg, seqRef.current++))
      return true
    } catch {
      return false
    }
  }, [])

  const sendInput = useCallback(
    (event: WindowInputEvent) => {
      if (!effectiveInteractive) return
      if (!sendControl({ op: 'input', event }) && rpc) {
        void rpc.windowInput(resolvedWindowIdRef.current, event, engine ?? null).catch(() => undefined)
      }
    },
    [effectiveInteractive, sendControl, rpc, engine],
  )

  const applyOpenReply = useCallback(
    (reply: WindowOpenReply) => {
      streamIdRef.current = reply.stream_id
      if (typeof reply.window_id === 'string' && reply.window_id.trim() !== '') {
        resolvedWindowIdRef.current = reply.window_id.trim()
      }
      setCodec(reply.codec)
      setScale(reply.scale)
      setLogicalW(reply.logical_w)
      setLogicalH(reply.logical_h)
      setClamped(false)
      setInteractive(propInteractive && reply.interactive)
      setControlMode(reply.capabilities.background_input ? reply.control_mode : 'hid')
      setDegradedInplace(reply.degraded_inplace)
      setCapabilities(reply.capabilities)
      setBannerError(null)
      setSessionLocked(null)
      setClosedReason(null)
      if (reply.title) onTitleChange?.(reply.title)
    },
    [propInteractive, onTitleChange],
  )

  const applyGeometry = useCallback(
    (g: GeometryPayload) => {
      if (typeof g.window_id === 'string' && g.window_id.trim() !== '') {
        resolvedWindowIdRef.current = g.window_id.trim()
      }
      setLogicalW(g.logical_w)
      setLogicalH(g.logical_h)
      setScale(g.scale)
      setClamped(g.clamped)
      setControlMode(g.capabilities.background_input ? g.control_mode : 'hid')
      setDegradedInplace(g.degraded_inplace)
      setCapabilities(g.capabilities)
      if (g.title) onTitleChange?.(g.title)
    },
    [onTitleChange],
  )

  // Check if Wayland `window_list` is empty when opening via `wl-pick` or on a Wayland host.
  useEffect(() => {
    if (!rpc || capabilities?.platform !== 'linux-wayland') return
    let cancelled = false
    void rpc
      .windowList(null, engine ?? null)
      .then((list) => {
        if (!cancelled) setEmptyWaylandList(list.length === 0)
      })
      .catch(() => undefined)
    return () => {
      cancelled = true
    }
  }, [rpc, capabilities?.platform, engine])

  // Binary channel + WebCodecs decoder lifecycle (§3.7, §4.2).
  useEffect(() => {
    if (!client) return
    let dead = false
    let retryTimer: ReturnType<typeof setTimeout> | undefined
    let sock: BinaryWindowSocket | null = null
    let decoder: WindowVideoDecoder | null = null
    let openedStreamId: string | null = null
    let connected = false

    setConn(consecutiveFailuresRef.current === 0 ? 'connecting' : 'reconnecting')
    setSessionLocked(null)
    setClosedReason(null)

    const isRemote = !client.loopback || Boolean(engine)
    const scheduleReconnect = (reason: string, permanent: boolean) => {
      if (dead) return
      if (permanent) {
        setBannerError({ message: reason, recoverable: false })
        setConn('failed')
        return
      }
      if (!connected) {
        consecutiveFailuresRef.current += 1
        if (consecutiveFailuresRef.current >= MAX_CONSECUTIVE_FAILURES) {
          setBannerError({ message: reason, recoverable: false })
          setConn('failed')
          return
        }
      } else {
        consecutiveFailuresRef.current = 0
      }
      setBannerError({ message: reason, recoverable: true })
      setConn('reconnecting')
      const idx = Math.min(Math.max(0, consecutiveFailuresRef.current - 1), RETRY_MS.length - 1)
      retryTimer = setTimeout(() => setAttempt((n) => n + 1), RETRY_MS[idx])
    }

    const start = async () => {
      resolvedWindowIdRef.current = activeWindowId
      decodedSizeRef.current = { w: 0, h: 0 }
      const codecs: CodecKind[] = forceJpeg
        ? ['jpeg']
        : await probeCodecs({ preferHevc: preferHevc || isRemote })
      if (dead) return

      const req: WindowOpenReq = {
        window_id: activeWindowId,
        engine: engine ?? null,
        codecs,
        prefer_hevc: !forceJpeg && (preferHevc || isRemote),
        max_edge: isRemote ? 1440 : 2560,
        fps: isRemote ? 30 : 60,
        scale: isRemote ? 1 : 2,
      }

      const canvas = canvasRef.current
      if (canvas) {
        decoder = new WindowVideoDecoder({
          canvas,
          onDimensions: (w, h) => {
            decodedSizeRef.current = { w, h }
          },
          onRequestIdr: () => {
            if (!sendControl({ op: 'request_idr' }) && rpc) {
              void rpc.windowRequestIdr(resolvedWindowIdRef.current, engine ?? null).catch(() => undefined)
            }
          },
          onFallbackToJpeg: () => {
            if (dead) return
            setForceJpeg(true)
            consecutiveFailuresRef.current = 0
            setAttempt((n) => n + 1)
          },
        })
      }

      const attachHandlers = (ch: BinaryWindowSocket, linkChannel?: LinkWindowChannel) => {
        sock = ch
        socketRef.current = ch
        ch.binaryType = 'arraybuffer'
        ch.onopen = () => {
          if (dead) return
          connected = true
          consecutiveFailuresRef.current = 0
          setConn('connected')
          setBannerError(null)
          if (linkChannel?.openReply) {
            openedStreamId = linkChannel.openReply.stream_id
            applyOpenReply(linkChannel.openReply)
          }
        }
        ch.onmessage = (ev: MessageEvent) => {
          if (dead || !(ev.data instanceof ArrayBuffer)) return
          let frame
          try {
            frame = decodeWindowFrame(ev.data)
          } catch {
            return
          }
          switch (frame.header.frameType) {
            case FrameType.VideoConfig:
              decoder?.handleFrame(frame)
              break
            case FrameType.VideoKey:
            case FrameType.VideoDelta:
            case FrameType.JpegFrame:
              setSessionLocked(null)
              setBannerError((prev) => (prev?.recoverable ? null : prev))
              setCodec(
                frame.header.frameType === FrameType.JpegFrame
                  ? 'jpeg'
                  : (frame.header.flags & FrameFlags.CODEC_HEVC) !== 0
                    ? 'hvc1'
                    : 'avc1',
              )
              if (frame.header.logicalW > 0 && frame.header.logicalH > 0) {
                setLogicalW(frame.header.logicalW)
                setLogicalH(frame.header.logicalH)
              }
              if (!firstFrameRef.current) {
                firstFrameRef.current = true
                setFirstFrame(true)
              }
              decoder?.handleFrame(frame)
              break
            case FrameType.Geometry:
              try {
                applyGeometry(decodeGeometryPayload(frame.payload))
              } catch {
                // Ignore malformed geometry payload.
              }
              break
            case FrameType.Closed:
              try {
                const payload = decodeClosedPayload(frame.payload)
                setClosedReason(payload.reason)
              } catch {
                setClosedReason('window_closed')
              }
              setSessionLocked(null)
              setDesktopTakingControl(false)
              setConn('closed')
              dead = true
              ch.close(1000)
              break
            case FrameType.Error:
              try {
                const err = decodeErrorPayload(frame.payload)
                if (isSessionLockedError(err)) {
                  setSessionLocked(err.message)
                  setDesktopTakingControl(false)
                  setBannerError(null)
                } else {
                  setBannerError(err)
                  if (!err.recoverable) {
                    setSessionLocked(null)
                    setConn('failed')
                    dead = true
                    ch.close(1000)
                  }
                }
              } catch {
                // Ignore malformed error payload.
              }
              break
            default:
              break
          }
        }
        ch.onclose = () => {
          if (dead) return
          socketRef.current = null
          const failure = linkChannel?.failure ?? null
          scheduleReconnect(
            failure?.reason ?? 'Window stream disconnected',
            Boolean(failure?.permanent),
          )
        }
      }

      if (client.loopback) {
        if (!rpc) return
        let reply: WindowOpenReply
        try {
          reply = await rpc.windowOpen(req)
        } catch (e) {
          scheduleReconnect(e instanceof Error ? e.message : String(e), true)
          return
        }
        if (dead) {
          void rpc.windowClose(reply.stream_id, engine ?? null).catch(() => undefined)
          return
        }
        openedStreamId = reply.stream_id
        applyOpenReply(reply)
        if (!reply.ws_url) {
          scheduleReconnect('Engine did not provide a loopback stream URL', true)
          return
        }
        try {
          const ws = new WebSocket(reply.ws_url)
          attachHandlers(ws)
        } catch (e) {
          scheduleReconnect(e instanceof Error ? e.message : 'Failed to open window WebSocket', false)
        }
      } else if (client.linkEngine) {
        const ch = new LinkWindowChannel(client.linkEngine, req, {
          onReply: (reply) => {
            if (dead) return
            openedStreamId = reply.stream_id
            applyOpenReply(reply)
          },
        })
        attachHandlers(ch, ch)
      } else {
        scheduleReconnect('No binary transport available for window streaming', true)
      }
    }

    void start()

    return () => {
      dead = true
      if (retryTimer !== undefined) clearTimeout(retryTimer)
      decoder?.destroy()
      decoder = null
      if (sock) {
        sock.onopen = sock.onmessage = sock.onerror = sock.onclose = null
        try {
          sock.close(1000)
        } catch {
          // Ignore close errors.
        }
      }
      if (socketRef.current === sock) socketRef.current = null
      if (openedStreamId && client.loopback && rpc) {
        void rpc.windowClose(openedStreamId, engine ?? null).catch(() => undefined)
      }
    }
  }, [client, rpc, activeWindowId, engine, preferHevc, forceJpeg, attempt, applyOpenReply, applyGeometry, sendControl])

  // Pane ResizeObserver gated strictly by `isVisibleHost` + `capabilities.resize` + `syncSize` (§4.2).
  const resizeSchedulerRef = useRef<ResizeScheduler | null>(null)
  useEffect(() => {
    const el = containerRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const scheduler = createResizeScheduler({
      isVisible: () => isVisibleHost(el),
      canResize: () => resizeCapRef.current,
      initialWidth: logicalSizeRef.current.w,
      initialHeight: logicalSizeRef.current.h,
      onResize: (width, height) => {
        if (!sendControl({ op: 'resize', width, height }) && rpc) {
          void rpc
            .windowResize(resolvedWindowIdRef.current, width, height, engine ?? null)
            .then((res) => {
              setLogicalW(res.actual_w)
              setLogicalH(res.actual_h)
              setClamped(res.clamped)
              scheduler.syncActual(res.actual_w, res.actual_h)
            })
            .catch(() => undefined)
        }
      },
    })
    resizeSchedulerRef.current = scheduler
    const ro = new ResizeObserver((entries) => {
      const entry = entries[0]
      if (!entry) return
      scheduler.observe(entry.contentRect.width, entry.contentRect.height)
    })
    ro.observe(el)
    return () => {
      ro.disconnect()
      scheduler.cancel()
      if (resizeSchedulerRef.current === scheduler) resizeSchedulerRef.current = null
    }
  }, [activeWindowId, engine, rpc, sendControl])

  useEffect(() => {
    resizeSchedulerRef.current?.syncActual(logicalW, logicalH)
  }, [logicalW, logicalH])

  // Pointer move 60 Hz throttling + wheel delta coalescing per animation frame (§4.2).
  const pendingMoveRef = useRef<{ x: number; y: number } | null>(null)
  const moveRafRef = useRef<number | null>(null)
  const pendingWheelRef = useRef<{ x: number; y: number; dx: number; dy: number; pixel_delta: boolean; modifiers: KeyModifiers } | null>(null)
  const wheelRafRef = useRef<number | null>(null)

  // Focus lost / pointer left or cancelled: drop the scheduled move frame and its coordinates.
  const dropPendingMove = useCallback(() => {
    pendingMoveRef.current = null
    if (moveRafRef.current !== null) {
      cancelAnimationFrame(moveRafRef.current)
      moveRafRef.current = null
    }
  }, [])
  const moveGate = useMoveGate(containerRef, dropPendingMove)

  useEffect(() => {
    return () => {
      if (moveRafRef.current !== null) cancelAnimationFrame(moveRafRef.current)
      if (wheelRafRef.current !== null) cancelAnimationFrame(wheelRafRef.current)
    }
  }, [])

  const projectPointer = useCallback((clientX: number, clientY: number): { x: number; y: number } | null => {
    const el = canvasRef.current ?? containerRef.current
    if (!el) return null
    const rect = el.getBoundingClientRect()
    const { w, h } = logicalSizeRef.current
    const { w: cw, h: ch } = decodedSizeRef.current
    return mapClientPointToWindow(clientX, clientY, rect, w, h, cw > 0 ? cw : w, ch > 0 ? ch : h)
  }, [])

  // Trackpad touch mode: the virtual cursor and gesture machine (`trackpadGestures`), fed by the touch handlers below.
  const trackpadRef = useRef<Trackpad | null>(null)
  trackpadRef.current ??= createTrackpad({
    bounds: () => logicalSizeRef.current,
    pointsPerPx: () => {
      const el = canvasRef.current ?? containerRef.current
      const { w, h } = logicalSizeRef.current
      if (!el || w <= 0) return 1
      const r = el.getBoundingClientRect()
      const { w: cw, h: ch } = decodedSizeRef.current
      const { drawW } = computeLetterboxRect(r.width, r.height, cw > 0 ? cw : w, ch > 0 ? ch : h)
      return drawW > 0 ? w / drawW : 1
    },
  })
  const trackpadTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)

  const runTrackpad = useCallback(
    function run(actions: TrackpadAction[]) {
      const tp = trackpadRef.current
      if (!tp) return
      const modifiers: KeyModifiers = { shift: false, ctrl: false, alt: false, meta: false }
      for (const a of actions) {
        if (a.kind === 'move') sendInput({ kind: 'move', x: a.x, y: a.y })
        else if (a.kind === 'scroll') sendInput({ kind: 'scroll', x: a.x, y: a.y, dx: a.dx, dy: a.dy, pixel_delta: true, modifiers })
        else sendInput({ kind: a.kind, x: a.x, y: a.y, button: a.button, click_count: a.click_count, modifiers })
      }
      const c = tp.cursor()
      setCursor((prev) => (prev.x === c.x && prev.y === c.y ? prev : c))
      clearTimeout(trackpadTimerRef.current)
      trackpadTimerRef.current = undefined
      const deadline = tp.nextDeadline()
      if (deadline !== null) {
        trackpadTimerRef.current = setTimeout(() => {
          trackpadTimerRef.current = undefined
          run(tp.tick(Date.now()))
        }, Math.max(0, deadline - Date.now()))
      }
    },
    [sendInput],
  )
  const runTrackpadRef = useRef(runTrackpad)
  runTrackpadRef.current = runTrackpad

  // Leaving trackpad mode (or unmounting) drops the gesture state and releases a held drag.
  useEffect(() => {
    if (touchMode !== 'trackpad') return
    return () => runTrackpadRef.current(trackpadRef.current?.reset() ?? [])
  }, [touchMode])

  // The cursor is positioned in px over the painted content: re-measure when the surface resizes.
  useEffect(() => {
    const el = containerRef.current
    if (touchMode !== 'trackpad' || !el || typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(() => setLayoutTick((n) => n + 1))
    ro.observe(el)
    return () => ro.disconnect()
  }, [touchMode])

  // Open / activate: ask the host to focus the window AND put its pointer where the trackpad cursor is (window centre
  // for direct touch). Once the first frame has arrived and the pane is the active one; at most once per activation.
  const lastFocusAtRef = useRef(-Infinity)
  const requestFocus = useCallback(() => {
    if (!effectiveInteractive || isDesktopView) return
    const now = Date.now()
    if (now - lastFocusAtRef.current < FOCUS_GUARD_MS) return
    lastFocusAtRef.current = now
    const c = touchMode === 'trackpad' && trackpadRef.current ? trackpadRef.current.cursor() : { x: 0.5, y: 0.5 }
    const warp_to = { x: Math.round(c.x * 1e4) / 1e4, y: Math.round(c.y * 1e4) / 1e4 }
    if (sendControl({ op: 'focus', pop_out: false, warp_to })) return
    // The unary `window_focus` RPC has no pointer position: the fallback focuses without warp_to.
    if (rpc) void rpc.windowFocus(resolvedWindowIdRef.current, false, engine ?? null).catch(() => undefined)
  }, [effectiveInteractive, isDesktopView, touchMode, sendControl, rpc, engine])
  const requestFocusRef = useRef(requestFocus)
  requestFocusRef.current = requestFocus
  useEffect(() => {
    if (active && firstFrame) requestFocusRef.current()
  }, [active, firstFrame])

  const handlePointerMove = useCallback(
    (e: ReactPointerEvent<HTMLDivElement>) => {
      if (!effectiveInteractive || e.pointerType === 'touch') return
      if (!moveGate.allowMove(e.target)) return
      const pt = projectPointer(e.clientX, e.clientY)
      if (!pt) return
      pendingMoveRef.current = pt
      if (moveRafRef.current === null) {
        moveRafRef.current = requestAnimationFrame(() => {
          moveRafRef.current = null
          const next = pendingMoveRef.current
          pendingMoveRef.current = null
          if (next) sendInput({ kind: 'move', x: next.x, y: next.y })
        })
      }
    },
    [effectiveInteractive, projectPointer, sendInput, moveGate],
  )

  const handlePointerDown = useCallback(
    (e: ReactPointerEvent<HTMLDivElement>) => {
      if (!effectiveInteractive || e.pointerType === 'touch') return
      const pt = projectPointer(e.clientX, e.clientY)
      if (!pt) return
      containerRef.current?.focus({ preventScroll: true })
      // Capture keeps a drag's moves (and its release) coming even when the pointer leaves the surface.
      try {
        e.currentTarget.setPointerCapture?.(e.pointerId)
      } catch {
        /* pointer already gone */
      }
      moveGate.beginDrag()
      const button = mouseButtonOf(e.button)
      const clickCount = clickTrackerRef.current.onPointerDown(button, e.clientX, e.clientY, Date.now(), e.detail)
      sendInput({
        kind: 'mouse_down',
        x: pt.x,
        y: pt.y,
        button,
        click_count: clickCount,
        modifiers: modifiersOf(e),
      })
    },
    [effectiveInteractive, projectPointer, sendInput],
  )

  const handlePointerUp = useCallback(
    (e: ReactPointerEvent<HTMLDivElement>) => {
      if (!effectiveInteractive || e.pointerType === 'touch') return
      moveGate.endDrag()
      const button = mouseButtonOf(e.button)
      const clickCount = clickTrackerRef.current.onPointerUp(button, e.detail)
      const pt = projectPointer(e.clientX, e.clientY)
      if (!pt) return
      sendInput({
        kind: 'mouse_up',
        x: pt.x,
        y: pt.y,
        button,
        click_count: clickCount,
        modifiers: modifiersOf(e),
      })
    },
    [effectiveInteractive, projectPointer, sendInput, moveGate],
  )

  // Non-passive native wheel listener so `preventDefault()` suppresses host/page scrolling (§4.2).
  useEffect(() => {
    const el = containerRef.current
    if (!el) return
    const onWheel = (e: WheelEvent) => {
      if (!effectiveInteractive) return
      const pt = projectPointer(e.clientX, e.clientY)
      if (!pt) return
      e.preventDefault()
      const pixelDelta = e.deltaMode === 0
      const cur = pendingWheelRef.current
      if (cur && cur.pixel_delta === pixelDelta) {
        cur.x = pt.x
        cur.y = pt.y
        cur.dx += e.deltaX
        cur.dy += e.deltaY
      } else {
        pendingWheelRef.current = {
          x: pt.x,
          y: pt.y,
          dx: e.deltaX,
          dy: e.deltaY,
          pixel_delta: pixelDelta,
          modifiers: modifiersOf(e),
        }
      }
      if (wheelRafRef.current === null) {
        wheelRafRef.current = requestAnimationFrame(() => {
          wheelRafRef.current = null
          const w = pendingWheelRef.current
          pendingWheelRef.current = null
          if (w) {
            sendInput({
              kind: 'scroll',
              x: w.x,
              y: w.y,
              dx: w.dx,
              dy: w.dy,
              pixel_delta: w.pixel_delta,
              modifiers: w.modifiers,
            })
          }
        })
      }
    }
    el.addEventListener('wheel', onWheel, { passive: false })
    return () => {
      el.removeEventListener('wheel', onWheel)
    }
  }, [effectiveInteractive, projectPointer, sendInput])

  // Desktop keyboard input
  const handleKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLDivElement>) => {
      if (!effectiveInteractive) return
      if (e.target === softInputRef.current) return
      e.preventDefault()
      sendInput({
        kind: 'key_down',
        dom_code: e.code,
        text: e.key.length === 1 ? e.key : null,
        modifiers: modifiersOf(e),
        repeat: e.repeat,
      })
    },
    [effectiveInteractive, sendInput],
  )

  const handleKeyUp = useCallback(
    (e: ReactKeyboardEvent<HTMLDivElement>) => {
      if (!effectiveInteractive) return
      if (e.target === softInputRef.current) return
      e.preventDefault()
      sendInput({
        kind: 'key_up',
        dom_code: e.code,
        modifiers: modifiersOf(e),
      })
    },
    [effectiveInteractive, sendInput],
  )

  // iOS / touch gestures (§4.2). Direct mode: single tap, double tap, 450 ms long-press right click, 2-finger scroll.
  // Trackpad mode: the same touch events feed `trackpadGestures` (the cursor moves relatively, taps click at the cursor).
  const touchStateRef = useRef<{
    startX: number
    startY: number
    moved: boolean
    longPressFired: boolean
    longPressTimer: ReturnType<typeof setTimeout> | null
    twoFinger: boolean
    lastTwoX: number
    lastTwoY: number
    lastTapAt: number
    lastTapX: number
    lastTapY: number
    /** A two-finger gesture ended less than `SCROLL_SUPPRESS_MS` ago: taps are lift jitter, not clicks. */
    suppressUntil: number
    suppressed: boolean
  }>({
    startX: 0,
    startY: 0,
    moved: false,
    longPressFired: false,
    longPressTimer: null,
    twoFinger: false,
    lastTwoX: 0,
    lastTwoY: 0,
    lastTapAt: 0,
    lastTapX: 0,
    lastTapY: 0,
    suppressUntil: 0,
    suppressed: false,
  })

  const clearLongPress = () => {
    const st = touchStateRef.current
    if (st.longPressTimer !== null) {
      clearTimeout(st.longPressTimer)
      st.longPressTimer = null
    }
  }

  const feedTrackpad = useCallback(
    (list: ArrayLike<{ identifier: number; clientX: number; clientY: number }>, type: PointerSample['type']) => {
      const tp = trackpadRef.current
      if (!tp) return
      const t = Date.now()
      const actions: TrackpadAction[] = []
      for (let i = 0; i < list.length; i++) {
        const f = list[i]!
        actions.push(...tp.feed({ id: f.identifier, x: f.clientX, y: f.clientY, t, type }))
      }
      runTrackpad(actions)
    },
    [runTrackpad],
  )

  // Pinch-zoom & pan state for whole-desktop viewing on phone/touch screens (1×..4×).
  const pinchStateRef = useRef<{
    pinching: boolean
    startDist: number
    startZoom: number
    lastMidX: number
    lastMidY: number
    panning: boolean
    lastPanX: number
    lastPanY: number
  }>({
    pinching: false,
    startDist: 0,
    startZoom: 1,
    lastMidX: 0,
    lastMidY: 0,
    panning: false,
    lastPanX: 0,
    lastPanY: 0,
  })

  const clampPan = useCallback((panX: number, panY: number, zoom: number) => {
    if (zoom <= 1) return { panX: 0, panY: 0 }
    const el = containerRef.current
    const maxX = el ? ((zoom - 1) * el.clientWidth) / 2 : 0
    const maxY = el ? ((zoom - 1) * el.clientHeight) / 2 : 0
    return {
      panX: Math.max(-maxX, Math.min(maxX, panX)),
      panY: Math.max(-maxY, Math.min(maxY, panY)),
    }
  }, [])

  const handleTouchStart = useCallback(
    (e: ReactTouchEvent<HTMLDivElement>) => {
      // Whole-desktop pinch-zoom & pan (always active while viewing, and 2-finger pinch in desktop mode).
      if (isDesktopView) {
        const ps = pinchStateRef.current
        if (e.touches.length === 2) {
          clearLongPress()
          const t0 = e.touches[0]!
          const t1 = e.touches[1]!
          ps.pinching = true
          ps.panning = false
          ps.startDist = Math.max(1, Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY))
          ps.startZoom = zoomStateRef.current.zoom
          ps.lastMidX = (t0.clientX + t1.clientX) / 2
          ps.lastMidY = (t0.clientY + t1.clientY) / 2
          return
        }
        if (!effectiveInteractive) {
          if (e.touches.length === 1 && zoomStateRef.current.zoom > 1.01) {
            const t = e.touches[0]!
            ps.panning = true
            ps.lastPanX = t.clientX
            ps.lastPanY = t.clientY
          }
          return
        }
      }
      if (!effectiveInteractive) return
      if (touchMode === 'trackpad') return feedTrackpad(e.changedTouches, 'down')
      const st = touchStateRef.current
      clearLongPress()
      if (e.touches.length === 2) {
        st.twoFinger = true
        st.moved = true
        const t0 = e.touches[0]!
        const t1 = e.touches[1]!
        st.lastTwoX = (t0.clientX + t1.clientX) / 2
        st.lastTwoY = (t0.clientY + t1.clientY) / 2
        return
      }
      if (e.touches.length === 1) {
        const t = e.touches[0]!
        st.twoFinger = false
        st.moved = false
        st.longPressFired = false
        st.suppressed = Date.now() < st.suppressUntil
        st.startX = t.clientX
        st.startY = t.clientY
        const pt = projectPointer(t.clientX, t.clientY)
        if (pt) {
          st.longPressTimer = setTimeout(() => {
            st.longPressTimer = null
            st.longPressFired = true
            const mods: KeyModifiers = { shift: false, ctrl: false, alt: false, meta: false }
            sendInput({ kind: 'mouse_down', x: pt.x, y: pt.y, button: 'right', click_count: 1, modifiers: mods })
            sendInput({ kind: 'mouse_up', x: pt.x, y: pt.y, button: 'right', click_count: 1, modifiers: mods })
          }, LONG_PRESS_MS)
        }
      }
    },
    [isDesktopView, effectiveInteractive, touchMode, feedTrackpad, projectPointer, sendInput],
  )

  const handleTouchMove = useCallback(
    (e: ReactTouchEvent<HTMLDivElement>) => {
      if (isDesktopView) {
        const ps = pinchStateRef.current
        if (ps.pinching && e.touches.length === 2) {
          e.preventDefault()
          const t0 = e.touches[0]!
          const t1 = e.touches[1]!
          const dist = Math.max(1, Math.hypot(t1.clientX - t0.clientX, t1.clientY - t0.clientY))
          const midX = (t0.clientX + t1.clientX) / 2
          const midY = (t0.clientY + t1.clientY) / 2
          const nextZoom = Math.max(1, Math.min(4, ps.startZoom * (dist / ps.startDist)))
          const dx = midX - ps.lastMidX
          const dy = midY - ps.lastMidY
          ps.lastMidX = midX
          ps.lastMidY = midY
          const clampedPan = clampPan(zoomStateRef.current.panX + dx, zoomStateRef.current.panY + dy, nextZoom)
          setZoomState({ zoom: nextZoom, panX: clampedPan.panX, panY: clampedPan.panY })
          return
        }
        if (!effectiveInteractive) {
          if (ps.panning && e.touches.length === 1 && zoomStateRef.current.zoom > 1.01) {
            e.preventDefault()
            const t = e.touches[0]!
            const dx = t.clientX - ps.lastPanX
            const dy = t.clientY - ps.lastPanY
            ps.lastPanX = t.clientX
            ps.lastPanY = t.clientY
            const clampedPan = clampPan(
              zoomStateRef.current.panX + dx,
              zoomStateRef.current.panY + dy,
              zoomStateRef.current.zoom,
            )
            setZoomState({ zoom: zoomStateRef.current.zoom, panX: clampedPan.panX, panY: clampedPan.panY })
          }
          return
        }
      }
      if (!effectiveInteractive) return
      if (touchMode === 'trackpad') return feedTrackpad(e.changedTouches, 'move')
      const st = touchStateRef.current
      if (e.touches.length === 2 && st.twoFinger) {
        e.preventDefault()
        const t0 = e.touches[0]!
        const t1 = e.touches[1]!
        const cx = (t0.clientX + t1.clientX) / 2
        const cy = (t0.clientY + t1.clientY) / 2
        const dx = st.lastTwoX - cx
        const dy = st.lastTwoY - cy
        st.lastTwoX = cx
        st.lastTwoY = cy
        const pt = projectPointer(cx, cy)
        if (pt && (dx !== 0 || dy !== 0)) {
          sendInput({
            kind: 'scroll',
            x: pt.x,
            y: pt.y,
            dx,
            dy,
            pixel_delta: true,
            modifiers: { shift: false, ctrl: false, alt: false, meta: false },
          })
        }
        return
      }
      if (e.touches.length === 1) {
        const t = e.touches[0]!
        if (Math.hypot(t.clientX - st.startX, t.clientY - st.startY) > LONG_PRESS_MOVE_PX) {
          st.moved = true
          clearLongPress()
        }
      }
    },
    [isDesktopView, effectiveInteractive, clampPan, touchMode, feedTrackpad, projectPointer, sendInput],
  )

  const handleTouchEnd = useCallback(
    (e: ReactTouchEvent<HTMLDivElement>) => {
      if (isDesktopView) {
        const ps = pinchStateRef.current
        if (ps.pinching || ps.panning) {
          if (e.touches.length < 2) ps.pinching = false
          if (e.touches.length === 0) ps.panning = false
          touchStateRef.current.suppressUntil = Date.now() + SCROLL_SUPPRESS_MS
          return
        }
        if (!effectiveInteractive) return
      }
      if (!effectiveInteractive) return
      if (touchMode === 'trackpad') return feedTrackpad(e.changedTouches, 'up')
      const st = touchStateRef.current
      clearLongPress()
      if (st.twoFinger) {
        if (e.touches.length === 0) {
          st.twoFinger = false
          st.suppressUntil = Date.now() + SCROLL_SUPPRESS_MS
        }
        return
      }
      if (st.moved || st.longPressFired || st.suppressed) return
      const t = e.changedTouches[0]
      if (!t) return
      const pt = projectPointer(t.clientX, t.clientY)
      if (!pt) return
      const now = Date.now()
      const isDouble =
        now - st.lastTapAt <= DOUBLE_TAP_MS &&
        Math.hypot(t.clientX - st.lastTapX, t.clientY - st.lastTapY) <= DOUBLE_TAP_DIST_PX
      st.lastTapAt = isDouble ? 0 : now
      st.lastTapX = t.clientX
      st.lastTapY = t.clientY
      const clickCount = isDouble ? 2 : 1
      const mods: KeyModifiers = { shift: false, ctrl: false, alt: false, meta: false }
      sendInput({ kind: 'mouse_down', x: pt.x, y: pt.y, button: 'left', click_count: clickCount, modifiers: mods })
      sendInput({ kind: 'mouse_up', x: pt.x, y: pt.y, button: 'left', click_count: clickCount, modifiers: mods })
    },
    [isDesktopView, effectiveInteractive, touchMode, feedTrackpad, projectPointer, sendInput],
  )

  // The OS took the touches (system gesture, alert): nothing may click, and a held drag is released.
  const handleTouchCancel = useCallback(
    (e: ReactTouchEvent<HTMLDivElement>) => {
      pinchStateRef.current.pinching = false
      pinchStateRef.current.panning = false
      if (touchMode === 'trackpad') return feedTrackpad(e.changedTouches, 'cancel')
      const st = touchStateRef.current
      clearLongPress()
      st.moved = true
      st.twoFinger = false
    },
    [touchMode, feedTrackpad],
  )

  // Header actions: prefer the open binary control channel first (bound to the server's
  // resolved window ID, including Wayland `wl-pick`), falling back to unary RPC with the
  // server-resolved window ID when the binary channel is not open.
  const handleToggleControlMode = useCallback(() => {
    if (!capabilities?.background_input || !capabilities.take_control || !interactive) return
    const next: ControlMode = controlMode === 'hid' ? 'pid' : 'hid'
    if (sendControl({ op: 'control_mode', mode: next })) {
      setControlMode(next)
      return
    }
    if (rpc) {
      void rpc
        .windowControlMode(resolvedWindowIdRef.current, next, engine ?? null)
        .then((res) => {
          setControlMode(res.mode)
          setDegradedInplace(res.degraded_inplace)
          setCapabilities(res.capabilities)
        })
        .catch(() => undefined)
    }
  }, [capabilities, interactive, controlMode, rpc, engine, sendControl])

  const handleSendChord = useCallback(
    (chord: string) => {
      sendInput({ kind: 'chord', chord })
    },
    [sendInput],
  )

  const handlePopOutFocus = useCallback(() => {
    if (!interactive) return
    if (sendControl({ op: 'focus', pop_out: true })) return
    if (rpc) {
      void rpc.windowFocus(resolvedWindowIdRef.current, true, engine ?? null).catch(() => undefined)
    }
  }, [interactive, rpc, engine, sendControl])

  const handlePickWindow = useCallback(() => {
    setActiveWindowId('wl-pick')
    resolvedWindowIdRef.current = 'wl-pick'
    clickTrackerRef.current.reset()
    firstFrameRef.current = false
    setFirstFrame(false)
    consecutiveFailuresRef.current = 0
    setClosedReason(null)
    setSessionLocked(null)
    setBannerError(null)
    setAttempt((n) => n + 1)
  }, [])

  const handleToggleTouchMode = useCallback(() => {
    setTouchMode((m) => {
      const next: TouchMode = m === 'trackpad' ? 'direct' : 'trackpad'
      writeTouchMode(next)
      return next
    })
  }, [])

  const handleToggleKeyboard = useCallback(() => {
    setKeyboardOpen((open) => {
      const next = !open
      if (next) {
        queueMicrotask(() => softInputRef.current?.focus())
      } else {
        softInputRef.current?.blur()
      }
      return next
    })
  }, [])

  const handleToggleDesktopControl = useCallback(() => {
    if (!isDesktopView || !interactive) return
    setDesktopTakingControl((prev) => {
      const next = !prev
      if (next) {
        queueMicrotask(() => containerRef.current?.focus({ preventScroll: true }))
      }
      return next
    })
  }, [isDesktopView, interactive])

  const handleSelectDisplay = useCallback((displayId: string) => {
    if (displayId === activeWindowId) return
    setActiveWindowId(displayId)
    resolvedWindowIdRef.current = displayId
    clickTrackerRef.current.reset()
    firstFrameRef.current = false
    setFirstFrame(false)
    consecutiveFailuresRef.current = 0
    setDesktopTakingControl(false)
    setZoomState({ zoom: 1, panX: 0, panY: 0 })
    setClosedReason(null)
    setSessionLocked(null)
    setBannerError(null)
  }, [activeWindowId])

  const handleResetZoom = useCallback(() => {
    setZoomState({ zoom: 1, panX: 0, panY: 0 })
  }, [])

  const handleReconnect = useCallback(() => {
    consecutiveFailuresRef.current = 0
    setForceJpeg(false)
    setClosedReason(null)
    setSessionLocked(null)
    setBannerError(null)
    setAttempt((n) => n + 1)
  }, [])

  const sendSpecialKey = useCallback(
    (domCode: string) => {
      const isMac = (capabilities?.platform ?? 'macos') === 'macos'
      const modifiers: KeyModifiers = {
        shift: false,
        ctrl: !isMac && stickyMod.primary,
        alt: stickyMod.alt,
        meta: isMac && stickyMod.primary,
      }
      sendInput({ kind: 'key_down', dom_code: domCode, text: null, modifiers, repeat: false })
      sendInput({ kind: 'key_up', dom_code: domCode, modifiers })
      if (stickyMod.primary || stickyMod.alt) {
        setStickyMod({ primary: false, alt: false })
      }
    },
    [capabilities?.platform, stickyMod, sendInput],
  )

  const showPickWindow =
    capabilities?.platform === 'linux-wayland' && (emptyWaylandList || activeWindowId === 'wl-pick' || conn === 'closed')
  const primaryModLabel = (capabilities?.platform ?? 'macos') === 'macos' ? 'Cmd' : 'Ctrl'

  // Where the virtual cursor is drawn: over the painted (letterboxed) content; percent of the surface until it is measured.
  const surface = containerRef.current
  const decoded = decodedSizeRef.current
  const painted = surface
    ? computeLetterboxRect(surface.clientWidth, surface.clientHeight, decoded.w > 0 ? decoded.w : logicalW, decoded.h > 0 ? decoded.h : logicalH)
    : null
  const cursorStyle: CSSProperties =
    painted && painted.drawW > 0
      ? { left: painted.drawX + cursor.x * painted.drawW, top: painted.drawY + cursor.y * painted.drawH }
      : { left: `${cursor.x * 100}%`, top: `${cursor.y * 100}%` }

  return (
    <div
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col bg-neutral-950/90"
      data-window-viewer={activeWindowId}
      data-desktop-controlling={isDesktopView && effectiveInteractive ? 'true' : undefined}
    >
      <WindowToolbar
        conn={conn}
        codec={codec}
        scale={scale}
        logicalW={logicalW}
        logicalH={logicalH}
        clamped={clamped}
        interactive={effectiveInteractive}
        controlMode={controlMode}
        degradedInplace={degradedInplace}
        capabilities={capabilities}
        syncSize={syncSize}
        sameMachine={sameMachine}
        showPickWindow={showPickWindow}
        showKeyboardToggle={needsTouchKeys || isMobile}
        keyboardOpen={keyboardOpen}
        showTouchModeToggle={touchPrimary}
        touchMode={touchMode}
        isDesktop={isDesktopView}
        locked={sessionLocked !== null}
        desktopTakingControl={desktopTakingControl}
        desktopCanControl={interactive && sessionLocked === null}
        displays={displays}
        activeDisplayId={activeWindowId}
        zoom={zoomState.zoom}
        onSelectDisplay={handleSelectDisplay}
        onToggleDesktopControl={handleToggleDesktopControl}
        onResetZoom={handleResetZoom}
        onToggleTouchMode={handleToggleTouchMode}
        onToggleControlMode={handleToggleControlMode}
        onToggleSyncSize={() => setSyncSize((s) => !s)}
        onSendChord={handleSendChord}
        onPopOutFocus={handlePopOutFocus}
        onPickWindow={handlePickWindow}
        onToggleKeyboard={handleToggleKeyboard}
        onReconnect={handleReconnect}
      />

      {/* Recoverable warning banner (e.g. Windows UAC / lock screen, Wayland re-consent) */}
      {bannerError && bannerError.recoverable && conn === 'connected' && (
        <div
          role="status"
          data-window-error-banner="recoverable"
          className="flex items-center gap-2 border-b border-amber-500/30 bg-amber-500/15 px-3 py-1.5 text-xs text-amber-200"
        >
          <AlertTriangle className="size-3.5 shrink-0" />
          <span className="min-w-0 flex-1 truncate">{bannerError.message}</span>
        </div>
      )}

      {/* Matte letterbox canvas viewport */}
      <div
        ref={containerRef}
        tabIndex={effectiveInteractive ? 0 : -1}
        aria-label={
          initialTitle
            ? isDesktopView
              ? `Live desktop: ${initialTitle}`
              : `Live window: ${initialTitle}`
            : isDesktopView
              ? 'Live remote desktop'
              : 'Live native window'
        }
        className={cn(
          'relative flex min-h-0 min-w-0 flex-1 items-center justify-center overflow-hidden bg-neutral-950/90 outline-none select-none touch-none',
          isDesktopView && effectiveInteractive && 'ring-2 ring-inset ring-amber-500/70',
        )}
        onContextMenu={(e) => e.preventDefault()}
        onPointerMove={handlePointerMove}
        onPointerDown={handlePointerDown}
        onPointerUp={handlePointerUp}
        onKeyDown={handleKeyDown}
        onKeyUp={handleKeyUp}
        onTouchStart={handleTouchStart}
        onTouchMove={handleTouchMove}
        onTouchEnd={handleTouchEnd}
        onTouchCancel={handleTouchCancel}
      >
        <canvas
          ref={canvasRef}
          className="h-full w-full object-contain"
          style={
            isDesktopView && (zoomState.zoom > 1.001 || zoomState.panX !== 0 || zoomState.panY !== 0)
              ? {
                  transform: `translate(${zoomState.panX}px, ${zoomState.panY}px) scale(${zoomState.zoom})`,
                  transformOrigin: 'center center',
                }
              : undefined
          }
        />

        {/* Trackpad mode: the virtual cursor. Positioned (never animated) over the painted content, kept while the stream reconnects. */}
        {touchMode === 'trackpad' && effectiveInteractive && (
          <svg
            data-window-trackpad-cursor=""
            aria-hidden
            width={18}
            height={18}
            viewBox="0 0 20 20"
            className="pointer-events-none absolute z-10 -mt-px -ml-px"
            style={cursorStyle}
          >
            <path
              d="M1 1 L1 15 L4.8 11.6 L8 18.2 L10.9 16.9 L7.8 10.4 L13 10.4 Z"
              fill="#ffffff"
              stroke="#0a0a0a"
              strokeWidth={1.4}
              strokeLinejoin="round"
            />
          </svg>
        )}

        {/* Hidden input for iOS/mobile soft keyboard */}
        <input
          ref={softInputRef}
          type="text"
          aria-label="Window keyboard input"
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          className="pointer-events-none absolute h-0 w-0 opacity-0"
          onInput={(e) => {
            const el = e.currentTarget
            const val = el.value
            el.value = ''
            if (val) sendInput({ kind: 'type_text', text: val })
          }}
          onKeyDown={(e) => {
            if (e.key === 'Backspace' || e.key === 'Enter' || e.key === 'Tab' || e.key === 'Escape') {
              e.preventDefault()
              const code =
                e.key === 'Backspace'
                  ? 'Backspace'
                  : e.key === 'Enter'
                    ? 'Enter'
                    : e.key === 'Tab'
                      ? 'Tab'
                      : 'Escape'
              sendSpecialKey(code)
            }
          }}
        />

        {/* Locked workstation state overlay — resumes automatically on unlock (no error / Reconnect button) */}
        {conn === 'connected' && sessionLocked !== null && (
          <div
            role="status"
            data-window-locked=""
            className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-neutral-950/85 p-4 text-center text-sm text-neutral-200"
          >
            <Lock className="size-6 text-amber-400" aria-hidden />
            <p className="max-w-md wrap-anywhere">
              {formatLockedMessage(initialTitle, engine, sessionLocked)}
            </p>
          </div>
        )}

        {/* Status / error / closed overlay */}
        {conn !== 'connected' && (
          <div
            data-window-overlay={conn}
            className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-neutral-950/75 p-4 text-center text-sm text-neutral-200"
          >
            <p className="max-w-md wrap-anywhere">
              {conn === 'closed'
                ? isDesktopView && closedReason === 'revoked'
                  ? 'Desktop viewing was stopped on the host'
                  : closedReasonLabel(closedReason ?? 'window_closed')
                : conn === 'failed'
                  ? bannerError?.message ?? (isDesktopView ? 'Could not connect to desktop' : 'Could not connect to window')
                  : conn === 'reconnecting'
                    ? bannerError?.message
                      ? `Reconnecting… (${bannerError.message})`
                      : 'Reconnecting…'
                    : isDesktopView
                      ? 'Connecting to desktop…'
                      : 'Connecting to window…'}
            </p>
            {(conn === 'failed' || conn === 'closed') && (
              <div className="flex items-center gap-2">
                <Button size="sm" variant="outline" onClick={handleReconnect}>
                  <RotateCcw className="size-3.5" />
                  Reconnect
                </Button>
                {!isDesktopView && capabilities?.platform === 'linux-wayland' && (
                  <Button size="sm" variant="secondary" onClick={handlePickWindow}>
                    <AppWindow className="size-3.5" />
                    Pick a window…
                  </Button>
                )}
              </div>
            )}
          </div>
        )}
      </div>

      {/* Compact mobile/touch special keybar (§4.2) */}
      {(needsTouchKeys || keyboardOpen) && effectiveInteractive && (
        <div
          data-window-touch-keybar=""
          className="flex shrink-0 items-center gap-1 overflow-x-auto border-t border-border-subtle bg-elevated px-2 py-1.5"
        >
          <Button size="xs" variant="outline" onClick={() => sendSpecialKey('Escape')}>
            Esc
          </Button>
          <Button size="xs" variant="outline" onClick={() => sendSpecialKey('Tab')}>
            Tab
          </Button>
          <Button
            size="xs"
            variant={stickyMod.primary ? 'default' : 'outline'}
            aria-pressed={stickyMod.primary}
            onClick={() => setStickyMod((m) => ({ ...m, primary: !m.primary }))}
          >
            {primaryModLabel}
          </Button>
          <Button
            size="xs"
            variant={stickyMod.alt ? 'default' : 'outline'}
            aria-pressed={stickyMod.alt}
            onClick={() => setStickyMod((m) => ({ ...m, alt: !m.alt }))}
          >
            Alt
          </Button>
          <Button size="xs" variant="outline" aria-label="Arrow Up" onClick={() => sendSpecialKey('ArrowUp')}>
            ↑
          </Button>
          <Button size="xs" variant="outline" aria-label="Arrow Down" onClick={() => sendSpecialKey('ArrowDown')}>
            ↓
          </Button>
          <Button size="xs" variant="outline" aria-label="Arrow Left" onClick={() => sendSpecialKey('ArrowLeft')}>
            ←
          </Button>
          <Button size="xs" variant="outline" aria-label="Arrow Right" onClick={() => sendSpecialKey('ArrowRight')}>
            →
          </Button>
        </div>
      )}
    </div>
  )
}
