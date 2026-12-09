import { useId, useMemo, useState, type KeyboardEvent } from 'react'
import { X } from 'lucide-react'
import { cn } from 'cn'
import { useMcpOptions, useSkillOptions, useToolOptions, type Options } from '@/components/profiles/queries'

/** The wire's "everything" entry of `skills` and `mcp`. */
export const ALL = '*'
const MCP_PREFIX = 'mcp:'
const MAX_SUGGESTIONS = 8

/** A stored MCP entry (`mcp:<server>`) as the server name; `*` stays `All servers`. */
export const mcpName = (value: string): string => (value === ALL ? 'All servers' : value.startsWith(MCP_PREFIX) ? value.slice(MCP_PREFIX.length) : value)
/** What a typed or picked server name is stored as. */
export const mcpValue = (name: string): string => (name === ALL || name === `${MCP_PREFIX}${ALL}` ? ALL : name.startsWith(MCP_PREFIX) ? name : `${MCP_PREFIX}${name}`)

type Props = {
  /** Accessible name of the whole picker, e.g. `Skills`; the add field and every chip's remove button are named from it. */
  label: string
  /** One noun for messages: `skill`, `MCP server`, `tool`. */
  noun: string
  values: readonly string[]
  onChange: (next: string[]) => void
  /** What the engine offers; `undefined` when it cannot say (older engine, failed call): then any non-empty text is accepted and nothing is flagged. */
  options: Options
  /** Stored value of a typed or picked name (default: as typed). */
  toValue?: (name: string) => string
  /** The shown name of a stored value (default: as stored). */
  toName?: (value: string) => string
  /** Shows an "all" switch (skills and MCP servers): on stores exactly `['*']`. */
  allLabel?: string
  disabled?: boolean
  placeholder?: string
}

/**
 * A chip picker: the chosen values as removable chips, a combobox to add one (the engine's names as suggestions, free text
 * as a fallback), and, where `allLabel` is given, an "all" switch that stores `['*']`. Controlled and stateless apart from
 * the typed text, so Settings, the agent picker and the session sheet share it.
 */
