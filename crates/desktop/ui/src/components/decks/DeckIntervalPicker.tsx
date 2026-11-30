import { Check, Clock } from 'lucide-react'
import { useState } from 'react'
import { Button } from '@/components/ui/button'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { cn } from '@/lib/utils'
import { formatShortInterval, INTERVAL_PRESETS } from './deck-format'
import { MAX_DECK_INTERVAL_SECS, MIN_DECK_INTERVAL_SECS } from './deck-rpc'

export type DeckIntervalPickerProps = {
  intervalSecs?: number | null
  cron?: string | null
  disabled?: boolean
  title?: string
  onSelectInterval(secs: number | null): Promise<boolean> | void
}

/**
 * Calm cadence picker for changing an approved Deck's update interval without re-review.
 * Offers presets (5 s, 15 s, 30 s, 1 min, 5 min, 15 min, 1 h) plus a custom seconds input (5 s – 24 h).
 */
export function DeckIntervalPicker({
  intervalSecs,
  cron,
  disabled = false,
  title,
  onSelectInterval,
}: DeckIntervalPickerProps) {
  const [open, setOpen] = useState(false)
  const [customValue, setCustomValue] = useState('')
  const [customError, setCustomError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  const applyInterval = async (secs: number | null) => {
    if (busy || disabled) return
    setBusy(true)
    setCustomError(null)
    try {
      await onSelectInterval(secs)
      setOpen(false)
      setCustomValue('')
    } finally {
      setBusy(false)
    }
  }

  const handleCustomSubmit = () => {
    const parsed = Math.trunc(Number(customValue.trim()))
    if (!Number.isFinite(parsed) || parsed < MIN_DECK_INTERVAL_SECS || parsed > MAX_DECK_INTERVAL_SECS) {
      setCustomError(`Enter ${MIN_DECK_INTERVAL_SECS}–${MAX_DECK_INTERVAL_SECS} seconds`)
      return
    }
    void applyInterval(parsed)
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          size="sm"
          variant="outline"
          disabled={disabled || busy}
          title={title ?? 'Update interval'}
          data-deck-interval-picker
          className="gap-1.5 text-xs font-normal"
        >
          <Clock className="size-3.5 text-fg-tertiary" />
          <span>{formatShortInterval(intervalSecs, cron)}</span>
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-56 p-1.5" data-deck-interval-menu>
        <div className="px-2 py-1 text-[11px] font-medium text-fg-tertiary">Update interval</div>
        <div className="space-y-0.5">
          {INTERVAL_PRESETS.map((preset) => {
            const active = intervalSecs === preset.secs && !cron
            return (
              <button
                key={preset.secs}
                type="button"
                disabled={busy}
                data-deck-interval-option={preset.secs}
                className={cn(
                  'flex w-full items-center justify-between rounded-md px-2 py-1.5 text-left text-xs hover:bg-layer-2',
                  active && 'bg-layer-2 font-medium text-fg-primary',
                )}
                onClick={() => void applyInterval(preset.secs)}
              >
                <span>Every {preset.label}</span>
                {active && <Check className="size-3.5 text-fg-accent" />}
              </button>
            )
          })}
          <button
            type="button"
            disabled={busy}
            data-deck-interval-option="manual"
            className={cn(
              'flex w-full items-center justify-between rounded-md px-2 py-1.5 text-left text-xs hover:bg-layer-2',
              !intervalSecs && !cron && 'bg-layer-2 font-medium text-fg-primary',
            )}
            onClick={() => void applyInterval(null)}
          >
            <span>Manual only</span>
            {!intervalSecs && !cron && <Check className="size-3.5 text-fg-accent" />}
          </button>
        </div>

        <div className="mt-1.5 border-t border-border-subtle pt-1.5 px-1">
          <label className="mb-1 block text-[11px] text-fg-tertiary" htmlFor="deck-custom-interval">
            Custom (seconds)
          </label>
          <div className="flex items-center gap-1">
            <input
              id="deck-custom-interval"
              type="number"
              min={MIN_DECK_INTERVAL_SECS}
              max={MAX_DECK_INTERVAL_SECS}
              placeholder="e.g. 45"
              value={customValue}
              onChange={(e) => {
                setCustomValue(e.target.value)
                setCustomError(null)
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault()
                  handleCustomSubmit()
                }
              }}
              data-deck-interval-custom-input
              className="w-full rounded-md border border-border-subtle bg-background px-2 py-1 text-xs outline-none focus:border-fg-accent"
            />
            <Button
              size="sm"
              variant="outline"
              disabled={busy || !customValue.trim()}
              data-deck-interval-custom-apply
              onClick={handleCustomSubmit}
            >
              Set
            </Button>
          </div>
          {customError && <p className="mt-1 text-[10px] text-danger">{customError}</p>}
        </div>
      </PopoverContent>
    </Popover>
  )
}
