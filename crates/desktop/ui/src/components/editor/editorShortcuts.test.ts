import '../settings/test-dom'
import { BlockNoteEditor } from '@blocknote/core'
import { links, schema } from '@theuth/documents/schema'
import { TextSelection } from 'prosemirror-state'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { useHotkeys } from '@/lib/hotkeys'
import { fallback, useShortcuts } from '@/lib/shortcuts'
import {
  PLAIN_PASTE_WINDOW_MS,
  createLinkPopoverTrigger,
  createPlainPasteTracker,
  editorShortcutsExtension,
  formatEditorShortcut,
  hasLinkableSelection,
  isPlainPasteKey,
} from './editorShortcuts'

const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
const origUA = Object.getOwnPropertyDescriptor(Navigator.prototype, 'userAgent')

function setMac(mac: boolean) {
  Object.defineProperty(navigator, 'platform', { configurable: true, value: mac ? 'MacIntel' : 'Linux x86_64' })
  Object.defineProperty(navigator, 'userAgent', { configurable: true, value: mac ? 'Macintosh' : 'X11; Linux x86_64' })
}

function createMountedEditor(onOpenLink?: () => boolean | void) {
  const editor = BlockNoteEditor.create({
    schema,
    links,
    initialContent: [{ type: 'paragraph', content: 'hello world' }],
    extensions: [editorShortcutsExtension({ onOpenLink })],
  })
  const host = document.createElement('div')
  document.body.appendChild(host)
  editor.mount(host)
  return {
    editor,
    host,
    cleanup() {
      editor.unmount()
      host.remove()
    },
  }
}

function selectRange(editor: BlockNoteEditor<any, any, any>, from: number, to: number) {
  const view = editor.prosemirrorView
  view.dispatch(view.state.tr.setSelection(TextSelection.create(view.state.doc, from, to)))
}

beforeEach(() => {
  setMac(true)
  useShortcuts.setState({
    chords: {
      ...useShortcuts.getState().chords,
      search: fallback('search'),
    },
  })
})

afterEach(() => {
  document.body.innerHTML = ''
  if (origPlatform) Object.defineProperty(Navigator.prototype, 'platform', origPlatform)
  if (origUA) Object.defineProperty(Navigator.prototype, 'userAgent', origUA)
})

describe('editorShortcuts helpers', () => {
  test('formatEditorShortcut formats chords for macOS and non-Apple platforms', () => {
    expect(formatEditorShortcut('Mod+B', true)).toBe('⌘B')
    expect(formatEditorShortcut('Mod+Shift+X', true)).toBe('⇧⌘X')
    expect(formatEditorShortcut('Mod+E', true)).toBe('⌘E')
    expect(formatEditorShortcut('Mod+K', true)).toBe('⌘K')
    expect(formatEditorShortcut('Shift+Tab', true)).toBe('⇧⇥')
    expect(formatEditorShortcut('Mod+B', false)).toBe('Ctrl+B')
    expect(formatEditorShortcut('Mod+Shift+X', false)).toBe('Ctrl+Shift+X')
    expect(formatEditorShortcut('Mod+E', false)).toBe('Ctrl+E')
    expect(formatEditorShortcut('', true)).toBe('')
  })

  test('isPlainPasteKey matches Shift+Mod+V (and Option+Shift+Cmd+V on Apple) only', () => {
    expect(isPlainPasteKey({ code: 'KeyV', key: 'V', metaKey: true, ctrlKey: false, shiftKey: true, altKey: false }, true)).toBe(true)
    expect(isPlainPasteKey({ code: 'KeyV', key: 'V', metaKey: true, ctrlKey: false, shiftKey: true, altKey: true }, true)).toBe(true)
    expect(isPlainPasteKey({ code: 'KeyV', key: 'v', metaKey: true, ctrlKey: false, shiftKey: false, altKey: false }, true)).toBe(false)
    expect(isPlainPasteKey({ code: 'KeyV', key: 'V', metaKey: false, ctrlKey: true, shiftKey: true, altKey: false }, true)).toBe(false)

    expect(isPlainPasteKey({ code: 'KeyV', key: 'V', metaKey: false, ctrlKey: true, shiftKey: true, altKey: false }, false)).toBe(true)
    expect(isPlainPasteKey({ code: 'KeyV', key: 'V', metaKey: false, ctrlKey: true, shiftKey: true, altKey: true }, false)).toBe(false)
    expect(isPlainPasteKey({ code: 'KeyV', key: 'v', metaKey: false, ctrlKey: true, shiftKey: false, altKey: false }, false)).toBe(false)
  })

  test('PlainPasteTracker is one-shot and expires after PLAIN_PASTE_WINDOW_MS', () => {
    let t = 1000
    const tracker = createPlainPasteTracker(() => t)
    expect(tracker.consume()).toBe(false)
    tracker.mark()
    t += 50
    expect(tracker.consume()).toBe(true)
    expect(tracker.consume()).toBe(false)

    tracker.mark()
    t += PLAIN_PASTE_WINDOW_MS + 1
    expect(tracker.consume()).toBe(false)
  })

  test('LinkPopoverTrigger notifies live subscribers and queues pending open for late mounts', () => {
    const trigger = createLinkPopoverTrigger()
    expect(trigger.consume()).toBe(false)
    trigger.requestOpen()
    expect(trigger.consume()).toBe(true)
    expect(trigger.consume()).toBe(false)

    const spy = vi.fn(() => {
      expect(trigger.consume()).toBe(true)
    })
    const off = trigger.subscribe(spy)
    trigger.requestOpen()
    expect(spy).toHaveBeenCalledTimes(1)
    expect(trigger.consume()).toBe(false)
    off()
  })
})

