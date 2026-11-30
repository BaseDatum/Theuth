import { type KeyboardEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { cn } from '@/lib/utils'

/**
 * Click-to-edit text: `display` while idle, an input (or textarea) with the same text once clicked. Blur commits
 * (Enter too for single-line), Escape cancels. An unchanged value, or an empty one when `required`, saves nothing.
 * `onSave(v, settled)` must call `settled` when the write finishes; until then the new text is shown.
 */
export function InlineEdit({
  value,
  onSave,
  display,
  label,
  multiline,
  required,
  className,
}: {
  value: string
  onSave(v: string, settled: () => void): void
  display: ReactNode
  label: string
  multiline?: boolean
  required?: boolean
  className?: string
}) {
  const [draft, setDraft] = useState<string | null>(null)
  const [pending, setPending] = useState<string | null>(null)
  const cancelled = useRef(false)
  useEffect(() => {
    if (draft !== null) cancelled.current = false
  }, [draft])

  useEffect(() => {
    if (pending !== null && value === pending) setPending(null)
  }, [value, pending])

  const shown = pending ?? value
  const commit = () => {
    if (draft === null) return
    if (cancelled.current) {
      cancelled.current = false
      return
    }
    const v = required ? draft.trim() : draft
    setDraft(null)
    if (v === shown || (required && !v)) return
    setPending(v)
    onSave(v, () => setPending(null))
  }
  const keys = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.stopPropagation()
      cancelled.current = true
      setDraft(null)
    } else if (e.key === 'Enter' && !multiline) {
      e.preventDefault()
      commit()
    }
  }

  if (draft === null) {
    return (
      <div
        role="button"
        tabIndex={0}
        aria-label={`Edit ${label}`}
        className={cn('cursor-text rounded-sm outline-none focus-visible:ring-2 focus-visible:ring-primary/40', className)}
        onClick={(e) => {
          if (!(e.target as HTMLElement).closest('a')) setDraft(shown)
        }}
        onKeyDown={(e) => {
          if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
            e.preventDefault()
            setDraft(shown)
          }
        }}
      >
        {display}
      </div>
    )
  }
  const common = {
    autoFocus: true,
    'aria-label': label,
    value: draft,
    onChange: (e: { target: { value: string } }) => setDraft(e.target.value),
    onBlur: commit,
    onKeyDown: keys,
  }
  return multiline ? (
    <textarea
      {...common}
      rows={Math.max(4, draft.split('\n').length)}
      className={cn('w-full resize-y rounded-md border border-border-subtle bg-transparent p-2 text-sm focus:outline-none', className)}
    />
  ) : (
    <input {...common} type="text" className={cn('w-full min-w-0 bg-transparent focus:outline-none', className)} />
  )
}
