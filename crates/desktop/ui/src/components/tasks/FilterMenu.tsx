import { ChevronDown, SlidersHorizontal } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { ResponsivePopover } from '@/components/ui/responsive-popover'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { cn } from '@/lib/utils'
import type { TaskState } from '@/rpc/bindings/method.roster.output'
import { type BoardSearch, PRESETS, activePreset, applyPreset, filterCount } from './boardMemory'
import { PRIORITIES, STATES } from './helpers'

/** How long typing rests before the title search reaches the URL. */
const DEBOUNCE_MS = 200

/** The title search: types freely, writes `q` to the URL 200 ms after the last key, follows the URL when a chip clears it. */
export function SearchBox({ value, onCommit, className }: { value: string | undefined; onCommit(q: string | undefined): void; className?: string }) {
  const [text, setText] = useState(value ?? '')
  const sent = useRef(value ?? '')
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined)
  useEffect(() => {
    if ((value ?? '') !== sent.current) {
      sent.current = value ?? ''
      setText(value ?? '')
    }
  }, [value])
  useEffect(() => () => clearTimeout(timer.current), [])
  return (
    <Input
      type="search"
      dictate={false}
      aria-label="Search task titles"
      placeholder="Search titles"
      value={text}
      className={cn('h-8 w-44 text-[13px]', className)}
      onChange={(e) => {
        const next = e.target.value
        setText(next)
        clearTimeout(timer.current)
        timer.current = setTimeout(() => {
          sent.current = next.trim()
          onCommit(next.trim() || undefined)
        }, DEBOUNCE_MS)
      }}
    />
  )
}

const toggled = <T extends string>(list: readonly T[] | undefined, all: readonly T[], x: T, on: boolean): T[] | undefined => {
  const next = all.filter((y) => (y === x ? on : list?.includes(y)))
  return next.length > 0 ? next : undefined
}

const checkbox = 'size-4 shrink-0 rounded accent-[var(--primary)] outline-none focus-visible:ring-2 focus-visible:ring-ring/50'

/** The popover's body: presets, hidden states, open blockers, priorities. */
export function FilterControls({ search, onChange }: { search: BoardSearch; onChange(patch: Partial<BoardSearch>): void }) {
  const preset = activePreset(search)
  return (
    <div className="flex flex-col gap-3 text-[13px]">
      <section aria-label="Presets" className="flex flex-wrap gap-1.5">
        {PRESETS.map((p) => (
          <Button
            key={p.id}
            type="button"
            size="sm"
            variant={preset === p.id ? 'default' : 'outline'}
            aria-pressed={preset === p.id}
            onClick={() => {
              const next = preset === p.id ? { hide: undefined, unblocked: undefined, prio: undefined, needsYou: undefined } : applyPreset(search, p.id)
              onChange({ hide: next.hide, unblocked: next.unblocked, prio: next.prio, needsYou: next.needsYou })
            }}
          >
            {p.label}
          </Button>
        ))}
      </section>
      <fieldset className="flex flex-col gap-1.5">
        <legend className="mb-1 text-xs font-medium text-fg-secondary">Hide states</legend>
        <div className="grid grid-cols-2 gap-x-3 gap-y-1.5">
          {STATES.map((s: TaskState) => (
            <Label key={s} className="flex items-center gap-2 font-normal">
              <input
                type="checkbox"
                className={checkbox}
                checked={search.hide?.includes(s) ?? false}
                onChange={(e) => onChange({ hide: toggled(search.hide, STATES, s, e.target.checked) })}
              />
              {s}
            </Label>
          ))}
        </div>
      </fieldset>
      <Label className="flex items-center gap-2 font-normal">
        <input type="checkbox" className={checkbox} checked={search.unblocked === true} onChange={(e) => onChange({ unblocked: e.target.checked || undefined })} />
        Hide tasks waiting on open blockers
      </Label>
      <div className="flex flex-col gap-1.5">
        <span id="filter-prio" className="text-xs font-medium text-fg-secondary">
          Priority
        </span>
        <ToggleGroup
          type="multiple"
          variant="outline"
          size="sm"
          aria-labelledby="filter-prio"
          value={search.prio ?? []}
          onValueChange={(v) => onChange({ prio: PRIORITIES.some((p) => v.includes(p)) ? PRIORITIES.filter((p) => v.includes(p)) : undefined })}
        >
          {PRIORITIES.map((p) => (
            <ToggleGroupItem key={p} value={p} aria-label={`Priority ${p}`} className="px-2.5 text-xs">
              {p}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      </div>
    </div>
  )
}

/**
 * The "Filters" button: a popover on desktop with the controls; on a phone a bottom sheet that also holds the search
 * box (it does not fit the bar), the button reading `Filters (n)`, with a chevron beside it that collapses the chips
 * row the page shows under the bar (`chipsOpen`, owned by the board; the chips are not repeated in the sheet).
 */
export function FilterMenu({
  search,
  phone,
  onChange,
  chipsOpen,
  onChipsOpenChange,
}: {
  search: BoardSearch
  phone: boolean
  onChange(patch: Partial<BoardSearch>): void
  chipsOpen: boolean
  onChipsOpenChange(open: boolean): void
}) {
  const n = filterCount(search)
  const menu = (
    <ResponsivePopover
      title="Filter tasks"
      side="bottom"
      align="start"
      popoverClassName="w-80"
      showTitle
      trigger={
        <Button variant="outline" size="sm" className={cn('text-[13px]', phone && 'h-11 rounded-r-none')} aria-label={n > 0 ? `Filters, ${n} active` : 'Filters'}>
          <SlidersHorizontal /> Filters
          {phone ? n > 0 && ` (${n})` : n > 0 && <Badge className="h-4 min-w-4 justify-center px-1 text-[10px]">{n}</Badge>}
        </Button>
      }
    >
      <div className="flex flex-col gap-3 p-2">
        {phone && <SearchBox value={search.q} onCommit={(q) => onChange({ q })} className="w-full" />}
        <FilterControls search={search} onChange={onChange} />
      </div>
    </ResponsivePopover>
  )
  if (!phone) return menu
  return (
    <div className="flex items-center" data-slot="filter-menu">
      {menu}
      <Button
        variant="outline"
        size="sm"
        className="h-11 w-11 rounded-l-none border-l-0 px-0"
        aria-label={chipsOpen ? 'Hide filter chips' : 'Show filter chips'}
        aria-expanded={chipsOpen}
        onClick={() => onChipsOpenChange(!chipsOpen)}
      >
        <ChevronDown className={cn('transition-transform', chipsOpen && 'rotate-180')} aria-hidden />
      </Button>
    </div>
  )
}
