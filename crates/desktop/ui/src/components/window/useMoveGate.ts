// Gate for mouse `move` input on the shared-window tile.
//
// Forwarding every pointermove keeps the host's HID loop alive and moves the real pointer in Take Control mode even
// while another app is frontmost. A move is therefore sent only while the theuth window has focus AND the pointer is
// over the surface. A drag that began on the surface (button held, pointer captured) is exempt from the "over" half,
// never from the focus half. Buttons, wheel and keys are not gated: only `move` consults this.
import { useCallback, useEffect, useMemo, useRef, type RefObject } from 'react'

const hasFocus = () => document.hasFocus() && document.visibilityState === 'visible'

export function useMoveGate(surfaceRef: RefObject<HTMLElement | null>, onDrop: () => void) {
  const focusedRef = useRef(true)
  // A pointer that never entered cannot move over the surface, so "over" starts true: a surface mounted under a
  // stationary pointer works, and `pointerleave` is what turns it off.
  const overRef = useRef(true)
  const draggingRef = useRef(false)
  const onDropRef = useRef(onDrop)
  onDropRef.current = onDrop

  useEffect(() => {
    focusedRef.current = hasFocus()
    const lose = () => {
      focusedRef.current = false
      draggingRef.current = false
      onDropRef.current()
    }
    const sync = () => {
      if (hasFocus()) focusedRef.current = true
      else lose()
    }
    const leave = () => {
      overRef.current = false
      onDropRef.current()
    }
    const enter = () => {
      overRef.current = true
    }
    const cancel = () => {
      draggingRef.current = false
      leave()
    }
    window.addEventListener('blur', lose)
    window.addEventListener('focus', sync)
    document.addEventListener('visibilitychange', sync)
    const el = surfaceRef.current
    el?.addEventListener('pointerenter', enter)
    el?.addEventListener('pointerleave', leave)
    el?.addEventListener('pointercancel', cancel)
    return () => {
      window.removeEventListener('blur', lose)
      window.removeEventListener('focus', sync)
      document.removeEventListener('visibilitychange', sync)
      el?.removeEventListener('pointerenter', enter)
      el?.removeEventListener('pointerleave', leave)
      el?.removeEventListener('pointercancel', cancel)
    }
  }, [surfaceRef])

  /** True when a mouse `move` at this event may go out. */
  const allowMove = useCallback(
    (target: EventTarget | null): boolean => {
      if (!focusedRef.current) return false
      if (draggingRef.current) return true
      const el = surfaceRef.current
      if (target instanceof Node && el && !el.contains(target)) return false
      return overRef.current
    },
    [surfaceRef],
  )

  const beginDrag = useCallback(() => {
    overRef.current = true
    draggingRef.current = true
  }, [])
  const endDrag = useCallback(() => {
    draggingRef.current = false
  }, [])

  return useMemo(() => ({ allowMove, beginDrag, endDrag }), [allowMove, beginDrag, endDrag])
}
