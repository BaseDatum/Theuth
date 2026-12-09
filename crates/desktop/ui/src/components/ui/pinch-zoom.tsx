import { type PointerEvent as ReactPointerEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { isIosDevice } from '@/lib/ios-zoom-guard'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { cn } from '@/lib/utils'

export const MIN_SCALE = 1
export const MAX_SCALE = 6
export const DOUBLE_TAP_SCALE = 2
export const DOUBLE_TAP_MS = 320
export const DOUBLE_TAP_DIST = 28

export type ZoomState = { scale: number; x: number; y: number }
export type ZoomRect = { left: number; top: number; width: number; height: number }

export const IDENTITY_ZOOM: ZoomState = { scale: MIN_SCALE, x: 0, y: 0 }

export function clampScale(scale: number, min = MIN_SCALE, max = MAX_SCALE): number {
  if (!Number.isFinite(scale)) return min
  return Math.min(max, Math.max(min, scale))
}

export function clampOffset(
  x: number,
  y: number,
  scale: number,
  width: number,
  height: number,
  min = MIN_SCALE,
): { x: number; y: number } {
  if (scale <= min) return { x: 0, y: 0 }
  const maxX = Math.max(0, ((scale - 1) * width) / 2)
  const maxY = Math.max(0, ((scale - 1) * height) / 2)
  return {
    x: Math.min(maxX, Math.max(-maxX, x)),
    y: Math.min(maxY, Math.max(-maxY, y)),
  }
}

/** Zoom toward container-relative focal point `(focalX, focalY)` with `transform-origin: center center`. */
export function zoomAtPoint(
  state: ZoomState,
  nextScale: number,
  focalX: number,
  focalY: number,
  width: number,
  height: number,
  min = MIN_SCALE,
  max = MAX_SCALE,
): ZoomState {
  const scale = clampScale(nextScale, min, max)
  if (scale <= min) return { scale: min, x: 0, y: 0 }
  const cx = focalX - width / 2
  const cy = focalY - height / 2
  const k = scale / state.scale
  const nx = cx - (cx - state.x) * k
  const ny = cy - (cy - state.y) * k
  const { x, y } = clampOffset(nx, ny, scale, width, height, min)
  return { scale, x, y }
}

export function panBy(
  state: ZoomState,
  dx: number,
  dy: number,
  width: number,
  height: number,
  min = MIN_SCALE,
): ZoomState {
  if (state.scale <= min) return state
  const { x, y } = clampOffset(state.x + dx, state.y + dy, state.scale, width, height, min)
  return { scale: state.scale, x, y }
}

/** Double-tap toggles between `min` (1×) and `doubleTapScale` (2×) around the tap point. */
export function toggleDoubleTap(
  state: ZoomState,
  focalX: number,
  focalY: number,
  width: number,
  height: number,
  min = MIN_SCALE,
  max = MAX_SCALE,
  doubleTapScale = DOUBLE_TAP_SCALE,
): ZoomState {
  if (state.scale > min + 0.01) return { scale: min, x: 0, y: 0 }
  return zoomAtPoint(state, doubleTapScale, focalX, focalY, width, height, min, max)
}

export interface PinchZoomControllerOptions {
  minScale?: number
  maxScale?: number
  doubleTapScale?: number
  onChange?: (state: ZoomState) => void
}

/**
 * Pure gesture state machine backing `<PinchZoom>`: two-finger pinch + pan via pointer events,
 * one-finger pan when zoomed, double-tap 1×/2× toggle, Safari `gesture*` events, and desktop
 * `ctrl+wheel` zoom. Kept DOM-free so vitest can exercise every gesture directly.
 */
export function createPinchZoomController(opts: PinchZoomControllerOptions = {}) {
  const minScale = opts.minScale ?? MIN_SCALE
  const maxScale = opts.maxScale ?? MAX_SCALE
  const doubleTapScale = opts.doubleTapScale ?? DOUBLE_TAP_SCALE
  const pointers = new Map<number, { x: number; y: number }>()
  let state: ZoomState = { scale: minScale, x: 0, y: 0 }
  let lastTap = { t: 0, x: 0, y: 0 }
  let safariGesture: { startScale: number } | null = null

  const commit = (next: ZoomState): ZoomState => {
    if (next.scale === state.scale && next.x === state.x && next.y === state.y) return state
    state = next
    opts.onChange?.(state)
    return state
  }

  const pairStats = () => {
    const pts = [...pointers.values()]
    const a = pts[0]!
    const b = pts[1]!
    return {
      mx: (a.x + b.x) / 2,
      my: (a.y + b.y) / 2,
      dist: Math.hypot(a.x - b.x, a.y - b.y),
    }
  }

  return {
    getState: (): ZoomState => state,
    pointerCount: (): number => pointers.size,

    reset(): ZoomState {
      pointers.clear()
      safariGesture = null
      lastTap = { t: 0, x: 0, y: 0 }
      return commit({ scale: minScale, x: 0, y: 0 })
    },

    pointerDown(id: number, clientX: number, clientY: number, timeStamp: number, rect: ZoomRect): { shouldCapture: boolean; toggled: boolean } {
      pointers.set(id, { x: clientX, y: clientY })
      if (pointers.size >= 2) {
        // Two touch pointers take ownership over Safari's simultaneous gesture* events to avoid double-scaling.
        safariGesture = null
        lastTap = { t: 0, x: 0, y: 0 }
        return { shouldCapture: true, toggled: false }
      }
      const isDouble =
        lastTap.t > 0 &&
        timeStamp - lastTap.t < DOUBLE_TAP_MS &&
        Math.hypot(clientX - lastTap.x, clientY - lastTap.y) < DOUBLE_TAP_DIST
      if (isDouble) {
        lastTap = { t: 0, x: 0, y: 0 }
        commit(
          toggleDoubleTap(
            state,
            clientX - rect.left,
            clientY - rect.top,
            rect.width,
            rect.height,
            minScale,
            maxScale,
            doubleTapScale,
          ),
        )
        return { shouldCapture: false, toggled: true }
      }
      lastTap = { t: timeStamp, x: clientX, y: clientY }
      return { shouldCapture: state.scale > minScale, toggled: false }
    },

    pointerMove(id: number, clientX: number, clientY: number, rect: ZoomRect): ZoomState {
      const prev = pointers.get(id)
      if (!prev) return state
      if (pointers.size >= 2) {
        const before = pairStats()
        pointers.set(id, { x: clientX, y: clientY })
        const after = pairStats()
        const panned = {
          scale: state.scale,
          x: state.x + (after.mx - before.mx),
          y: state.y + (after.my - before.my),
        }
        const ratio = before.dist > 0 && after.dist > 0 ? after.dist / before.dist : 1
        return commit(
          zoomAtPoint(
            panned,
            panned.scale * ratio,
            after.mx - rect.left,
            after.my - rect.top,
            rect.width,
            rect.height,
            minScale,
            maxScale,
          ),
        )
      }
      const dx = clientX - prev.x
      const dy = clientY - prev.y
      pointers.set(id, { x: clientX, y: clientY })
      if (Math.hypot(dx, dy) > 8) lastTap = { t: 0, x: 0, y: 0 }
      if (state.scale <= minScale) return state
      return commit(panBy(state, dx, dy, rect.width, rect.height, minScale))
    },

    pointerUp(id: number): void {
      pointers.delete(id)
    },

    wheel(
      deltaY: number,
      deltaX: number,
      deltaMode: number,
      ctrlKey: boolean,
      clientX: number,
      clientY: number,
      rect: ZoomRect,
    ): boolean {
      const unit = deltaMode === 1 ? 16 : 1
      if (ctrlKey) {
        const dy = deltaY * unit
        commit(
          zoomAtPoint(
            state,
            state.scale * Math.exp(-dy * 0.01),
            clientX - rect.left,
            clientY - rect.top,
            rect.width,
            rect.height,
            minScale,
            maxScale,
          ),
        )
        return true
      }
      if (state.scale > minScale) {
        commit(panBy(state, -deltaX * unit, -deltaY * unit, rect.width, rect.height, minScale))
        return true
      }
      return false
    },

    gestureStart(): void {
      if (pointers.size < 2) {
        safariGesture = { startScale: state.scale }
      }
    },

    gestureChange(gestureScale: number, clientX: number, clientY: number, rect: ZoomRect): ZoomState {
      if (!safariGesture || pointers.size >= 2) return state
      return commit(
        zoomAtPoint(
          state,
          safariGesture.startScale * gestureScale,
          clientX - rect.left,
          clientY - rect.top,
          rect.width,
          rect.height,
          minScale,
          maxScale,
        ),
      )
    },

    gestureEnd(): void {
      safariGesture = null
    },
  }
}

/** Safari's non-standard gesture event shape. */
interface SafariGestureEvent extends Event {
  scale: number
  clientX: number
  clientY: number
}

export interface PinchZoomProps {
  children?: ReactNode
  /** Enable pinch-to-zoom; defaults to `isIosDevice()`. Inert on desktop (renders `children` directly). */
  enabled?: boolean
  /** Changing this value resets scale and pan to 1× (e.g. image src/path or artifact id). */
  resetKey?: string | number | null
  minScale?: number
  maxScale?: number
  doubleTapScale?: number
  className?: string
  contentClassName?: string
  onScaleChange?: (scale: number) => void
}

/**
 * Reusable pinch-to-zoom and pan wrapper for standalone images, SVGs, screenshots, and media panes.
 * Active on iOS/iPadOS (marked with `data-pinch-zoom` so the iOS document-level zoom guard allows
 * gestures inside it). Inert on desktop (macOS/Windows/Linux/plain web), rendering `children`
 * directly with no wrapper DOM, listeners, or layout side effects.
 */
export function PinchZoom(props: PinchZoomProps) {
  const active = props.enabled ?? isIosDevice()
  if (!active) return <>{props.children}</>
  return <PinchZoomActive {...props} />
}

function PinchZoomActive({
  children,
  resetKey,
  minScale = MIN_SCALE,
  maxScale = MAX_SCALE,
  doubleTapScale = DOUBLE_TAP_SCALE,
  className,
  contentClassName,
  onScaleChange,
}: PinchZoomProps) {
  const ref = useRef<HTMLDivElement>(null)
  const onScaleChangeRef = useRef(onScaleChange)
  onScaleChangeRef.current = onScaleChange

  const [zoom, setZoom] = useState<ZoomState>(() => ({ scale: minScale, x: 0, y: 0 }))

  const ctrlRef = useRef<ReturnType<typeof createPinchZoomController> | null>(null)
  if (!ctrlRef.current) {
    ctrlRef.current = createPinchZoomController({
      minScale,
      maxScale,
      doubleTapScale,
      onChange: (next) => {
        setZoom(next)
        onScaleChangeRef.current?.(next.scale)
      },
    })
  }

  const prevReset = useRef(resetKey)
  useEffect(() => {
    if (prevReset.current !== resetKey) {
      prevReset.current = resetKey
      ctrlRef.current?.reset()
    }
  }, [resetKey])

  useEffect(() => {
    const el = ref.current
    const ctrl = ctrlRef.current
    if (!el || !ctrl) return

    const rect = (): ZoomRect => el.getBoundingClientRect()

    const onWheel = (e: WheelEvent) => {
      if (ctrl.wheel(e.deltaY, e.deltaX, e.deltaMode, e.ctrlKey, e.clientX, e.clientY, rect())) {
        e.preventDefault()
      }
    }

    const onTouchMove = (e: TouchEvent) => {
      if (e.touches.length > 1) e.preventDefault()
    }

    const onGestureStart = (e: Event) => {
      e.preventDefault()
      ctrl.gestureStart()
    }

    const onGestureChange = (e: Event) => {
      e.preventDefault()
      const ge = e as SafariGestureEvent
      const r = rect()
      const cx = typeof ge.clientX === 'number' && Number.isFinite(ge.clientX) ? ge.clientX : r.left + r.width / 2
      const cy = typeof ge.clientY === 'number' && Number.isFinite(ge.clientY) ? ge.clientY : r.top + r.height / 2
      ctrl.gestureChange(ge.scale, cx, cy, r)
    }

    const onGestureEnd = (e: Event) => {
      e.preventDefault()
      ctrl.gestureEnd()
    }

    el.addEventListener('wheel', onWheel, { passive: false })
    el.addEventListener('touchmove', onTouchMove, { passive: false })
    el.addEventListener('gesturestart', onGestureStart, { passive: false })
    el.addEventListener('gesturechange', onGestureChange, { passive: false })
    el.addEventListener('gestureend', onGestureEnd, { passive: false })
    return () => {
      el.removeEventListener('wheel', onWheel)
      el.removeEventListener('touchmove', onTouchMove)
      el.removeEventListener('gesturestart', onGestureStart)
      el.removeEventListener('gesturechange', onGestureChange)
      el.removeEventListener('gestureend', onGestureEnd)
    }
  }, [])

  const capture = (el: HTMLDivElement, pointerId: number) => {
    try {
      el.setPointerCapture(pointerId)
    } catch {
      // Synthetic or already-ended pointers can throw InvalidStateError.
    }
  }

  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return
    const ctrl = ctrlRef.current
    const el = ref.current
    if (!ctrl || !el) return
    const { shouldCapture } = ctrl.pointerDown(e.pointerId, e.clientX, e.clientY, e.timeStamp, el.getBoundingClientRect())
    if (shouldCapture) capture(el, e.pointerId)
  }

  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const ctrl = ctrlRef.current
    const el = ref.current
    if (!ctrl || !el) return
    ctrl.pointerMove(e.pointerId, e.clientX, e.clientY, el.getBoundingClientRect())
  }

  const onPointerEnd = (e: ReactPointerEvent<HTMLDivElement>) => {
    ctrlRef.current?.pointerUp(e.pointerId)
  }

  const zoomed = zoom.scale > minScale

  return (
    <div
      ref={ref}
      data-pinch-zoom=""
      {...(zoomed ? noSidebarSwipe : {})}
      data-zoomed={zoomed ? '' : undefined}
      data-scale={zoom.scale.toFixed(2)}
      className={cn(
        'relative overflow-hidden select-none [&_img]:select-none [&_img]:[-webkit-user-drag:none]',
        zoomed && 'cursor-grab active:cursor-grabbing',
        className,
      )}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerEnd}
      onPointerCancel={onPointerEnd}
      onLostPointerCapture={onPointerEnd}
    >
      <div
        className={cn('flex items-center justify-center', contentClassName)}
        style={{
          transform: `translate3d(${zoom.x}px, ${zoom.y}px, 0) scale(${zoom.scale})`,
          transformOrigin: 'center center',
          willChange: zoomed ? 'transform' : undefined,
        }}
      >
        {children}
      </div>
    </div>
  )
}
