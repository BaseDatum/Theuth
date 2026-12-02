import { type BlockNoteEditor, createExtension, isTableCellSelection } from '@blocknote/core'
import { FormattingToolbarExtension } from '@blocknote/core/extensions'
import { isApple } from '@/lib/chord'

/** Minimal editor shape checked by `hasLinkableSelection`. */
export type LinkableEditor = Pick<BlockNoteEditor<any, any, any>, 'isEditable' | 'schema' | 'prosemirrorState' | 'getSelection' | 'getTextCursorPosition'>

/**
 * Whether the editor currently has a non-empty inline text selection that can receive a link.
 * Collapsed cursors, read-only editors, table cell selections, code blocks, and non-inline blocks return `false`
 * so `Mod+K` falls through to global Search.
 */
export function hasLinkableSelection(editor: LinkableEditor): boolean {
  if (!editor.isEditable) return false
  if (!('link' in editor.schema.inlineContentSchema) || editor.schema.inlineContentSchema.link !== 'link') return false
  const selection = editor.prosemirrorState.selection
  if (selection.empty) return false
  if (isTableCellSelection(selection)) return false
  if (selection.$from.parent.type.spec.code && selection.$to.parent.type.spec.code) return false
  let blocks
  try {
    blocks = editor.getSelection()?.blocks ?? [editor.getTextCursorPosition().block]
  } catch {
    return false
  }
  return blocks.some((b) => b.content !== undefined)
}

/**
 * One-shot coordinator between the editor's `Mod+K` shortcut and `NoteFormattingToolbar`'s link popover.
 * If the formatting toolbar was closed when `Mod+K` fired, the pending request is preserved until the
 * link button mounts on the next render frame and consumes it.
 */
export type LinkPopoverTrigger = {
  requestOpen(): void
  consume(): boolean
  subscribe(listener: () => void): () => void
}

export function createLinkPopoverTrigger(): LinkPopoverTrigger {
  let pending = false
  const listeners = new Set<() => void>()
  return {
    requestOpen() {
      pending = true
      for (const listener of listeners) listener()
    },
    consume() {
      if (!pending) return false
      pending = false
      return true
    },
    subscribe(listener: () => void) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
  }
}

/** Duration (ms) a `Shift+Mod+V` keydown arms plain-text paste for the ensuing `paste` event. */
export const PLAIN_PASTE_WINDOW_MS = 1000

/**
 * One-shot flag set when `Shift+Mod+V` (or `⌥⇧⌘V` on macOS) is pressed so the subsequent `paste`
 * event inserts plain text without markdown parsing. Auto-expires if no paste event arrives.
 */
export type PlainPasteTracker = {
  mark(): void
  consume(): boolean
  reset(): void
}

export function createPlainPasteTracker(now: () => number = () => Date.now()): PlainPasteTracker {
  let armedAt: number | null = null
  return {
    mark() {
      armedAt = now()
    },
    consume() {
      if (armedAt === null) return false
      const fresh = now() - armedAt <= PLAIN_PASTE_WINDOW_MS
      armedAt = null
      return fresh
    },
    reset() {
      armedAt = null
    },
  }
}

export type KeyLike = Pick<KeyboardEvent, 'code' | 'key' | 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey'>

/** Whether `e` is the plain-paste shortcut (`⇧⌘V` / `⌥⇧⌘V` on Apple, `Ctrl+Shift+V` elsewhere). */
export function isPlainPasteKey(e: KeyLike, apple = isApple()): boolean {
  const isV = e.code === 'KeyV' || e.key.toLowerCase() === 'v'
  if (!isV || !e.shiftKey) return false
  if (apple) return e.metaKey && !e.ctrlKey
  return e.ctrlKey && !e.metaKey && !e.altKey
}

/**
 * Format a shortcut spec (`"Mod+B"`, `"Mod+Shift+X"`, `"Tab"`, `"Shift+Tab"`) for tooltips
 * matching the platform's glyph conventions (`⌘B`, `⇧⌘X` on Apple; `Ctrl+B`, `Ctrl+Shift+X` elsewhere).
 */
export function formatEditorShortcut(spec: string, apple = isApple()): string {
  if (!spec) return ''
  const parts = spec.split('+')
  if (!apple) {
    return parts.map((p) => (p === 'Mod' ? 'Ctrl' : p)).join('+')
  }
  const modGlyph: Record<string, string> = {
    Control: '⌃',
    Ctrl: '⌃',
    Alt: '⌥',
    Shift: '⇧',
    Mod: '⌘',
    Meta: '⌘',
    Super: '⌘',
  }
  const order = ['Control', 'Ctrl', 'Alt', 'Shift', 'Mod', 'Meta', 'Super']
  const mods = parts.filter((p) => p in modGlyph).sort((a, b) => order.indexOf(a) - order.indexOf(b))
  const keys = parts.filter((p) => !(p in modGlyph))
  const mappedMods = mods.map((m) => modGlyph[m]!)
  const mappedKeys = keys.map((k) => (k === 'Tab' ? '⇥' : k))
  return [...mappedMods, ...mappedKeys].join('')
}

/**
 * Whether `editor` can currently toggle an inline text style (editable, style exists, not inside a code block).
 */
function canToggleInlineStyle(editor: BlockNoteEditor<any, any, any>, style: 'strike' | 'code'): boolean {
  if (!editor.isEditable) return false
  if (!(style in editor.schema.styleSchema)) return false
  const { $from, $to } = editor.prosemirrorState.selection
  if ($from.parent.type.spec.code && $to.parent.type.spec.code) return false
  return true
}

/**
 * BlockNote extension for note editing shortcuts:
 * - `Mod+Shift+X`: toggle strikethrough (in addition to Tiptap's default `Mod+Shift+S`).
 * - `Mod+E`: toggle inline code.
 * - `Mod+K`: when selection is non-empty and linkable, open the formatting toolbar's link popover and consume
 *   the keystroke so global Search does not open; when selection is collapsed, return `false` so `Mod+K`
 *   bubbles to `useHotkeys` and opens global Search.
 */
export function editorShortcutsExtension(options?: {
  onOpenLink?: () => boolean | void
}) {
  return createExtension(({ editor }: { editor: BlockNoteEditor<any, any, any> }) => ({
    key: 'theuthEditorShortcuts',
    keyboardShortcuts: {
      'Mod-Shift-x': () => {
        if (!canToggleInlineStyle(editor, 'strike')) return false
        editor.toggleStyles({ strike: true })
        return true
      },
      'Mod-e': () => {
        if (!canToggleInlineStyle(editor, 'code')) return false
        editor.toggleStyles({ code: true })
        return true
      },
      'Mod-k': () => {
        if (!options?.onOpenLink) return false
        if (!hasLinkableSelection(editor)) return false
        const ft = editor.getExtension(FormattingToolbarExtension)
        ft?.store.setState(true)
        const opened = options.onOpenLink()
        return opened !== false
      },
    },
  }))()
}
