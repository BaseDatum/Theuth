import { Check } from 'lucide-react'
import { createContext, Fragment, type ReactNode, useContext } from 'react'
import { streamColor } from '@/lib/streams'
import { cn } from '@/lib/utils'
import type { Entry } from '@/store/sessions'

export type StreamNoteEntry = Extract<Entry, { kind: 'sibling_note' | 'stream_done' }>

/**
 * Provided by `LiveSession` on desk chats so clicking a stream badge or `Inspect` inside any `StreamNoteRow`
 * opens that stream in the docked `StreamDrawer`.
 */
export const StreamInspectContext = createContext<((streamLabel: string) => void) | null>(null)

/** Matches inline backticked spans, task IDs (`T-412`), arrows (`→ state`), or file paths (`dir/file.ext`). */
const INLINE_TOKEN =
  /(`[^`]+`|\bT-\d+\b|\b[a-zA-Z0-9._-]+(?:\/[a-zA-Z0-9._-]+)+\b|\b[a-zA-Z0-9_-]+\.(?:ts|tsx|js|jsx|rs|yaml|yml|json|md|sql|py|toml|css|html|sh|txt)\b)/g

/** Highlight task IDs, file paths, and backticked spans as subtle monospace pills. */
export function renderNoteTokens(text: string): ReactNode[] {
  const out: ReactNode[] = []
  let last = 0
  let key = 0
  for (const m of text.matchAll(INLINE_TOKEN)) {
    const idx = m.index ?? 0
    if (idx > last) out.push(<Fragment key={key++}>{text.slice(last, idx)}</Fragment>)
    const raw = m[0]
    const label = raw.startsWith('`') && raw.endsWith('`') ? raw.slice(1, -1) : raw
    out.push(
      <code
        key={key++}
        className="rounded bg-layer-2/70 px-1.5 py-0.5 font-mono text-[11px] text-foreground"
      >
        {label}
      </code>,
    )
    last = idx + raw.length
  }
  if (last < text.length) out.push(<Fragment key={key++}>{text.slice(last)}</Fragment>)
  return out
}

/** Split a `<sibling sN>` body on `;` into trimmed non-empty clauses. */
export function splitClauses(text: string): string[] {
  return text
    .split(/\s*;\s*/)
    .map((c) => c.trim())
    .filter(Boolean)
}

/**
 * Compact left-aligned row for `<sibling sN> …` and `<stream sN done> …` notes in a desk transcript.
 * Clicking the stream mineral badge (or `Inspect` on a done row) opens the stream in `StreamDrawer`.
 */
export function StreamNoteRow({
  entry,
  onInspect,
}: {
  entry: StreamNoteEntry
  onInspect?: (streamLabel: string) => void
}) {
  const ctxInspect = useContext(StreamInspectContext)
  const inspect = onInspect ?? ctxInspect ?? undefined
  const color = streamColor(entry.stream)
  const chipStyle = {
    color,
    backgroundColor: `color-mix(in srgb, ${color} 14%, transparent)`,
    borderColor: `color-mix(in srgb, ${color} 32%, transparent)`,
  }

  if (entry.kind === 'sibling_note') {
    const clauses = splitClauses(entry.text)
    const badgeContent = (
      <>
        <span className="size-1.5 shrink-0 rounded-full" style={{ backgroundColor: color }} aria-hidden="true" />
        <span>{entry.stream}</span>
      </>
    )
    return (
      <div
        role="note"
        aria-label={`Sibling stream note from ${entry.stream}`}
        data-stream-note="sibling"
        data-stream={entry.stream}
        className="my-1.5 flex flex-wrap items-center gap-2 rounded-[10px] border border-border-subtle bg-layer-1/80 px-3 py-1.5 text-xs text-fg-secondary"
      >
        {inspect ? (
          <button
            type="button"
            onClick={() => inspect(entry.stream)}
            style={chipStyle}
            className="inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full border px-2 py-0.5 font-mono text-[11px] font-semibold transition-opacity hover:opacity-85 focus-visible:outline-2 focus-visible:outline-ring"
            title={`Inspect stream ${entry.stream}`}
          >
            {badgeContent}
          </button>
        ) : (
          <span
            style={chipStyle}
            className="inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 font-mono text-[11px] font-semibold"
          >
            {badgeContent}
          </span>
        )}
        <div className="min-w-0 flex-1 leading-5 text-foreground">
          {clauses.map((clause, i) => (
            <Fragment key={i}>
              {i > 0 && (
                <span className="mx-1.5 text-fg-tertiary" aria-hidden="true">
                  ·
                </span>
              )}
              <span>{renderNoteTokens(clause)}</span>
            </Fragment>
          ))}
        </div>
        <span className="shrink-0 text-[11px] text-fg-tertiary tabular-nums">sibling note</span>
      </div>
    )
  }

  // `stream_done` row: 3 px mineral left bar + summary + turns/cost meta + Inspect button.
  const metaParts: string[] = []
  if (entry.turns !== undefined) metaParts.push(`${entry.turns} ${entry.turns === 1 ? 'turn' : 'turns'}`)
  if (entry.cost) metaParts.push(entry.cost)
  const meta = metaParts.join(' · ')

  const doneBadgeContent = (
    <>
      <Check className="size-3 shrink-0" strokeWidth={2.5} aria-hidden="true" />
      <span>{entry.stream} done</span>
    </>
  )

  return (
    <div
      role="status"
      aria-label={`Stream ${entry.stream} completed`}
      data-stream-note="done"
      data-stream={entry.stream}
      style={{ borderLeftColor: color }}
      className={cn(
        'my-1.5 flex flex-wrap items-center gap-2 rounded-[10px] border border-border-default border-l-[3px] bg-layer-1 px-3 py-1.5 text-xs text-fg-secondary',
      )}
    >
      {inspect ? (
        <button
          type="button"
          onClick={() => inspect(entry.stream)}
          style={chipStyle}
          className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-full border px-2 py-0.5 font-mono text-[11px] font-semibold transition-opacity hover:opacity-85 focus-visible:outline-2 focus-visible:outline-ring"
          title={`Inspect stream ${entry.stream}`}
        >
          {doneBadgeContent}
        </button>
      ) : (
        <span
          style={chipStyle}
          className="inline-flex shrink-0 items-center gap-1 rounded-full border px-2 py-0.5 font-mono text-[11px] font-semibold"
        >
          {doneBadgeContent}
        </span>
      )}
      <div className="min-w-0 flex-1 leading-5 text-foreground">{renderNoteTokens(entry.summary)}</div>
      {meta && <span className="shrink-0 text-[11px] text-fg-tertiary tabular-nums">{meta}</span>}
      {inspect && (
        <button
          type="button"
          onClick={() => inspect(entry.stream)}
          className="shrink-0 cursor-pointer rounded-md border border-border-default bg-bg-page px-2 py-0.5 text-[11px] font-medium text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring"
        >
          Inspect
        </button>
      )}
    </div>
  )
}
