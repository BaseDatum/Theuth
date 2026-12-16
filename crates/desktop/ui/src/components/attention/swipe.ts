// Design 248 §4.4: Touch swipe on a phone inbox request row —
// swipe right = primary answer (Allow for non-destructive approval; destructive keeps confirmation and
// opens instead of running blind; single-question ask picks recommended; digest items dismiss),
// swipe left = Later (1 hour). Touch only; vertical scrolling stays smooth (`touch-action: pan-y`).
import { SWIPE_ATTR } from '@/lib/use-row-swipe'
import { type PointerEvent, useRef, useState } from 'react'
import { snoozeUntil } from '@/components/hud/model'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { useAttentionBulk, useInboxActions } from './queries'

/** Movement before a gesture commits to an axis. Horizontal intent wins a 3:2 tie. */
export function swipeAxis(dx: number, dy: number): 'x' | 'y' | null {
  const x = Math.abs(dx)
  const y = Math.abs(dy)
  if (x <= 12 && y <= 12) return null
  return x * 1.5 >= y ? 'x' : 'y'
}

/** A deliberate action must travel the whole card, not a fixed fraction of it. */
export function isFullSwipe(distance: number, width: number): boolean {
  return width > 0 && Math.abs(distance) >= width
}

export function useCardSwipe(item: AttentionItem, enabled: boolean) {
  const bulk = useAttentionBulk()
  const act = useInboxActions()
  const start = useRef<{ x: number; y: number; width: number; axis: 'x' | 'y' | null } | null>(null)
  const [dx, setDx] = useState(0)

  const down = (e: PointerEvent) => {
    if (!enabled || e.pointerType !== 'touch' || !e.isPrimary) return
    start.current = { x: e.clientX, y: e.clientY, width: e.currentTarget.clientWidth, axis: null }
  }
  const move = (e: PointerEvent) => {
    const s = start.current
    if (!s) return
    const ddx = e.clientX - s.x
    const ddy = e.clientY - s.y
    if (s.axis === null) s.axis = swipeAxis(ddx, ddy)
    if (s.axis === 'y') {
      start.current = null
      setDx(0)
      return
    }
    if (s.axis === 'x') setDx(ddx)
  }
  const up = () => {
    const s = start.current
    if (!s) return
    start.current = null
    const d = dx
    setDx(0)
    if (s.axis !== 'x') return
    if (!isFullSwipe(d, s.width)) return
    if (d < 0) {
      void bulk.snooze([item.id], snoozeUntil('hour'))
      return
    }
    // Swipe right = primary action, keeping destructive confirmation intact.
    if (item.kind === 'approval' && item.approval) {
      if (item.risk === 'destructive') return
      void act.approve.mutateAsync({ id: item.approval, allow: true }).catch(() => undefined)
      return
    }
    if (item.kind === 'ask' && item.ask && item.ask.questions.length === 1) {
      const q = item.ask.questions[0]
      if (q && q.options.length > 0) {
        const index = q.recommended ?? 0
        void act.ask.mutateAsync({ id: item.ask.id, answers: [{ kind: 'choice', index }] }).catch(() => undefined)
        return
      }
    }
    void bulk.dismiss([item.id])
  }

  const cancel = () => {
    start.current = null
    setDx(0)
  }

  return {
    handlers: {
      onPointerDown: down,
      onPointerMove: move,
      onPointerUp: up,
      onPointerCancel: cancel,
      ...(enabled ? { [SWIPE_ATTR]: '' } : {}),
    },
    dx,
  }
}
