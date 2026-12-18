import { X } from 'lucide-react'
import { cn } from '@/lib/utils'
import { type BoardSearch, PRESETS, type PresetId, activePreset, applyPreset, filterCount } from './boardMemory'

/** What clearing every filter writes to the URL (`undefined` drops the key). */
export const CLEARED: Pick<BoardSearch, 'states' | 'owners' | 'projects' | 'unblocked' | 'q' | 'prio' | 'needsYou'> = {
  states: undefined,
  owners: undefined,
  projects: undefined,
  unblocked: undefined,
  q: undefined,
  prio: undefined,
  needsYou: undefined,
}

/** One removable filter: its text and the patch that clears just it. */
export type Chip = { key: string; label: string; clear: Partial<BoardSearch> }

/** `high+` when exactly urgent and high, else the list. */
const prioLabel = (p: readonly string[]): string => (p.length === 2 && p[0] === 'urgent' && p[1] === 'high' ? 'priority high+' : `priority ${p.join(', ')}`)

/** The owner as the owners list shows it: the user is "you", an agent is `agent:<name>`. */
export const ownerName = (o: string): string => (o === 'user' ? 'you' : o)

/** The active filters as chips, in the order the filter bar lists them. Pure, so the wording is tested. */
export function chipsOf(s: BoardSearch, itemLabel?: string): Chip[] {
  return [
    ...(s.states ? [{ key: 'states', label: `state: ${s.states.join(', ')}`, clear: { states: undefined } }] : []),
    ...(s.owners ? [{ key: 'owners', label: `owner: ${s.owners.map(ownerName).join(', ')}`, clear: { owners: undefined } }] : []),
    ...(s.projects ? [{ key: 'projects', label: `project: ${s.projects.join(', ')}`, clear: { projects: undefined } }] : []),
    ...(s.item ? [{ key: 'item', label: `item: ${itemLabel ?? s.item}`, clear: { item: undefined } }] : []),
    ...(s.blocked ? [{ key: 'blocked', label: 'blocked', clear: { blocked: undefined } }] : []),
    ...(s.unblocked ? [{ key: 'unblocked', label: 'no open blockers', clear: { unblocked: undefined } }] : []),
    ...(s.needsYou ? [{ key: 'needsYou', label: 'needs you', clear: { needsYou: undefined } }] : []),
    ...(s.prio ? [{ key: 'prio', label: prioLabel(s.prio), clear: { prio: undefined } }] : []),
    ...(s.q ? [{ key: 'q', label: `title “${s.q}”`, clear: { q: undefined } }] : []),
  ]
}

const chip =
  'inline-flex h-6 max-w-full items-center gap-1 rounded-full border px-2 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50'
/** On a phone every chip is a 44 px target that never shrinks or wraps (the row scrolls). */
const phoneChip = 'h-11 shrink-0 whitespace-nowrap px-3.5 text-[13px]'

/**
 * The row under the filter bar: `Show: [Active] [Not blocked] [Needs you] · [state: review, blocked ✕] … Clear all · 11 of 24 tasks`.
 * Presets are toggles (the one the search equals is pressed); every other chip is one button whose click removes just
 * that filter. `total` is the tasks before the filters, `shown` after. `onChange` takes a URL-search patch.
 */
export function FilterChips({
  search,
  shown,
  total,
  onChange,
  itemLabel,
  className,
  phone = false,
}: {
  search: BoardSearch
  shown: number
  total: number
  onChange(patch: Partial<BoardSearch>): void
  /** Human-readable name/key for `search.item` when resolved. */
  itemLabel?: string
  className?: string
  /**
   * 882: one horizontally scrolling row of 44 px targets: `Clear (n)` FIRST, then the chips that are on, then the count; the presets are
   * left to the sheet (they are its first controls) so what is ON is what shows. `Clear (n)` is FIRST and sticks to the left edge, so it is never
   * at the far right where the floating mascot button sits; the row also ends in padding the button's width.
   */
  phone?: boolean
}) {
  const preset = activePreset(search)
  const chips = chipsOf(search, itemLabel)
  const clearAllPatch = (): Partial<BoardSearch> => ({
    ...CLEARED,
    ...(search.item ? { item: undefined } : {}),
    ...(search.blocked ? { blocked: undefined } : {}),
  })
  const pick = (id: PresetId) => {
    const next = id === preset ? { ...search, ...CLEARED, q: search.q } : applyPreset(search, id)
    onChange({
      states: next.states,
      ...(search.blocked ? { blocked: undefined } : {}),
      unblocked: next.unblocked,
      prio: next.prio,
      needsYou: next.needsYou,
    })
  }
  const n = filterCount(search)
  const c = phone ? phoneChip : ''
  return (
    <div
      className={cn('flex min-w-0 items-center gap-1.5 text-xs', phone ? 'flex-nowrap overflow-x-auto pr-20' : 'flex-wrap', className)}
      data-slot="filter-chips"
      data-phone={phone || undefined}
    >
      {phone && n > 0 && (
        <button
          type="button"
          aria-label={`Clear all ${n} filters`}
          onClick={() => onChange(clearAllPatch())}
          className={cn(chip, c, 'sticky left-0 z-10 border-primary/40 bg-background font-medium text-primary')}
        >
          Clear ({n})
        </button>
      )}
      {!phone && (
        <>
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
          {chips.length > 0 && <span className="shrink-0 text-fg-tertiary" aria-hidden>·</span>}
        </>
      )}
      {chips.map((ch) => (
        <button
          key={ch.key}
          type="button"
          aria-label={`Remove filter: ${ch.label}`}
          title="Remove this filter"
          onClick={() => onChange(ch.clear)}
          className={cn(chip, c, 'border-border bg-layer-1 text-fg-secondary hover:bg-layer-2')}
        >
          <span className="truncate">{ch.label}</span>
          <X className="size-3 shrink-0" aria-hidden />
        </button>
      ))}
      {!phone && n > 0 && (
        <button type="button" onClick={() => onChange(clearAllPatch())} className="rounded px-1 text-primary outline-none hover:underline focus-visible:ring-2 focus-visible:ring-ring/50">
          Clear all
        </button>
      )}
      <span className={cn('text-fg-tertiary tabular-nums', phone && 'shrink-0 whitespace-nowrap')} role="status">
        {shown} of {total} tasks
      </span>
    </div>
  )
}

/**
 * Whether the phone's chips row shows: only while a filter is on (with none it would hold nothing but the count, and
 * its chevron an empty drawer), then the user's chevron choice when they made one, else open.
 */
export const chipsRowOpen = (search: BoardSearch, toggled: boolean | null): boolean => filterCount(search) > 0 && (toggled ?? true)

/**
 * The chips row the page carries under the filter bar. Desktop: always. Phone: only when `chipsRowOpen`, as one scrolling
 * row (see `FilterChips`' `phone`); the Filters button's chevron owns `toggled`.
 */
export function FilterRow({ phone, toggled, ...chips }: { phone: boolean; toggled: boolean | null } & Omit<Parameters<typeof FilterChips>[0], 'phone' | 'className'>) {
  if (phone && !chipsRowOpen(chips.search, toggled)) return null
  return <FilterChips {...chips} phone={phone} className={cn('shrink-0 border-b border-border-subtle', phone ? 'px-3 py-0.5' : 'px-3 py-1.5')} />
}