export function ChipPicker({ label, noun, values, onChange, options, toValue = (n) => n, toName = (v) => v, allLabel, disabled = false, placeholder }: Props) {
  const id = useId()
  const [text, setText] = useState('')
  const [open, setOpen] = useState(false)
  const [active, setActive] = useState(-1)
  const all = values.includes(ALL)
  const known = useMemo(() => (options.names ? new Set(options.names.map(toValue)) : null), [options.names, toValue])
  const typed = text.trim()
  const suggestions = useMemo(() => {
    const q = typed.toLowerCase()
    return (options.names ?? [])
      .filter((n) => !values.includes(toValue(n)) && n.toLowerCase().includes(q))
      .slice(0, MAX_SUGGESTIONS)
  }, [options.names, values, typed, toValue])
  const listOpen = open && !all && suggestions.length > 0
  const current = listOpen && active >= 0 ? Math.min(active, suggestions.length - 1) : -1

  function add(name: string) {
    const clean = name.trim()
    if (!clean) return
    // Typed in another case than the engine's name: store the engine's.
    const value = toValue(options.names?.find((n) => n.toLowerCase() === clean.toLowerCase()) ?? clean)
    if (!values.includes(value)) onChange([...values, value])
    setText('')
    setActive(-1)
  }

  function onKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      if (suggestions.length === 0) return
      e.preventDefault()
      setOpen(true)
      const step = e.key === 'ArrowDown' ? 1 : -1
      setActive(() => (current < 0 ? (step > 0 ? 0 : suggestions.length - 1) : (current + step + suggestions.length) % suggestions.length))
    } else if (e.key === 'Enter') {
      e.preventDefault()
      add(current >= 0 ? suggestions[current]! : typed)
    } else if (e.key === 'Escape' && listOpen) {
      e.preventDefault()
      e.stopPropagation()
      setOpen(false)
    } else if (e.key === 'Backspace' && !text && values.length > 0 && !all) {
      onChange(values.slice(0, -1))
    }
  }

  return (
    <div role="group" aria-label={label} className="flex min-w-0 flex-col gap-2">
      {allLabel && (
        <label className="flex min-h-9 w-fit cursor-pointer items-center gap-2 text-sm pointer-coarse:min-h-11">
          <input
            type="checkbox"
            checked={all}
            disabled={disabled}
            onChange={(e) => onChange(e.target.checked ? [ALL] : [])}
            className="size-4 accent-[var(--fg-accent)]"
          />
          {allLabel}
        </label>
      )}
      {!all && (
        <>
          {values.length > 0 && (
            <ul className="flex flex-wrap gap-1.5" aria-label={`Chosen ${label.toLowerCase()}`}>
              {values.map((value) => {
                const unknown = known !== null && !known.has(value)
                return (
                  <li
                    key={value}
                    title={unknown ? `Not found on this engine: it stays in the profile and does nothing until a ${noun} of that name exists.` : undefined}
                    className={cn(
                      'inline-flex min-h-7 max-w-full items-center gap-1 rounded-full border py-0.5 pr-0.5 pl-2.5 text-[13px]',
                      unknown ? 'border-warning-border/60 bg-warning-bg text-fg-primary' : 'border-border bg-layer-1 text-fg-primary',
                    )}
                  >
                    <span className="min-w-0 truncate font-mono text-xs">{toName(value)}</span>
                    {unknown && <span className="text-[11px] text-warning">not found</span>}
                    <button
                      type="button"
                      aria-label={`Remove ${toName(value)} from ${label.toLowerCase()}`}
                      disabled={disabled}
                      onClick={() => onChange(values.filter((v) => v !== value))}
                      className="grid size-6 shrink-0 place-items-center rounded-full text-fg-secondary outline-none hover:bg-layer-2 hover:text-fg-primary focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:size-9"
                    >
                      <X className="size-3.5" aria-hidden />
                    </button>
                  </li>
                )
              })}
            </ul>
          )}
          <div className="relative">
            <input
              type="text"
              role="combobox"
              aria-label={`Add ${noun}`}
              aria-expanded={listOpen}
              aria-controls={`${id}-list`}
              aria-autocomplete="list"
              aria-activedescendant={current >= 0 ? `${id}-opt-${current}` : undefined}
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              disabled={disabled}
              value={text}
              placeholder={placeholder ?? (options.loading ? `Loading ${noun}s…` : `Add ${noun} — type a name, press Enter`)}
              onChange={(e) => {
                setText(e.target.value)
                setOpen(true)
                setActive(-1)
              }}
              onFocus={() => setOpen(true)}
              onBlur={() => setOpen(false)}
              onKeyDown={onKeyDown}
              className="h-9 w-full min-w-0 rounded-md border border-input bg-transparent px-3 text-base shadow-xs outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:opacity-50 pointer-coarse:h-11 md:text-sm dark:bg-input/30"
            />
            {listOpen && (
              <ul
                id={`${id}-list`}
                role="listbox"
                aria-label={`${label} on this engine`}
                className="absolute inset-x-0 top-full z-20 mt-1 max-h-60 overflow-y-auto rounded-md border border-border bg-popover p-1 text-popover-foreground shadow-md"
              >
                {suggestions.map((name, i) => (
                  <li
                    key={name}
                    id={`${id}-opt-${i}`}
                    role="option"
                    aria-selected={i === current}
                    // mousedown, not click: the input's blur would close the list before a click lands.
                    onMouseDown={(e) => {
                      e.preventDefault()
                      add(name)
                    }}
                    onMouseEnter={() => setActive(i)}
                    className={cn('flex min-h-8 cursor-pointer items-center rounded-sm px-2 font-mono text-xs pointer-coarse:min-h-11', i === current && 'bg-accent text-accent-foreground')}
                  >
                    {name}
                  </li>
                ))}
              </ul>
            )}
          </div>
        </>
      )}
      {all && <p className="text-[13px] text-fg-secondary">Every {noun} the engine has, including ones added later.</p>}
    </div>
  )
}

type Bound = { values: readonly string[]; onChange: (next: string[]) => void; disabled?: boolean }

/** Skills (`list_skills`); `['*']` = all skills, `[]` = none. */
export function SkillPicker(props: Bound) {
  const options = useSkillOptions()
  return <ChipPicker label="Skills" noun="skill" allLabel="All skills" options={options} {...props} />
}

/** MCP servers (`list_mcp`), stored as `mcp:<server>`; `['*']` = all servers. */
export function McpServerPicker(props: Bound) {
  const options = useMcpOptions()
  return <ChipPicker label="MCP servers" noun="MCP server" allLabel="All MCP servers" options={options} toValue={mcpValue} toName={mcpName} {...props} />
}

/** Single tools by name (`list_tools`), included whatever their group's state. */
export function ToolPicker(props: Bound) {
  const options = useToolOptions()
  return <ChipPicker label="Single tools" noun="tool" options={options} {...props} />
}
