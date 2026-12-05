import { markdown, markdownLanguage } from '@codemirror/lang-markdown'
import { languages } from '@codemirror/language-data'
import CodeMirror, { EditorView } from '@uiw/react-codemirror'
import { theuthEditorTheme } from '@/lib/codemirror-theme'
import { cn } from '@/lib/utils'

// Built on first render, not at module init: `theuthEditorTheme` is an imported const (release chunk order).
const buildExtensions = () => [markdown({ base: markdownLanguage, codeLanguages: languages }), EditorView.lineWrapping, ...theuthEditorTheme]
let extensionsCache: ReturnType<typeof buildExtensions> | undefined
const extensions = () => (extensionsCache ??= buildExtensions())

/** Markdown editor for a charter body (the knowledge Editor's CodeMirror setup, without front matter or save keys). */
export function CharterEditor({ value, onChange, readOnly, className }: { value: string; onChange?: (v: string) => void; readOnly?: boolean; className?: string }) {
  return (
    <CodeMirror
      value={value}
      readOnly={readOnly}
      editable={!readOnly}
      theme="none"
      extensions={extensions()}
      basicSetup={{ lineNumbers: false, foldGutter: false, highlightActiveLine: false }}
      className={cn(
        'min-h-0 overflow-auto rounded-lg border border-border-subtle bg-layer-1 text-[14px] [&_.cm-editor]:h-full [&_.cm-editor]:bg-transparent [&_.cm-focused]:outline-none [&_.cm-gutters]:bg-transparent',
        className,
      )}
      height="100%"
      onChange={onChange}
    />
  )
}
