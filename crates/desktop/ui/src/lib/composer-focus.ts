import type { AttachRequest } from '@/lib/attach'
import { usePanes } from '@/lib/panes'

/**
 * COMPOSER-FOCUS (Sky, 2026-10-07): "when I send a chat input in a session, the focus is taken from the text input,
 * so pressing esc doesn't cancel the turn". After a send the composer takes the caret back on desktop so Esc (`keys.stop`)
 * reaches its textarea; on a phone/tablet (`touch`) never — the keyboard must not pop back up. It never steals focus
 * from a dialog or another input that opened meanwhile: only when nothing has it (`body`/`null`) or something inside
 * the composer's own `box` does (the Send button that just went `disabled`, a chip).
 */
export function shouldRefocus(active: Element | null, box: Element | null, touch: boolean, body: Element | null = globalThis.document?.body ?? null): boolean {
  if (touch) return false
  if (active === null || active === body) return true
  return box !== null && box.contains(active)
}

export type PaneFocusState = {
  leaves: readonly string[]
  selected: string | null
  focused: string | null
}

/** The pane the user is currently in: a live `selected` leaf (chat, draft, or tile), else `focused`. */
export function activePaneOf(panes: PaneFocusState): string | null {
  if (panes.selected !== null && panes.leaves.includes(panes.selected)) return panes.selected
  if (panes.focused !== null && (panes.leaves.length === 0 || panes.leaves.includes(panes.focused))) return panes.focused
  return panes.focused
}

/** One mounted `Composer` instance registered for single-target global input routing. */
export type ComposerHandle = {
  /** Stable unique token for this mounted composer (also its dictation owner token). */
  id: symbol
  /** The composer's root `[data-composer]` element, used to check live DOM focus. */
  getBox: () => Element | null
  /** The pane leaf this composer lives in (`tileHost ?? pane`), or `null` when unpaned (e.g. standalone page, modal). */
  getPane: () => string | null
  /** The session id this composer targets (`null` for new chat / unbound floating dock). */
  getSession: () => string | null
  /** Whether this composer may claim focus from `theuth:focus-composer` (`autoFocus` prop). */
  canAutoFocus: () => boolean
  /** Whether this composer can currently dictate. */
  canDictate: () => boolean
  /** Whether this composer currently owns the active dictation session. */
  isDictating: () => boolean
  onDictate: () => void
  onFocus: () => void
  onAttach: (req: AttachRequest) => void
  onAttachOpen: (session: string | null) => void
}

function containsElement(entry: ComposerHandle, activeElement: Element | null): boolean {
  if (!activeElement) return false
  const box = entry.getBox()
  return box !== null && box.contains(activeElement)
}

/** If DOM focus sits inside a `[role="dialog"]` that hosts a composer (e.g. BroadcastDialog), restrict fallback to it. */
function scopeToDialog(entries: readonly ComposerHandle[], activeElement: Element | null): readonly ComposerHandle[] {
  const dialog = activeElement?.closest?.('[role="dialog"]') ?? null
  if (!dialog) return entries
  const inside = entries.filter((e) => {
    const box = e.getBox()
    return box !== null && dialog.contains(box)
  })
  return inside.length > 0 ? inside : entries
}

/**
 * Pick at most ONE mounted composer for `theuth:dictate` (Ctrl+D):
 * 1. The composer already dictating (so Ctrl+D always stops it cleanly, even if focus moved mid-stream).
 * 2. The composer currently holding DOM focus (`document.activeElement` inside its box).
 * 3. The last-focused composer (`activeId`), when it belongs to the active pane (or is unpaned / panes are inactive).
 * 4. A composer in the active pane (selected tile or focused chat).
 * 5. A composer in `panes.focused` when the selected frame has no composer of its own.
 * 6. Standalone / unpaned fallback: at most one target, never broadcasting to two.
 */
export function resolveDictateTarget(
  entries: readonly ComposerHandle[],
  activeId: symbol | null,
  panes: PaneFocusState,
  activeElement: Element | null,
): ComposerHandle | null {
  if (entries.length === 0) return null
  const dictating = entries.find((e) => e.isDictating())
  if (dictating) return dictating
  const domFocused = entries.find((e) => containsElement(e, activeElement))
  if (domFocused) return domFocused

  const candidates = scopeToDialog(entries, activeElement)
  const activePane = activePaneOf(panes)
  const lastFocused = activeId !== null ? candidates.find((e) => e.id === activeId) : undefined

  if (lastFocused) {
    const p = lastFocused.getPane()
    if (activePane === null || p === null || p === activePane) return lastFocused
  }
  if (activePane !== null) {
    const inActive = candidates.filter((e) => e.getPane() === activePane)
    if (inActive.length > 0) return inActive.find((e) => e.canDictate()) ?? inActive[0]!
  }
  if (panes.focused !== null && panes.focused !== activePane) {
    const inFocused = candidates.filter((e) => e.getPane() === panes.focused)
    if (inFocused.length > 0) return inFocused.find((e) => e.canDictate()) ?? inFocused[0]!
  }
  if (lastFocused) return lastFocused
  const unpaned = candidates.filter((e) => e.getPane() === null)
  if (unpaned.length > 0) return unpaned.find((e) => e.canDictate()) ?? unpaned[0]!
  return candidates.length === 1 ? candidates[0]! : null
}

