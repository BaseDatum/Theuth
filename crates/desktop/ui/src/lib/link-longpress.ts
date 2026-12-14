// Touch long-press on a routed link: the router's half of "Open in system browser" (the menu itself is `LinkMenuHost`,
// `components/chat/LinkMenu.tsx`). `installLinks` (`lib/open-link.ts`) installs it once with the tile half, so a note, a
// markdown preview, a packet, a board, a card, any `<a href="https://…">` on screen gets the menu without opting in.
//
// A press is a touch pointer held on the anchor for `LONG_PRESS_MS` without moving more than `MOVE_SLOP` px. When it
// fires: the menu opens at the finger, the platform's own link callout is off for the anchor (`-webkit-touch-callout`,
// as Radix's context menu does), a native `contextmenu` on it is cancelled, and the click that may follow the release is
// swallowed for `CLICK_GUARD_MS`, so a long-press never also navigates. A tap, a drag, a mouse click, a right-click and
// the keyboard are untouched. `LinkMenu` (the Radix context menu around a chat or user-message link) keeps those
// anchors; they are marked `data-link-menu` and skipped here, so one anchor never gets two menus.

import { create } from 'zustand'

export const LONG_PRESS_MS = 500
const MOVE_SLOP = 10
const CLICK_GUARD_MS = 1000

/** A long-pressed link and where the finger is. */
export type LinkPress = { href: string; x: number; y: number }

type LinkMenuState = {
  press: LinkPress | null
  show(press: LinkPress): void
  hide(): void
}

/** What `LinkMenuHost` shows. */
export const useLinkMenu = create<LinkMenuState>()((set) => ({
  press: null,
  show: (press) => set({ press }),
  hide: () => set({ press: null }),
}))

type Pending = { a: HTMLAnchorElement; id: number; x: number; y: number; timer: ReturnType<typeof setTimeout>; fired: boolean }

/**
 * Listen on the document for touch long-presses on anchors `eligible` accepts; `show` gets the press. Returns the
 * uninstaller.
 */
export function installLongPress(eligible: (a: HTMLAnchorElement) => boolean, show: (press: LinkPress) => void): () => void {
  let pending: Pending | null = null
  let swallow: { a: HTMLAnchorElement; until: number } | null = null

  const fire = (p: Pending) => {
    if (p.fired) return
    p.fired = true
    swallow = { a: p.a, until: Date.now() + CLICK_GUARD_MS }
    show({ href: p.a.href, x: p.x, y: p.y })
  }
  const end = () => {
    if (!pending) return
    clearTimeout(pending.timer)
    pending.a.style.removeProperty('-webkit-touch-callout')
    pending = null
  }
  const anchorOf = (e: Event): HTMLAnchorElement | null => {
    const a = e.target instanceof Element ? e.target.closest('a[href]') : null
    return a instanceof HTMLAnchorElement && eligible(a) ? a : null
  }

  const down = (e: PointerEvent) => {
    end()
    if (e.pointerType !== 'touch' || !e.isPrimary) return
    const a = anchorOf(e)
    if (!a) return
    a.style.setProperty('-webkit-touch-callout', 'none')
    const p: Pending = { a, id: e.pointerId, x: e.clientX, y: e.clientY, fired: false, timer: setTimeout(() => fire(p), LONG_PRESS_MS) }
    pending = p
  }
  const move = (e: PointerEvent) => {
    if (pending && e.pointerId === pending.id && !pending.fired && Math.hypot(e.clientX - pending.x, e.clientY - pending.y) > MOVE_SLOP) end()
  }
  const up = (e: PointerEvent) => {
    if (pending && e.pointerId === pending.id) end()
  }
  // Android raises `contextmenu` for the long-press itself: it is the press, not the platform's menu.
  const context = (e: Event) => {
    if (pending && e.target instanceof Node && pending.a.contains(e.target)) {
      fire(pending)
      e.preventDefault()
    } else if (swallow && e.target instanceof Node && swallow.a.contains(e.target) && Date.now() < swallow.until) e.preventDefault()
  }
  const click = (e: MouseEvent) => {
    if (!swallow) return
    const hit = e.target instanceof Node && swallow.a.contains(e.target) && Date.now() < swallow.until
    swallow = null
    if (!hit) return
    e.preventDefault()
    e.stopImmediatePropagation()
  }

  document.addEventListener('pointerdown', down, true)
  document.addEventListener('pointermove', move, true)
  document.addEventListener('pointerup', up, true)
  document.addEventListener('pointercancel', up, true)
  document.addEventListener('contextmenu', context, true)
  document.addEventListener('click', click, true)
  return () => {
    end()
    swallow = null
    document.removeEventListener('pointerdown', down, true)
    document.removeEventListener('pointermove', move, true)
    document.removeEventListener('pointerup', up, true)
    document.removeEventListener('pointercancel', up, true)
    document.removeEventListener('contextmenu', context, true)
    document.removeEventListener('click', click, true)
  }
}
