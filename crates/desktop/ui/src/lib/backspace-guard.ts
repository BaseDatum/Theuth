/**
 * Backspace / Delete outside a text field does nothing, app-wide.
 *
 * WKWebView (macOS, iOS) and WebKitGTK keep WebKit's legacy default action for an unhandled Backspace keydown:
 * `EventHandler::defaultBackspaceEventHandler` calls `page.backForward().goBack()` (Shift+Backspace: forward) whenever
 * the key reaches the default handler on a non-editable target — the body after a click outside the composer, a
 * button, a checkbox. Our router keeps its entries in the page's history, so that is a route back. Nothing in the app
 * binds it; it is the engine's default (`WKPreferences._backspaceKeyNavigationEnabled` reads 1 in a plain WKWebView,
 * and an unmodified Backspace on the body there moved a pushState page back one entry, 2026-12-19 probe), and the only
 * off switch reachable from the page is `preventDefault()`.
 *
 * This installs one capture-phase `keydown` listener on the window that cancels that default when the event's target
 * is not an editable text control. It never stops propagation: a focused view that deliberately binds Backspace (the
 * disassembly viewer's back stack, a code map's "up", a whiteboard's delete-selection) still receives the event on its
 * own element and acts on it. Editable targets (text inputs, textareas, contenteditable — CodeMirror, ProseMirror,
 * BlockNote — and Monaco's / xterm's hidden textareas) are left alone, so deletion works as before.
 */

/** `<input type>`s that do not edit text: WebKit's editor ignores Backspace in them, so the default would navigate. */
const NON_TEXT_INPUTS = new Set(['button', 'checkbox', 'color', 'file', 'hidden', 'image', 'radio', 'range', 'reset', 'submit'])

/** True when Backspace/Delete in `el` edits text (its default must be kept). */
export function isTextEditable(el: EventTarget | null | undefined): boolean {
  if (!(el instanceof HTMLElement)) return false
  if (el.isContentEditable) return true
  // jsdom has no `isContentEditable`; an explicit attribute up the tree counts.
  const ce = el.closest('[contenteditable]')
  if (ce && ce.getAttribute('contenteditable') !== 'false') return true
  if (el instanceof HTMLTextAreaElement) return !el.readOnly && !el.disabled
  if (el instanceof HTMLInputElement) return !NON_TEXT_INPUTS.has(el.type) && !el.readOnly && !el.disabled
  return false
}

/** Backspace or (forward) Delete with no ⌘/⌃/⌥ — the chords whose browser default is back/forward navigation. */
export function isBareDeleteKey(e: KeyboardEvent): boolean {
  return (e.key === 'Backspace' || e.key === 'Delete') && !e.metaKey && !e.ctrlKey && !e.altKey
}

/** The event's real target (inside a shadow root, the inner element rather than its host). */
const targetOf = (e: Event): EventTarget | null => (typeof e.composedPath === 'function' ? (e.composedPath()[0] ?? e.target) : e.target)

/**
 * Install the guard on `win` (once per window, from `main.tsx`). Returns the uninstaller.
 */
export function installBackspaceGuard(win: Window = window): () => void {
  const onKeyDown = (e: KeyboardEvent) => {
    if (!isBareDeleteKey(e) || e.defaultPrevented) return
    if (isTextEditable(targetOf(e))) return
    e.preventDefault()
  }
  win.addEventListener('keydown', onKeyDown, true)
  return () => win.removeEventListener('keydown', onKeyDown, true)
}