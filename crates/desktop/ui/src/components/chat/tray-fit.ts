// The tray drawer above the composer must stay between the session header and the line it hangs from, whatever its
// stack holds: a phone's pane is short, and a stack taller than it ran under the header and over the grey handle.
// `trayMaxHeight` is the cap, `useTrayFit` measures the pane to apply it, `isSwipeDown` is the handle's close gesture.

import { type RefObject, useLayoutEffect, useRef, useState } from 'react'

/** An uncapped drawer's shell reaches this far below the line it hangs from (`BackgroundArea`'s `-bottom-5`, the stage's `pb-6`). A capped one sits on the line. */
const OVERHANG = 20
/** Breathing room kept between the drawer's top edge and the header. */
const TOP_GAP = 8
/** A drawer squeezed by a tall composer or the keyboard still shows a card header. */
const MIN_HEIGHT = 72
/** Distance a finger travels down on the handle before it counts as a swipe. */
const SWIPE_MIN = 24

/**
 * The drawer's max height: half the visible band (as it always was) but never more than the chat column above the line
 * (`room`, from the header's bottom edge to the line) plus the shell's overhang, less the gap under the header.
 */
export const trayMaxHeight = (band: number, room: number): number => Math.max(MIN_HEIGHT, Math.min(Math.floor(band / 2), Math.floor(room + OVERHANG - TOP_GAP)))

/** The stack (`natural` px) does not fit under `max`: the drawer scrolls inside. */
export const trayCapped = (natural: number, max: number): boolean => natural > max

/** A finger moved `dx`, `dy` px from where it landed: mostly down, and far enough. */
export const isSwipeDown = (dx: number, dy: number): boolean => dy >= SWIPE_MIN && dy > Math.abs(dx) * 1.5

const bandPx = (): number => Number.parseFloat(document.documentElement.style.getPropertyValue('--visible-band')) || window.innerHeight

/** `max` is the shell's own max height: the cap above, less the overhang once the drawer is capped and sits on the line. */
export type TrayFit = { max: number | null; capped: boolean }

/**
 * Measure the drawer against its pane while `active` (its shell is mounted): the room is the chat column, the dock's
 * parent, above the zero-height `anchor` on the dock's top edge. The column starts below the session header and the
 * top safe area, ends at the composer, and follows the keyboard (`--visible-band`), so one reading covers them all.
 * `max` is null where nothing is laid out (the CSS half-band cap stays). `measure` is the same reading, synchronous,
 * for the opening glide.
 */
export function useTrayFit(active: boolean, anchorRef: RefObject<HTMLElement | null>, stageRef: RefObject<HTMLElement | null>): { fit: TrayFit; measure: () => number | null } {
  const [fit, setFit] = useState<TrayFit>({ max: null, capped: false })
  // The capped drawer drops the overhang and the stage's 20px of padding for it: both readings below are made in terms of
  // the uncapped drawer, so the answer does not flip with the layout it causes.
  const cappedRef = useRef(false)
  cappedRef.current = fit.capped
  const raw = (): number | null => {
    const anchor = anchorRef.current
    const column = anchor?.closest('[data-composer-dock]')?.parentElement
    if (!anchor || !column) return null
    const box = column.getBoundingClientRect()
    if (box.height <= 0) return null
    return trayMaxHeight(bandPx(), anchor.getBoundingClientRect().top - box.top)
  }
  const measure = (): number | null => {
    const max = raw()
    return max !== null && cappedRef.current ? max - OVERHANG : max
  }
  const rawRef = useRef(raw)
  rawRef.current = raw
  useLayoutEffect(() => {
    if (!active) return
    const update = () => {
      const cap = rawRef.current()
      const natural = (stageRef.current?.offsetHeight ?? 0) + (cappedRef.current ? OVERHANG : 0)
      const capped = cap !== null && natural > 0 && trayCapped(natural, cap)
      const max = cap !== null && capped ? cap - OVERHANG : cap
      setFit((cur) => (cur.max === max && cur.capped === capped ? cur : { max, capped }))
    }
    update()
    const column = anchorRef.current?.closest('[data-composer-dock]')?.parentElement
    const ro = new ResizeObserver(update)
    if (column) ro.observe(column)
    if (stageRef.current) ro.observe(stageRef.current)
    window.addEventListener('resize', update)
    return () => {
      ro.disconnect()
      window.removeEventListener('resize', update)
    }
  }, [active, anchorRef, stageRef])
  return { fit, measure }
}
