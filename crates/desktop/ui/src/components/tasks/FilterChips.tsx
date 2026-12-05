import { X } from 'lucide-react'
import { cn } from '@/lib/utils'
import { type BoardSearch, PRESETS, type PresetId, activePreset, applyPreset, filterCount } from './boardMemory'

/** What clearing every 242 filter writes to the URL (`undefined` drops the key). */
export const CLEARED: Pick<BoardSearch, 'hide' | 'unblocked' | 'q' | 'prio' | 'needsYou'> = { hide: undefined, unblocked: undefined, q: undefined, prio: undefined, needsYou: undefined }

/** One removable filter: its text and the patch that clears just it. */
export type Chip = { key: string; label: string; clear: Partial<BoardSearch> }

/** `high+` when exactly urgent and high, else the list. */
const prioLabel = (p: readonly string[]): string => (p.length === 2 && p[0] === 'urgent' && p[1] === 'high' ? 'priority high+' : `priority ${p.join(', ')}`)

/** The active filters as chips, in the order the filter bar lists them. Pure, so the wording is tested. */
export function chipsOf(s: BoardSearch): Chip[] {
  return [
    ...(s.hide ?? []).map((st): Chip => {
      const rest = (s.hide ?? []).filter((x) => x !== st)
      return { key: `hide:${st}`, label: `hide ${st}`, clear: { hide: rest.length > 0 ? rest : undefined } }
    }),
    ...(s.unblocked ? [{ key: 'unblocked', label: 'no open blockers', clear: { unblocked: undefined } }] : []),
    ...(s.needsYou ? [{ key: 'needsYou', label: 'needs you', clear: { needsYou: undefined } }] : []),
    ...(s.prio ? [{ key: 'prio', label: prioLabel(s.prio), clear: { prio: undefined } }] : []),
    ...(s.q ? [{ key: 'q', label: `title “${s.q}”`, clear: { q: undefined } }] : []),
  ]
}

const chip =
  'inline-flex h-6 max-w-full items-center gap-1 rounded-full border px-2 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50'

/**
 * The row under the filter bar: `Show: [Active] [Not blocked] [Needs you] · [hide blocked ✕] … Clear all · 11 of 24 tasks`.
 * Presets are toggles (the one the search equals is pressed); every other chip is one button whose click removes just
 * that filter. `total` is the tasks before the 242 filters, `shown` after. `onChange` takes a URL-search patch.
 */
export function FilterChips({
  search,
  shown,
  total,
  onChange,
  className,
}: {
  search: BoardSearch
  shown: number
  total: number
  onChange(patch: Partial<BoardSearch>): void
  className?: string
}) {
  const preset = activePreset(search)
  const chips = chipsOf(search)
  const pick = (id: PresetId) => {
    const next = id === preset ? { ...search, ...CLEARED, q: search.q } : applyPreset(search, id)
    onChange({ hide: next.hide, unblocked: next.unblocked, prio: next.prio, needsYou: next.needsYou })
  }
  return (
    <div className={cn('flex min-w-0 flex-wrap items-center gap-1.5 text-xs', className)} data-slot="filter-chips">
      <span className="text-fg-tertiary">Show:</span>
      {PRESETS.map((p) => (
        <button
          key={p.id}
          type="button"
          aria-pressed={preset === p.id}
          onClick={() => pick(p.id)}
          className={cn(chip, preset === p.id ? 'border-primary bg-primary/10 font-medium text-primary' : 'border-border-subtle text-fg-secondary hover:bg-layer-2')}
        >
          {p.label}
        </button>
      ))}
      {chips.length > 0 && <span className="text-fg-tertiary" aria-hidden>·</span>}
      {chips.map((c) => (
        <button
          key={c.key}
          type="button"
          aria-label={`Remove filter: ${c.label}`}
          title="Remove this filter"
          onClick={() => onChange(c.clear)}
          className={cn(chip, 'border-border bg-layer-1 text-fg-secondary hover:bg-layer-2')}
        >
          <span className="truncate">{c.label}</span>
          <X className="size-3 shrink-0" aria-hidden />
        </button>
      ))}
      {filterCount(search) > 0 && (
        <button type="button" onClick={() => onChange(CLEARED)} className="rounded px-1 text-primary outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring/50">
          Clear all
        </button>
      )}
      <span className="text-fg-tertiary tabular-nums" role="status">
        {shown} of {total} tasks
      </span>
    </div>
  )
}
