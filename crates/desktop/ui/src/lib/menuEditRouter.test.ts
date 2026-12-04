import '@/components/settings/test-dom'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { history } from '@codemirror/commands'
import { EditorState } from '@codemirror/state'
import { EditorView } from '@uiw/react-codemirror'
import { MENU_EDIT_EVENT, routeMenuEdit } from './menuEditRouter'

afterEach(() => {
  document.body.innerHTML = ''
})

describe('routeMenuEdit', () => {
  test('dispatches cancelable theuth:menu-edit and stops when a listener calls preventDefault', async () => {
    const input = document.createElement('input')
    document.body.appendChild(input)
    input.focus()

    const execCommand = vi.fn(() => true)
    const received: string[] = []
    const listener = (e: Event) => {
      received.push((e as CustomEvent<string>).detail)
      e.preventDefault()
    }
    window.addEventListener(MENU_EDIT_EVENT, listener)

    try {
      const res = await routeMenuEdit('undo', {
        doc: { activeElement: input, execCommand },
      })
      expect(res).toEqual({ handled: true, target: 'listener' })
      expect(received).toEqual(['undo'])
      expect(execCommand).not.toHaveBeenCalled()
    } finally {
      window.removeEventListener(MENU_EDIT_EVENT, listener)
    }
  })

  test('falls back to document.execCommand for focused input and textarea on undo/redo', async () => {
    const input = document.createElement('input')
    const textarea = document.createElement('textarea')
    document.body.append(input, textarea)

    const execCommand = vi.fn(() => true)

    expect(await routeMenuEdit('undo', { doc: { activeElement: input, execCommand } })).toEqual({
      handled: true,
      target: 'native',
    })
    expect(await routeMenuEdit('redo', { doc: { activeElement: textarea, execCommand } })).toEqual({
      handled: true,
      target: 'native',
    })
    expect(execCommand).toHaveBeenNthCalledWith(1, 'undo')
    expect(execCommand).toHaveBeenNthCalledWith(2, 'redo')
  })

  test('does not call execCommand for find actions on plain inputs', async () => {
    const input = document.createElement('input')
    document.body.appendChild(input)
    const execCommand = vi.fn(() => true)

    expect(await routeMenuEdit('find', { doc: { activeElement: input, execCommand } })).toEqual({
      handled: false,
      target: 'none',
    })
    expect(await routeMenuEdit('find-replace', { doc: { activeElement: input, execCommand } })).toEqual({
      handled: false,
      target: 'none',
    })
    expect(execCommand).not.toHaveBeenCalled()
  })

  test('does nothing when focus is inside xterm (including xterm-helper-textarea)', async () => {
    const wrap = document.createElement('div')
    wrap.className = 'xterm'
    const helper = document.createElement('textarea')
    helper.className = 'xterm-helper-textarea'
    wrap.appendChild(helper)
    document.body.appendChild(wrap)

    const execCommand = vi.fn(() => true)
    expect(await routeMenuEdit('undo', { doc: { activeElement: helper, execCommand } })).toEqual({
      handled: false,
      target: 'xterm',
    })
    expect(await routeMenuEdit('redo', { doc: { activeElement: helper, execCommand } })).toEqual({
      handled: false,
      target: 'xterm',
    })
    expect(execCommand).not.toHaveBeenCalled()
  })

  test('does not call execCommand when focus is inside BlockNote / ProseMirror', async () => {
    const editor = document.createElement('div')
    editor.className = 'bn-editor ProseMirror'
    editor.setAttribute('contenteditable', 'true')
    const p = document.createElement('p')
    editor.appendChild(p)
    document.body.appendChild(editor)

    const execCommand = vi.fn(() => true)
    expect(await routeMenuEdit('undo', { doc: { activeElement: p, execCommand } })).toEqual({
      handled: false,
      target: 'prosemirror',
    })
    expect(execCommand).not.toHaveBeenCalled()
  })

  test('routes undo/redo/find on a focused CodeMirror editor to its EditorView commands', async () => {
    const host = document.createElement('div')
    document.body.appendChild(host)
    const view = new EditorView({
      state: EditorState.create({ doc: 'hello' }),
      parent: host,
    })

    const execCommand = vi.fn(() => true)
    const calls: Array<{ view: EditorView; action: string }> = []
    const runCodeMirrorAction = vi.fn((v: EditorView, action: string) => {
      calls.push({ view: v, action })
      return true
    })

    try {
      const contentDom = view.contentDOM
      expect(
        await routeMenuEdit('undo', {
          doc: { activeElement: contentDom, execCommand },
          runCodeMirrorAction,
        }),
      ).toEqual({ handled: true, target: 'codemirror' })
      expect(
        await routeMenuEdit('redo', {
          doc: { activeElement: contentDom, execCommand },
          runCodeMirrorAction,
        }),
      ).toEqual({ handled: true, target: 'codemirror' })
      expect(
        await routeMenuEdit('find', {
          doc: { activeElement: contentDom, execCommand },
          runCodeMirrorAction,
        }),
      ).toEqual({ handled: true, target: 'codemirror' })

      expect(calls).toEqual([
        { view, action: 'undo' },
        { view, action: 'redo' },
        { view, action: 'find' },
      ])
      expect(execCommand).not.toHaveBeenCalled()
    } finally {
      view.destroy()
    }
  })

  test('undoes and redoes real edits in a live CodeMirror view with history()', async () => {
    const host = document.createElement('div')
    document.body.appendChild(host)
    const view = new EditorView({
      state: EditorState.create({ doc: 'hello', extensions: [history()] }),
      parent: host,
    })

    try {
      view.dispatch({ changes: { from: 5, insert: ' world' } })
      expect(view.state.doc.toString()).toBe('hello world')

      const resUndo = await routeMenuEdit('undo', {
        doc: { activeElement: view.contentDOM, execCommand: vi.fn(() => false) },
      })
      expect(resUndo).toEqual({ handled: true, target: 'codemirror' })
      expect(view.state.doc.toString()).toBe('hello')

      const resRedo = await routeMenuEdit('redo', {
        doc: { activeElement: view.contentDOM, execCommand: vi.fn(() => false) },
      })
      expect(resRedo).toEqual({ handled: true, target: 'codemirror' })
      expect(view.state.doc.toString()).toBe('hello world')
    } finally {
      view.destroy()
    }
  })

  test('falls back to execCommand for standalone contentEditable elements outside ProseMirror and CodeMirror', async () => {
    const editable = document.createElement('div')
    editable.setAttribute('contenteditable', 'true')
    document.body.appendChild(editable)

    const execCommand = vi.fn(() => true)
    expect(await routeMenuEdit('undo', { doc: { activeElement: editable, execCommand } })).toEqual({
      handled: true,
      target: 'native',
    })
    expect(execCommand).toHaveBeenCalledWith('undo')
  })

  test('routes undo/redo in a CodeMirror search-panel input to native execCommand while keeping find on CodeMirror', async () => {
    const host = document.createElement('div')
    document.body.appendChild(host)
    const view = new EditorView({
      state: EditorState.create({ doc: 'hello world' }),
      parent: host,
    })

    const panels = document.createElement('div')
    panels.className = 'cm-panels'
    const searchInput = document.createElement('input')
    searchInput.className = 'cm-textfield'
    panels.appendChild(searchInput)
    view.dom.appendChild(panels)

    const execCommand = vi.fn(() => true)
    const runCodeMirrorAction = vi.fn(() => true)

    try {
      expect(
        await routeMenuEdit('undo', {
          doc: { activeElement: searchInput, execCommand },
          runCodeMirrorAction,
        }),
      ).toEqual({ handled: true, target: 'native' })
      expect(execCommand).toHaveBeenCalledWith('undo')
      expect(runCodeMirrorAction).not.toHaveBeenCalled()

      expect(
        await routeMenuEdit('find-next', {
          doc: { activeElement: searchInput, execCommand },
          runCodeMirrorAction,
        }),
      ).toEqual({ handled: true, target: 'codemirror' })
      expect(runCodeMirrorAction).toHaveBeenCalledWith(view, 'find-next')
    } finally {
      view.destroy()
    }
  })
})
