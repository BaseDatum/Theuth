import { X } from 'lucide-react'
import { useId, useState } from 'react'
import { Input } from '@/components/ui/input'
import { MAX_ZONES, usePreferredZones, zoneNames } from '@/lib/timezones'

const SUGGESTIONS = 8
const norm = (s: string) => s.trim().toLowerCase().replace(/[\s-]+/g, '_')

/** Zones matching `query` that are not chosen yet: exact name first, then prefix (of the name or a path part), then substring. */
function matches(query: string, chosen: readonly string[]): string[] {
  const q = norm(query)
  if (!q) return []
  const rank = (z: string) => {
    const n = z.toLowerCase()
    return n === q ? 0 : n.startsWith(q) || n.split('/').some((p) => p.startsWith(q)) ? 1 : n.includes(q) ? 2 : 3
  }
  return zoneNames()
    .filter((z) => !chosen.includes(z) && rank(z) < 3)
    .sort((a, b) => rank(a) - rank(b))
    .slice(0, SUGGESTIONS)
}

/** Settings › Appearance › Time zones: the preferred zones of time cards as removable chips, and a filtered add field. */
export function TimeZones() {
  const { zones, setZones } = usePreferredZones()
  const [query, setQuery] = useState('')
  const [open, setOpen] = useState(false)
  const list = useId()
  const full = zones.length >= MAX_ZONES
  const found = open && !full ? matches(query, zones) : []
  const add = (zone: string) => {
    if (zones.includes(zone) || full) return
    setZones([...zones, zone])
    setQuery('')
    setOpen(false)
  }
  return (
    <div className="flex min-w-0 flex-col gap-3">
      {zones.length > 0 && (
        <ul className="flex flex-wrap gap-1.5" aria-label="Preferred time zones">
          {zones.map((z) => (
            <li key={z} className="inline-flex min-h-11 items-center gap-1 rounded-full border border-border pl-3 text-sm md:min-h-8">
              <span className="wrap-anywhere">{z}</span>
              <button
                type="button"
                aria-label={`Remove ${z}`}
                className="inline-flex min-h-11 min-w-11 items-center justify-center rounded-full text-fg-secondary hover:text-foreground md:min-h-8 md:min-w-8"
                onClick={() => setZones(zones.filter((x) => x !== z))}
              >
                <X className="size-3.5" />
              </button>
            </li>
          ))}
        </ul>
      )}
      <div
        className="relative"
        onBlur={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget)) setOpen(false)
        }}
      >
        <Input
          dictate={false}
          role="combobox"
          aria-label="Add a time zone"
          aria-expanded={found.length > 0}
          aria-controls={list}
          aria-autocomplete="list"
          autoComplete="off"
          autoCapitalize="off"
          spellCheck={false}
          disabled={full}
          placeholder={full ? `At most ${MAX_ZONES} zones` : 'Add a zone, e.g. Asia/Tokyo'}
          className="min-h-11 md:min-h-0"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value)
            setOpen(true)
          }}
          onFocus={() => setOpen(true)}
          onKeyDown={(e) => {
            if (e.key === 'Escape') {
              if (open) e.stopPropagation()
              setOpen(false)
            } else if (e.key === 'Enter') {
              e.preventDefault()
              const first = matches(query, zones)[0]
              if (first) add(first)
            }
          }}
        />
        {found.length > 0 && (
          <ul id={list} role="listbox" aria-label="Matching time zones" className="absolute inset-x-0 top-full z-10 mt-1 max-h-72 overflow-y-auto rounded-lg border border-border bg-popover p-1 shadow-md">
            {found.map((z) => (
              <li key={z} role="presentation">
                <button type="button" role="option" aria-selected={false} className="flex min-h-11 w-full items-center rounded-md px-3 text-left text-sm hover:bg-layer-2 md:min-h-8" onClick={() => add(z)}>
                  {z}
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
      <p className="text-xs text-fg-secondary">Device-local time is always shown. Stored on this device for now.</p>
    </div>
  )
}
