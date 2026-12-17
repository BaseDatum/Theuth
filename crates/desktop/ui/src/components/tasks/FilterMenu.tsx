import { ChevronDown, SlidersHorizontal } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { ResponsivePopover } from '@/components/ui/responsive-popover'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { cn } from '@/lib/utils'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { type BoardSearch, PRESETS, activePreset, applyPreset, filterCount } from './boardMemory'
import { ownerName } from './FilterChips'
import { PRIORITIES, STATES, ownerText } from './helpers'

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

const checkbox = 'size-4 shrink-0 rounded accent-[var(--primary)] outline-none focus-visible:ring-2 focus-visible:ring-ring/50'

/** One option of a "show only" list: the URL value and the text the list and the trigger show. */
export type Choice = { value: string; label: string }
/** What the owner and project lists offer; `projects` is null when the view is one project (no project list then). */
export type Choices = { owners: Choice[]; projects: Choice[] | null }

export const STATE_CHOICES: Choice[] = STATES.map((s) => ({ value: s, label: s }))

/**
 * The owners to offer: you first, then the roster's agents, then any other owner a task in view has (an agent since
 * removed from the roster, `system`), so no task's owner is out of reach.
 */
export function ownerChoices(agents: readonly string[], tasks: readonly Task[]): Choice[] {
  const values = ['user', ...agents.map((a) => `agent:${a}`)]
  const rest = [...new Set(tasks.map((t) => ownerText(t.owner)))].filter((o) => !values.includes(o)).sort()
  return [...values, ...rest].map((value) => ({ value, label: ownerName(value) }))
}

/** The projects to offer: the board's list, then any other project a task in view has. */
export function projectChoices(projects: readonly string[], tasks: readonly Task[]): Choice[] {
  const rest = [...new Set(tasks.flatMap((t) => (t.project ? [t.project] : [])))].filter((p) => !projects.includes(p)).sort()
  return [...projects, ...rest].map((value) => ({ value, label: value }))
}

/** `choices` plus any selected value they lack (a link or saved board naming one that is gone), so it can still be unticked. */
const withSelected = (choices: readonly Choice[], selected: readonly string[] | undefined): Choice[] => [
  ...choices,
  ...(selected ?? []).filter((v) => !choices.some((c) => c.value === v)).map((v) => ({ value: v, label: ownerName(v) })),
]

/** The values of `all` that are ticked, in `all`'s order, with `value` set to `on`; undefined when none (= no filter). */
const toggled = (selected: readonly string[] | undefined, all: readonly Choice[], value: string, on: boolean): string[] | undefined => {
  const next = all.map((c) => c.value).filter((v) => (v === value ? on : selected?.includes(v)))
  return next.length > 0 ? next : undefined
}

/**
 * A "show only" list: a labelled group of checkboxes, nothing ticked = everything, and an All button that clears it.
 * `onChange` gets the ticked values in the list's order, or undefined when none.
 */
export function MultiChoice({
  legend,
  choices,
  selected,
  onChange,
  columns = 1,
  touch = false,
}: {
  legend: string
  choices: readonly Choice[]
  selected: readonly string[] | undefined
  onChange(next: string[] | undefined): void
  columns?: 1 | 2
  /** The phone's sheet: 44 px rows and a bigger box, and no inner scroller (the sheet itself scrolls). */
  touch?: boolean
}) {
  const all = withSelected(choices, selected)
  return (
    <fieldset className="flex min-w-0 flex-col gap-1.5">
      <legend className="mb-1 text-xs font-medium text-fg-secondary">{legend}</legend>
      <div className={cn('grid gap-x-3', touch ? 'gap-y-0' : 'max-h-52 gap-y-1.5 overflow-y-auto', columns === 2 ? 'grid-cols-2' : 'grid-cols-1')}>
        {all.map((c) => (
          <Label key={c.value} className={cn('flex min-w-0 items-center gap-2 font-normal', touch && 'min-h-11 text-sm')}>
            <input
              type="checkbox"
              className={cn(checkbox, touch && 'size-5')}
              checked={selected?.includes(c.value) ?? false}
              onChange={(e) => onChange(toggled(selected, all, c.value, e.target.checked))}
            />
            <span className="truncate">{c.label}</span>
          </Label>
        ))}
      </div>
      <div className="flex items-center gap-2">
        <Button type="button" size="sm" variant={selected ? 'outline' : 'default'} aria-pressed={!selected} className={cn(touch && 'h-11 px-4')} onClick={() => onChange(undefined)}>
          All
        </Button>
        <span className="text-xs text-fg-tertiary">nothing ticked = all</span>
      </div>
    </fieldset>
  )
}

/** The trigger of a desktop "show only" popover: `State`, or `State: review, blocked`. */
function MultiSelect({ name, legend, choices, selected, onChange, columns }: { name: string } & Parameters<typeof MultiChoice>[0]) {
  const all = withSelected(choices, selected)
  const picked = all.filter((c) => selected?.includes(c.value)).map((c) => c.label)
  return (
    <ResponsivePopover
      title={legend}
      side="bottom"
      align="start"
      popoverClassName="w-64"
      trigger={
        <Button variant="outline" size="sm" className={cn('max-w-56 text-[13px]', picked.length > 0 && 'border-primary text-primary')}>
          <span className="truncate">{picked.length > 0 ? `${name}: ${picked.join(', ')}` : name}</span>
          <ChevronDown aria-hidden />
        </Button>
      }
    >
      <div className="p-2">
        <MultiChoice legend={legend} choices={choices} selected={selected} onChange={onChange} columns={columns} />
      </div>
    </ResponsivePopover>
  )
}

