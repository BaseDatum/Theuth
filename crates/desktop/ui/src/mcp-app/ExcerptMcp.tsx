// Standalone Excerpt component for the `ui://theuth/json-render.html` MCP App bundle (design 246 §5).
// Uses plain monospace `<code>` (skipping `shiki` grammars) and local React state for disclosure + safe clipboard copy.

import { Check, Copy } from 'lucide-react'
import { useState } from 'react'
import type { z } from 'zod'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import type { excerptProps } from '@/components/chat/surface/catalog'
import { excerptLines } from '@/components/chat/surface/parse'
import { useMcpAppHost } from './context'

export const VISIBLE_ROWS = 18
const ROW_PX = 20

export type ExcerptMcpProps = z.infer<typeof excerptProps>

export function ExcerptMcp({ path, text, start = 1, lang, caption, mark, symbol }: ExcerptMcpProps) {
  const lines = excerptLines(text)
  const end = start + lines.length - 1
  const [all, setAll] = useState(false)
  const [copied, setCopied] = useState(false)
  const { copyText } = useMcpAppHost()

  const marked = (n: number) => (mark ?? []).some(([a, b]) => a !== undefined && b !== undefined && a <= n && n <= b)
  const capped = !all && lines.length > VISIBLE_ROWS

  const handleCopy = () => {
    void copyText(text).then((ok) => {
      if (!ok) return
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    })
  }

  return (
    <div className="flex flex-col overflow-hidden rounded-md border text-xs" data-streamdown="excerpt">
      <div className="flex items-center gap-2 border-b bg-layer-2 py-1 pr-1 pl-3 font-mono text-fg-tertiary">
        <span className="min-w-0 flex-1 truncate">
          <span className="text-foreground">
            {path}:{start}
            {end > start && `-${end}`}
          </span>
          {symbol && <> · {symbol}</>}
          {lang && <> · {lang}</>}
        </span>
        <Button variant="ghost" size="icon-sm" aria-label="Copy excerpt" onClick={handleCopy}>
          {copied ? <Check className="text-success" /> : <Copy />}
        </Button>
      </div>
      <div className="overflow-auto font-mono leading-5" style={capped ? { maxHeight: VISIBLE_ROWS * ROW_PX } : undefined}>
        <code className="block min-w-max py-0.5 font-mono">
          {lines.map((line, i) => {
            const n = start + i
            return (
              <div
                key={n}
                data-line={n}
                className={cn(
                  'grid min-h-5 grid-cols-[42px_14px_1fr] pr-3',
                  marked(n) && 'bg-fg-accent/10 shadow-[inset_2px_0_0_0_var(--color-fg-accent)]',
                )}
              >
                <span className="text-right text-fg-tertiary tabular-nums select-none" aria-hidden>
                  {n}
                </span>
                <span />
                <span className="whitespace-pre">{line}</span>
              </div>
            )
          })}
        </code>
      </div>
      {capped && (
        <button
          type="button"
          className="border-t bg-layer-2 py-1 font-mono text-fg-secondary hover:text-foreground"
          onClick={() => setAll(true)}
        >
          Show all {lines.length} lines
        </button>
      )}
      {caption && <div className="border-t px-3 py-1.5 font-mono text-fg-tertiary">{caption}</div>}
    </div>
  )
}