/** Pick at most ONE `autoFocus` composer for `theuth:focus-composer` (Shift+Escape / programmatic focus). */
export function resolveFocusTarget(
  entries: readonly ComposerHandle[],
  activeId: symbol | null,
  panes: PaneFocusState,
  activeElement: Element | null,
): ComposerHandle | null {
  const eligible = scopeToDialog(
    entries.filter((e) => e.canAutoFocus()),
    activeElement,
  )
  if (eligible.length === 0) return null
  const activePane = activePaneOf(panes)
  const lastFocused = activeId !== null ? eligible.find((e) => e.id === activeId) : undefined

  if (activePane !== null) {
    const inActive = eligible.filter((e) => e.getPane() === activePane)
    if (inActive.length > 0) return lastFocused && inActive.includes(lastFocused) ? lastFocused : inActive[0]!
  }
  if (panes.focused !== null && panes.focused !== activePane) {
    const inFocused = eligible.filter((e) => e.getPane() === panes.focused)
    if (inFocused.length > 0) return lastFocused && inFocused.includes(lastFocused) ? lastFocused : inFocused[0]!
  }
  if (lastFocused) return lastFocused
  const unpaned = eligible.filter((e) => e.getPane() === null)
  if (unpaned.length > 0) return unpaned[unpaned.length - 1]!
  return eligible.length === 1 ? eligible[0]! : null
}

/** Pick at most ONE composer targeting `session` for `theuth:attach` and `theuth:attach-open`. */
export function resolveAttachTarget(
  entries: readonly ComposerHandle[],
  activeId: symbol | null,
  panes: PaneFocusState,
  activeElement: Element | null,
  session: string | null,
): ComposerHandle | null {
  const matching = scopeToDialog(
    entries.filter((e) => e.getSession() === session),
    activeElement,
  )
  if (matching.length === 0) return null
  const domFocused = matching.find((e) => containsElement(e, activeElement))
  if (domFocused) return domFocused

  const activePane = activePaneOf(panes)
  const lastFocused = activeId !== null ? matching.find((e) => e.id === activeId) : undefined

  if (lastFocused) {
    const p = lastFocused.getPane()
    if (activePane === null || p === null || p === activePane) return lastFocused
  }
  if (activePane !== null) {
    const inActive = matching.filter((e) => e.getPane() === activePane)
    if (inActive.length > 0) return inActive[0]!
  }
  if (panes.focused !== null && panes.focused !== activePane) {
    const inFocused = matching.filter((e) => e.getPane() === panes.focused)
    if (inFocused.length > 0) return inFocused[0]!
  }
  if (session !== null) {
    const ownPane = matching.find((e) => e.getPane() === session)
    if (ownPane) return ownPane
  }
  if (activePane === null) return lastFocused ?? matching[0]!
  return null
}

const registry: ComposerHandle[] = []
let activeComposerId: symbol | null = null
let listenersInstalled = false

function onDictateEvent(): void {
  const target = resolveDictateTarget(registry, activeComposerId, usePanes.getState(), globalThis.document?.activeElement ?? null)
  target?.onDictate()
}

function onFocusEvent(): void {
  const target = resolveFocusTarget(registry, activeComposerId, usePanes.getState(), globalThis.document?.activeElement ?? null)
  target?.onFocus()
}

function onAttachEvent(e: Event): void {
  const detail = (e as CustomEvent<AttachRequest>).detail
  if (!detail) return
  const target = resolveAttachTarget(registry, activeComposerId, usePanes.getState(), globalThis.document?.activeElement ?? null, detail.session)
  target?.onAttach(detail)
}

function onAttachOpenEvent(e: Event): void {
  const detail = (e as CustomEvent<{ session: string | null }>).detail
  if (!detail) return
  const target = resolveAttachTarget(registry, activeComposerId, usePanes.getState(), globalThis.document?.activeElement ?? null, detail.session)
  target?.onAttachOpen(detail.session)
}

function installListeners(): void {
  if (listenersInstalled || typeof window === 'undefined') return
  listenersInstalled = true
  window.addEventListener('theuth:dictate', onDictateEvent)
  window.addEventListener('theuth:focus-composer', onFocusEvent)
  window.addEventListener('theuth:attach', onAttachEvent)
  window.addEventListener('theuth:attach-open', onAttachOpenEvent)
}

function uninstallListeners(): void {
  if (!listenersInstalled || typeof window === 'undefined') return
  listenersInstalled = false
  window.removeEventListener('theuth:dictate', onDictateEvent)
  window.removeEventListener('theuth:focus-composer', onFocusEvent)
  window.removeEventListener('theuth:attach', onAttachEvent)
  window.removeEventListener('theuth:attach-open', onAttachOpenEvent)
}

/** Register a mounted composer so global composer events route to exactly one active target. Returns the unregister function. */
export function registerComposer(handle: ComposerHandle): () => void {
  registry.push(handle)
  installListeners()
  return () => {
    const idx = registry.indexOf(handle)
    if (idx >= 0) registry.splice(idx, 1)
    if (activeComposerId === handle.id) activeComposerId = null
    if (registry.length === 0) uninstallListeners()
  }
}

/** Mark `id` as the last-focused composer. Cleared automatically when that composer unmounts. */
export function markActiveComposer(id: symbol): void {
  activeComposerId = id
}

/** The currently recorded active composer id (`null` when none was focused or the last one unmounted). */
export function activeComposer(): symbol | null {
  return activeComposerId
}
