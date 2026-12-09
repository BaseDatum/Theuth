import { useLayoutEffect } from 'react'
import { useSidebarMemory } from '@/lib/sidebar-memory'

/** Frames a restore keeps retrying while the list is still too short to reach the remembered offset (async rows). */
const RESTORE_FRAMES = 30
const USER_INPUT = ['wheel', 'touchstart', 'pointerdown', 'keydown'] as const

/**
 * The sidebar scroller reopens where it was left. The offset is saved as the user scrolls (in memory at once, to disk
 * when it settles) and restored when `el` mounts — a phone's Sheet remounts its content on every open — before the
 * first paint, retried on the next frames until the content is tall enough. Until the restore settles, or the user
 * touches the list, the scroll events it causes are not saved, so a clamped offset never overwrites the remembered one.
 * The offset belongs to one Space: another Space's list starts at the top.
 */
export function useRememberedScroll(el: HTMLElement | null, space: string): void {
  useLayoutEffect(() => {
    if (!el) return
    const memory = useSidebarMemory.getState()
    const want = memory.scroll?.space === space ? memory.scroll.top : 0
    let restoring = want > 0
    let frame = 0
    let frames = 0
    const apply = () => {
      if (!restoring) return
      el.scrollTop = want
      if (Math.abs(el.scrollTop - want) <= 1 || ++frames >= RESTORE_FRAMES) {
        restoring = false
        return
      }
      frame = requestAnimationFrame(apply)
    }
    const settle = () => {
      restoring = false
    }
    const onScroll = () => {
      if (!restoring) useSidebarMemory.getState().setScroll(space, el.scrollTop)
    }
    apply()
    el.addEventListener('scroll', onScroll, { passive: true })
    for (const t of USER_INPUT) el.addEventListener(t, settle, { passive: true })
    return () => {
      cancelAnimationFrame(frame)
      el.removeEventListener('scroll', onScroll)
      for (const t of USER_INPUT) el.removeEventListener(t, settle)
      useSidebarMemory.getState().flush()
    }
  }, [el, space])
}
