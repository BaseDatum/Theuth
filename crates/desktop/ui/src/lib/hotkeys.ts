import { invoke } from '@tauri-apps/api/core'
import { useEffect } from 'react'
import { container, isDesktop } from '@/lib/platform'
import { isApple, type Key, matches } from '@/lib/chord'
import { DEFS, IDS, type ShortcutId, useShortcuts } from '@/lib/shortcuts'

/** Window `CustomEvent` names the shell dispatches; consumers `addEventListener` on `window`. */
export type Hotkey =
  | 'theuth:new-chat'
  | 'theuth:search'
  | 'theuth:toggle-sidebar'
  | 'theuth:focus-composer'
  | 'theuth:copy-last-response'
  | 'theuth:copy-last-code'
  | 'theuth:shortcuts'
  | 'theuth:dictate'
  | 'theuth:talk'
  | 'theuth:talk-transcript'
  | 'theuth:workspace-switcher'
  | 'theuth:new-workspace'
  | 'theuth:switch-workspace'

/** Window-scope shortcuts and the event each dispatches (Settings › Shortcuts owns the chords). */
const EVENTS = {
  'new-chat': 'theuth:new-chat',
  search: 'theuth:search',
  'toggle-sidebar': 'theuth:toggle-sidebar',
  'focus-composer': 'theuth:focus-composer',
  'copy-last-response': 'theuth:copy-last-response',
  'copy-last-code': 'theuth:copy-last-code',
  shortcuts: 'theuth:shortcuts',
  dictate: 'theuth:dictate',
  talk: 'theuth:talk',
  'talk-transcript': 'theuth:talk-transcript',
  'workspace-switcher': 'theuth:workspace-switcher',
  'new-workspace': 'theuth:new-workspace',
} satisfies Partial<Record<ShortcutId, Hotkey>>

// Computed on first use: `IDS` is an import (shortcuts.ts), and a module-level read of it can see it uninitialised in a release chunk graph.
let windowIds: (keyof typeof EVENTS)[] | undefined
const WINDOW_IDS = (): (keyof typeof EVENTS)[] => (windowIds ??= IDS.filter((id): id is keyof typeof EVENTS => id in EVENTS))

/** Primary pointer is a finger: no hover, no keyboard chrome. */
export const touch = (): boolean => window.matchMedia('(pointer: coarse)').matches

/** The macOS Tauri window: traffic lights to inset around, a title bar to drag by. False in iOS Tauri and every browser. */
export const isMacDesktop = (): boolean => container() === 'macos'

/**
 * One `keydown` listener for the whole window; mount once in the root shell. Touch devices allow physical modifier
 * chords (`metaKey` / `ctrlKey` — e.g. iPad hardware keyboards for `⌘1–9`, `⌘\``, `⌘K`), since software keyboards
 * never emit physical modifier chords (233 §9.1).
 */
export function useHotkeys(): void {
  const chords = useShortcuts((s) => s.chords)
  useEffect(() => {
    const desktop = isDesktop()
    const onDesktopZoom = (e: KeyboardEvent) => {
      const action = desktopZoomActionFromKey(e)
      if (!action) return
      e.preventDefault()
      void invoke('desktop_zoom', { action }).catch(() => {})
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return
      const isTouch = touch()
      const physicalModifier = e.metaKey || e.ctrlKey
      if (!isTouch || physicalModifier) {
        const wsIdx = workspaceIndexFromKey(e)
        if (wsIdx !== null) {
          e.preventDefault()
          window.dispatchEvent(new CustomEvent('theuth:switch-workspace', { detail: { index: wsIdx } }))
          return
        }
      }
      const target = e.target
      const editable =
        target instanceof HTMLElement &&
        (target.isContentEditable ||
          target instanceof HTMLInputElement ||
          target instanceof HTMLTextAreaElement)
      const ids = isTouch && !physicalModifier ? WINDOW_IDS().filter((id) => id === 'search') : WINDOW_IDS()
      const hit = ids.find((id) => (DEFS[id].inEditable || !editable) && matches(chords[id], e))
      if (!hit) return
      e.preventDefault()
      window.dispatchEvent(new CustomEvent(EVENTS[hit]))
    }
    if (desktop) window.addEventListener('keydown', onDesktopZoom, true)
    window.addEventListener('keydown', onKey)
    return () => {
      if (desktop) window.removeEventListener('keydown', onDesktopZoom, true)
      window.removeEventListener('keydown', onKey)
    }
  }, [chords])
}

export type DesktopZoomAction = 'in' | 'out' | 'reset'

/**
 * Desktop whole-app zoom chords: `⌘=` / `⌘+` / `⌘-` / `⌘0` on Apple, `Ctrl+=` / `Ctrl++` / `Ctrl+-` / `Ctrl+0`
 * on Windows/Linux (plus numpad equivalents). On macOS the native View menu handles `⌘=`, `⌘-`, and `⌘0`;
 * this capture listener covers Windows/Linux (which have no native menu bar) and macOS `⌘⇧=` / numpad keys.
 */
export function desktopZoomActionFromKey(e: Key): DesktopZoomAction | null {
  if (e.altKey) return null
  const apple = isApple()
  if (apple ? !e.metaKey || e.ctrlKey : !e.ctrlKey || e.metaKey) return null
  if (e.code === 'Equal' || e.code === 'NumpadAdd' || e.key === '+' || e.key === '=') return 'in'
  if (!e.shiftKey && (e.code === 'Minus' || e.code === 'NumpadSubtract' || e.key === '-')) return 'out'
  if (!e.shiftKey && (e.code === 'Digit0' || e.code === 'Numpad0' || e.key === '0')) return 'reset'
  return null
}

/** `⌘1`…`⌘9` (Apple) / `Ctrl+1`…`Ctrl+9` (non-Apple) → 0-based workspace index `0..8`; `null` otherwise. */
export function workspaceIndexFromKey(e: Key): number | null {
  if (e.altKey || e.shiftKey) return null
  const apple = isApple()
  if (apple ? !e.metaKey || e.ctrlKey : !e.ctrlKey || e.metaKey) return null
  const m = /^Digit([1-9])$/.exec(e.code) ?? (!e.code ? /^([1-9])$/.exec(e.key) : null)
  return m ? Number(m[1]) - 1 : null
}