/**
 * The State, Owner and Project "show only" lists. `inline` (the phone's Filters sheet) lists them as groups of
 * checkboxes among the sheet's other controls; otherwise each is a button opening its own popover in the bar. The
 * project list is offered only when `choices.projects` is set (the view spans projects).
 */
export function ShowOnly({ search, choices, onChange, inline }: { search: BoardSearch; choices: Choices; onChange(patch: Partial<BoardSearch>): void; inline: boolean }) {
  const lists = [
    { name: 'State', legend: 'Show only these states', choices: STATE_CHOICES, selected: search.states as string[] | undefined, set: (v: string[] | undefined) => onChange({ states: v as BoardSearch['states'] }), columns: 2 as const },
    { name: 'Owner', legend: 'Show only these owners', choices: choices.owners, selected: search.owners, set: (v: string[] | undefined) => onChange({ owners: v }), columns: 1 as const },
    ...(choices.projects ? [{ name: 'Project', legend: 'Show only these projects', choices: choices.projects, selected: search.projects, set: (v: string[] | undefined) => onChange({ projects: v }), columns: 1 as const }] : []),
  ]
  return (
    <>
      {lists.map((l) =>
        inline ? (
          <MultiChoice key={l.name} legend={l.legend} choices={l.choices} selected={l.selected} onChange={l.set} columns={l.columns} touch />
        ) : (
          <MultiSelect key={l.name} name={l.name} legend={l.legend} choices={l.choices} selected={l.selected} onChange={l.set} columns={l.columns} />
        ),
      )}
    </>
  )
}

/** The popover's body: presets, (on a phone) the show-only lists, open blockers, priorities. */
export function FilterControls({ search, onChange, choices, touch = false }: { search: BoardSearch; onChange(patch: Partial<BoardSearch>): void; choices?: Choices; touch?: boolean }) {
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
            className={cn(touch && 'h-11 px-4')}
            aria-pressed={preset === p.id}
            onClick={() => {
              const next = preset === p.id ? { states: undefined, unblocked: undefined, prio: undefined, needsYou: undefined } : applyPreset(search, p.id)
              onChange({
                states: next.states,
                ...(search.blocked ? { blocked: undefined } : {}),
                unblocked: next.unblocked,
                prio: next.prio,
                needsYou: next.needsYou,
              })
            }}
          >
            {p.label}
          </Button>
        ))}
      </section>
      {choices && <ShowOnly search={search} choices={choices} onChange={onChange} inline />}
      <Label className={cn('flex items-center gap-2 font-normal', touch && 'min-h-11 text-sm')}>
        <input
          type="checkbox"
          className={cn(checkbox, touch && 'size-5')}
          checked={search.unblocked === true}
          onChange={(e) => onChange({ unblocked: e.target.checked || undefined, ...(e.target.checked && search.blocked ? { blocked: undefined } : {}) })}
        />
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
          className={cn(touch && 'w-full')}
          value={search.prio ?? []}
          onValueChange={(v) => onChange({ prio: PRIORITIES.some((p) => v.includes(p)) ? PRIORITIES.filter((p) => v.includes(p)) : undefined })}
        >
          {PRIORITIES.map((p) => (
            <ToggleGroupItem key={p} value={p} aria-label={`Priority ${p}`} className={cn('px-2.5 text-xs', touch && 'h-11 min-w-11 flex-1 text-sm')}>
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
 * box (it does not fit the bar), the button reading `Filters (n)`, with a chevron beside it, while a filter is on, that
 * collapses the chips row the page shows under the bar (`chipsOpen`, owned by the board; the chips are not repeated in
 * the sheet). With no filter on there is no row and no chevron: the Filters button is the one way in.
 */
export function FilterMenu({
  search,
  phone,
  onChange,
  chipsOpen,
  onChipsOpenChange,
  choices,
}: {
  search: BoardSearch
  phone: boolean
  /** What the show-only lists offer; on a phone they sit in the sheet, on desktop the bar holds them. */
  choices?: Choices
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
      // the shell's round button floats bottom-right over sheets: the last row must scroll clear of it
      sheetBodyClassName="pb-20"
      showTitle
      trigger={
        <Button variant="outline" size="sm" className={cn('text-[13px]', phone && (n > 0 ? 'h-11 rounded-r-none' : 'h-11'))} aria-label={n > 0 ? `Filters, ${n} active` : 'Filters'}>
          <SlidersHorizontal /> Filters
          {phone ? n > 0 && ` (${n})` : n > 0 && <Badge className="h-4 min-w-4 justify-center px-1 text-[10px]">{n}</Badge>}
        </Button>
      }
    >
      <div className="flex flex-col gap-3 p-2">
        {phone && <SearchBox value={search.q} onCommit={(q) => onChange({ q })} className="h-11 w-full text-base" />}
        <FilterControls search={search} onChange={onChange} choices={phone ? choices : undefined} touch={phone} />
      </div>
    </ResponsivePopover>
  )
  if (!phone) return menu
  return (
    <div className="flex items-center" data-slot="filter-menu">
      {menu}
      {n > 0 && (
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
      )}
    </div>
  )
}
