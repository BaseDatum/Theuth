import { useRef, type KeyboardEvent } from 'react'
import { cn } from 'cn'
import { GROUP_STATES, groupLabel, stateLabel } from '@/components/profiles/format'
import type { GroupState } from '@/rpc/bindings/method.agent.input'

const SELECTED: Record<GroupState, string> = {
  included: 'bg-fg-accent text-primary-foreground',
  on_request: 'bg-info-bg text-fg-primary ring-1 ring-inset ring-info-border',
  off: 'bg-layer-3 text-fg-primary',
}

/**
 * The three-state control of one tool group: Included / On request / Off, a radio group (one tab stop, arrows move
 * and select, Home/End jump). The accessible name of the group and of each radio names the group, so a screen reader
 * hears "Files, Included". Fills the width it is given (three equal segments), so it works in a row or stacked; 44 px
 * tall segments on a coarse pointer.
 */
export function GroupStateControl({
  group,
  label,
  value,
  onChange,
  disabled = false,
  className,
}: {
  /** The engine's group id. */
  group: string
  /** The shown name; defaults to a readable form of the id. */
  label?: string
  value: GroupState
  onChange: (next: GroupState) => void
  disabled?: boolean
  className?: string
}) {
  const name = label ?? groupLabel(group)
  const refs = useRef<(HTMLButtonElement | null)[]>([])

  function onKeyDown(e: KeyboardEvent<HTMLButtonElement>, i: number) {
    const last = GROUP_STATES.length - 1
    const next = { ArrowRight: i === last ? 0 : i + 1, ArrowDown: i === last ? 0 : i + 1, ArrowLeft: i === 0 ? last : i - 1, ArrowUp: i === 0 ? last : i - 1, Home: 0, End: last }[e.key]
    if (next === undefined) return
    e.preventDefault()
    onChange(GROUP_STATES[next]!)
    refs.current[next]?.focus()
  }

  return (
    <div
      role="radiogroup"
      aria-label={`${name} state`}
      aria-disabled={disabled || undefined}
      data-group={group}
      className={cn('grid w-full min-w-0 grid-cols-[1fr_1.35fr_1fr] gap-0.5 rounded-lg border border-border-subtle bg-layer-1 p-0.5', className)}
    >
      {GROUP_STATES.map((state, i) => {
        const on = state === value
        return (
          <button
            key={state}
            ref={(el) => {
              refs.current[i] = el
            }}
            type="button"
            role="radio"
            aria-checked={on}
            aria-label={`${name}: ${stateLabel(state)}`}
            data-state={state}
            disabled={disabled}
            tabIndex={on ? 0 : -1}
            onClick={() => !on && onChange(state)}
            onKeyDown={(e) => onKeyDown(e, i)}
            className={cn(
              'min-h-9 min-w-0 rounded-md px-1.5 py-1 text-[13px] leading-tight font-medium whitespace-nowrap transition-colors pointer-coarse:min-h-11',
              'outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:opacity-50',
              on ? SELECTED[state] : 'text-fg-secondary hover:bg-layer-2 hover:text-fg-primary',
            )}
          >
            {stateLabel(state)}
          </button>
        )
      })}
    </div>
  )
}