describe('editorShortcutsExtension keyboard behavior', () => {
  test('Mod+Shift+X toggles strike and Mod+E toggles inline code on selected text', () => {
    const { editor, cleanup } = createMountedEditor()
    try {
      // Find the text range for "hello"
      const pos = editor.prosemirrorState.doc.textBetween(0, editor.prosemirrorState.doc.content.size, '\n')
      expect(pos).toContain('hello world')
      // First paragraph content starts at pos 3 (doc > blockGroup > blockContainer > paragraph > text)
      let textStart = -1
      editor.prosemirrorState.doc.descendants((node, p) => {
        if (textStart === -1 && node.isText) textStart = p
      })
      expect(textStart).toBeGreaterThan(0)
      selectRange(editor, textStart, textStart + 5)

      const strikeEv = new KeyboardEvent('keydown', { key: 'x', code: 'KeyX', metaKey: true, shiftKey: true, bubbles: true, cancelable: true })
      editor.prosemirrorView.dom.dispatchEvent(strikeEv)
      expect(strikeEv.defaultPrevented).toBe(true)
      expect(editor.getActiveStyles().strike).toBe(true)

      // Toggle off
      const strikeOffEv = new KeyboardEvent('keydown', { key: 'x', code: 'KeyX', metaKey: true, shiftKey: true, bubbles: true, cancelable: true })
      editor.prosemirrorView.dom.dispatchEvent(strikeOffEv)
      expect(editor.getActiveStyles().strike).toBeUndefined()

      // Mod+E toggles inline code
      const codeEv = new KeyboardEvent('keydown', { key: 'e', code: 'KeyE', metaKey: true, bubbles: true, cancelable: true })
      editor.prosemirrorView.dom.dispatchEvent(codeEv)
      expect(codeEv.defaultPrevented).toBe(true)
      expect(editor.getActiveStyles().code).toBe(true)

      const codeOffEv = new KeyboardEvent('keydown', { key: 'e', code: 'KeyE', metaKey: true, bubbles: true, cancelable: true })
      editor.prosemirrorView.dom.dispatchEvent(codeOffEv)
      expect(editor.getActiveStyles().code).toBeUndefined()
    } finally {
      cleanup()
    }
  })

  test('Mod+K opens link popover when selection is non-empty (blocking global Search) and bubbles to global Search when collapsed', async () => {
    function HotkeyHost() {
      useHotkeys()
      return null
    }
    const hotkeyHost = document.createElement('div')
    document.body.appendChild(hotkeyHost)
    const root = createRoot(hotkeyHost)
    await act(async () => root.render(createElement(HotkeyHost)))

    const onOpenLink = vi.fn(() => true)
    const onSearch = vi.fn()
    window.addEventListener('theuth:search', onSearch)
    const { editor, cleanup } = createMountedEditor(onOpenLink)

    try {
      let textStart = -1
      editor.prosemirrorState.doc.descendants((node, p) => {
        if (textStart === -1 && node.isText) textStart = p
      })

      // 1) Collapsed cursor -> Mod+K must NOT open link, MUST bubble to global Search
      selectRange(editor, textStart, textStart)
      expect(hasLinkableSelection(editor)).toBe(false)
      const collapsedEv = new KeyboardEvent('keydown', { key: 'k', code: 'KeyK', metaKey: true, bubbles: true, cancelable: true })
      editor.prosemirrorView.dom.dispatchEvent(collapsedEv)
      expect(onOpenLink).not.toHaveBeenCalled()
      expect(onSearch).toHaveBeenCalledTimes(1)
      expect(collapsedEv.defaultPrevented).toBe(true) // prevented by useHotkeys

      // 2) Non-empty selection -> Mod+K MUST open link and MUST NOT fire global Search
      onSearch.mockClear()
      selectRange(editor, textStart, textStart + 5)
      expect(hasLinkableSelection(editor)).toBe(true)
      const selectedEv = new KeyboardEvent('keydown', { key: 'k', code: 'KeyK', metaKey: true, bubbles: true, cancelable: true })
      editor.prosemirrorView.dom.dispatchEvent(selectedEv)
      expect(onOpenLink).toHaveBeenCalledTimes(1)
      expect(onSearch).not.toHaveBeenCalled()
      expect(selectedEv.defaultPrevented).toBe(true)
    } finally {
      window.removeEventListener('theuth:search', onSearch)
      cleanup()
      await act(async () => root.unmount())
      hotkeyHost.remove()
    }
  })

  test('hasLinkableSelection returns false inside a code block or when read-only', () => {
    const { editor, cleanup } = createMountedEditor()
    try {
      let textStart = -1
      editor.prosemirrorState.doc.descendants((node, p) => {
        if (textStart === -1 && node.isText) textStart = p
      })
      selectRange(editor, textStart, textStart + 5)
      expect(hasLinkableSelection(editor)).toBe(true)

      editor.isEditable = false
      expect(hasLinkableSelection(editor)).toBe(false)
      editor.isEditable = true

      editor.replaceBlocks(editor.document, [{ type: 'codeBlock', props: { language: 'ts' }, content: 'const x = 1' }])
      let codeStart = -1
      editor.prosemirrorState.doc.descendants((node, p) => {
        if (codeStart === -1 && node.isText) codeStart = p
      })
      selectRange(editor, codeStart, codeStart + 5)
      expect(hasLinkableSelection(editor)).toBe(false)
    } finally {
      cleanup()
    }
  })
})
