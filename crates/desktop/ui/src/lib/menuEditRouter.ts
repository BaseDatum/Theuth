import type { EditorView } from '@uiw/react-codemirror'
import type { MenuEditAction } from '@/lib/tauri'

/** Window event dispatched for every native macOS Edit-menu action before built-in fallbacks run. */
export const MENU_EDIT_EVENT = 'theuth:menu-edit'

export type MenuEditRouteTarget = 'listener' | 'codemirror' | 'native' | 'prosemirror' | 'xterm' | 'none'

export type MenuEditRouteResult = {
  handled: boolean
  target: MenuEditRouteTarget
}

export type MenuEditRouterDeps = {
  win?: Pick<Window, 'dispatchEvent'>
  doc?: Pick<Document, 'activeElement' | 'execCommand'>
  findCodeMirrorView?: (el: HTMLElement) => EditorView | null
  runCodeMirrorAction?: (view: EditorView, action: MenuEditAction) => boolean
}

type CodeMirrorBundle = {
  findFromDOM: (el: HTMLElement) => EditorView | null
  undo: (view: EditorView) => boolean
  redo: (view: EditorView) => boolean
  openSearchPanel: (view: EditorView) => boolean
  findNext: (view: EditorView) => boolean
  findPrevious: (view: EditorView) => boolean
}

let cmBundle: CodeMirrorBundle | null = null
let cmBundlePromise: Promise<CodeMirrorBundle> | null = null

/** Lazily load CodeMirror edit/search commands so non-CodeMirror surfaces never pull `vendor-codemirror`. */
function loadCodeMirrorBundle(): Promise<CodeMirrorBundle> {
  if (cmBundle) return Promise.resolve(cmBundle)
  return (cmBundlePromise ??= Promise.all([
    import('@codemirror/commands'),
    import('@codemirror/search'),
    import('@uiw/react-codemirror'),
  ]).then(
    ([commands, search, cm]) => {
      cmBundle = {
        findFromDOM: (el) => cm.EditorView.findFromDOM(el),
        undo: commands.undo,
        redo: commands.redo,
        openSearchPanel: search.openSearchPanel,
        findNext: search.findNext,
        findPrevious: search.findPrevious,
      }
      return cmBundle
    },
    (err) => {
      cmBundlePromise = null
      throw err
    },
  ))
}

function runCodeMirrorWithBundle(bundle: CodeMirrorBundle, view: EditorView, action: MenuEditAction): boolean {
  switch (action) {
    case 'undo':
      return bundle.undo(view)
    case 'redo':
      return bundle.redo(view)
    case 'find':
    case 'find-replace':
      return bundle.openSearchPanel(view)
    case 'find-next':
      return bundle.findNext(view)
    case 'find-prev':
      return bundle.findPrevious(view)
    default:
      return false
  }
}

function isEditableHtmlElement(el: Element): el is HTMLElement {
  if (typeof HTMLElement === 'undefined') return false
  if (!(el instanceof HTMLElement)) return false
  return el.isContentEditable || el.getAttribute('contenteditable') === 'true' || el.getAttribute('contenteditable') === ''
}

function isNativeTextControl(el: Element): boolean {
  if (typeof HTMLInputElement !== 'undefined' && el instanceof HTMLInputElement) return true
  if (typeof HTMLTextAreaElement !== 'undefined' && el instanceof HTMLTextAreaElement) return true
  const tag = el.tagName?.toUpperCase()
  return tag === 'INPUT' || tag === 'TEXTAREA'
}

/**
 * Route a native macOS Edit-menu action (`menu:edit`) to the active surface:
 * 1. Dispatches a cancelable `theuth:menu-edit` window event so focused editors (`Editor.tsx`,
 *    `FindBar.tsx`, etc.) can claim it via `event.preventDefault()`.
 * 2. If unclaimed:
 *    - xterm (`.xterm`, whose helper is a hidden `<textarea>`): no-op.
 *    - BlockNote / ProseMirror (`.bn-editor`, `.ProseMirror`): no-op (never run `execCommand` on ProseMirror).
 *    - CodeMirror (`.cm-editor`): invoke CodeMirror's own `undo`/`redo`/search commands on the focused `EditorView`.
 *    - Plain `<input>`, `<textarea>`, or other `contentEditable` elements: `document.execCommand('undo' | 'redo')`.
 */
export async function routeMenuEdit(action: MenuEditAction, deps: MenuEditRouterDeps = {}): Promise<MenuEditRouteResult> {
  const win = deps.win ?? (typeof window !== 'undefined' ? window : undefined)
  const doc = deps.doc ?? (typeof document !== 'undefined' ? document : undefined)
  if (!win) return { handled: false, target: 'none' }

  const ev = new CustomEvent<MenuEditAction>(MENU_EDIT_EVENT, { detail: action, cancelable: true })
  win.dispatchEvent(ev)
  if (ev.defaultPrevented) {
    return { handled: true, target: 'listener' }
  }

  const active = doc?.activeElement
  if (!active || !(active instanceof Element)) {
    return { handled: false, target: 'none' }
  }

  // xterm holds focus on a hidden `.xterm-helper-textarea`; never treat it as a normal textarea.
  if (active.closest('.xterm')) {
    return { handled: false, target: 'xterm' }
  }

  // BlockNote / ProseMirror undo/redo is handled exclusively via the `theuth:menu-edit` listener.
  if (active.closest('.bn-editor, .ProseMirror')) {
    return { handled: false, target: 'prosemirror' }
  }

  // CodeMirror 6 (knowledge editor, agent charter editor, chat cell editor).
  // Native text inputs inside CodeMirror panels (e.g. `.cm-search` find/replace inputs) keep
  // native undo/redo so ⌘Z edits the search input rather than the underlying document.
  const cmRoot = active.closest<HTMLElement>('.cm-editor')
  const inCmPanelInput = Boolean(
    cmRoot && (action === 'undo' || action === 'redo') && isNativeTextControl(active) && active.closest('.cm-panels'),
  )
  if (cmRoot && !inCmPanelInput) {
    const bundle = deps.findCodeMirrorView && deps.runCodeMirrorAction ? null : await loadCodeMirrorBundle()
    const findView = deps.findCodeMirrorView ?? ((el: HTMLElement) => bundle!.findFromDOM(el))
    const view = findView(active as HTMLElement) ?? findView(cmRoot)
    if (!view) return { handled: false, target: 'codemirror' }
    const handled = deps.runCodeMirrorAction
      ? deps.runCodeMirrorAction(view, action)
      : runCodeMirrorWithBundle(bundle!, view, action)
    return { handled, target: 'codemirror' }
  }

  if (action !== 'undo' && action !== 'redo') {
    return { handled: false, target: 'none' }
  }

  if (isNativeTextControl(active) || isEditableHtmlElement(active)) {
    try {
      const ok = doc?.execCommand?.(action) ?? false
      return { handled: Boolean(ok), target: 'native' }
    } catch {
      return { handled: false, target: 'native' }
    }
  }

  return { handled: false, target: 'none' }
}
