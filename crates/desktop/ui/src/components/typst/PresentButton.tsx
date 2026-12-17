// Design 250 §5/§7: the Present button of a `.typ` document pane. Renders nothing unless the output is a slide deck
// (`slides: true`, set by `@theuth/slides`) with pages, so the pane can mount it unconditionally in its toolbar.
import { Presentation } from 'lucide-react'
import { useState } from 'react'
import { Button } from '@/components/ui/button'
import type { CompileOutput } from '@/lib/typst-types'
import { Present } from './Present'

export interface PresentButtonProps {
  output: CompileOutput
  /** Artifact id or name of the deck. */
  artifact: string
  /** 0-based page to open on (e.g. the page the preview shows). */
  start?: number
}

export function PresentButton({ output, artifact, start }: PresentButtonProps) {
  const [open, setOpen] = useState(false)
  if (!output.slides || output.pages.length === 0) return null
  return (
    <>
      <Button variant="ghost" size="sm" onClick={() => setOpen(true)} title="Present full screen">
        <Presentation />
        Present
      </Button>
      {open && <Present output={output} title={artifact} start={start} onExit={() => setOpen(false)} />}
    </>
  )
}
