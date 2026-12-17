// Design 250 §7: the `.typ` source in CodeMirror — Typst highlighting, ⌘S saves a version, `goTo` places the cursor
// (a diagnostic's line:col, or the source under a clicked page point) and scrolls it into view.
import { EditorSelection, Prec } from '@codemirror/state'
import { keymap } from '@codemirror/view'
import CodeMirror, { EditorView } from '@uiw/react-codemirror'
import { type Ref, useImperativeHandle, useMemo, useRef } from 'react'
import { theuthEditorTheme } from '@/lib/codemirror-theme'
import { typstHighlight, typstLanguage } from './typst-lang'

export type TypstEditorHandle = {
  /** Cursor to 1-based `line`:`col` (clamped), scrolled to the middle, focused. */
  goTo(line: number, col: number): void
}

type Props = {
  value: string
  onChange: (text: string) => void
  onSave: () => void
  className?: string
  ref?: Ref<TypstEditorHandle>
}

export function TypstEditor({ value, onChange, onSave, className, ref }: Props) {
  const view = useRef<EditorView | null>(null)
  const save = useRef(onSave)
  save.current = onSave
  const extensions = useMemo(
    () => [
      typstLanguage,
      typstHighlight,
      EditorView.lineWrapping,
      ...theuthEditorTheme,
      Prec.high(keymap.of([{ key: 'Mod-s', preventDefault: true, run: () => (save.current(), true) }])),
    ],
    [],
  )
  useImperativeHandle(ref, () => ({
    goTo(line, col) {
      const v = view.current
      if (!v) return
      const doc = v.state.doc
      const l = doc.line(Math.min(Math.max(1, line), doc.lines))
      const pos = l.from + Math.min(Math.max(0, col - 1), l.length)
      v.dispatch({ selection: EditorSelection.cursor(pos), effects: EditorView.scrollIntoView(pos, { y: 'center' }) })
      v.focus()
    },
  }))
  return (
    <CodeMirror
      value={value}
      onChange={onChange}
      onCreateEditor={(v) => {
        view.current = v
      }}
      extensions={extensions}
      basicSetup={{ foldGutter: false, highlightActiveLine: false }}
      theme="none"
      height="100%"
      className={className}
      aria-label="Typst source"
    />
  )
}
