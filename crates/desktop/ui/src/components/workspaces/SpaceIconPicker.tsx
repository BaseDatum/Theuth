import { ICONS } from '@/lib/project-style'
import { cn } from '@/lib/utils'

/** Allow-listed Lucide icon picker matching `crates/agent/src/project.rs` (`ICONS`). */
export function SpaceIconPicker({
  value,
  onChange,
  disabled = false,
}: {
  value: string | null | undefined
  onChange(icon: string | undefined): void
  disabled?: boolean
}) {
  return (
    <div role="radiogroup" aria-label="Icon" className="grid grid-cols-8 gap-1">
      <button
        type="button"
        role="radio"
        aria-checked={!value}
        aria-label="No icon"
        title="Default icon"
        disabled={disabled}
        onClick={() => onChange(undefined)}
        className={cn(
          'flex size-7 items-center justify-center rounded-md border border-transparent text-[10px] text-fg-tertiary hover:bg-accent hover:text-fg-primary',
          !value && 'border-border bg-accent text-fg-primary',
        )}
      >
        ×
      </button>
      {Object.entries(ICONS).map(([key, Icon]) => {
        const selected = value === key
        return (
          <button
            key={key}
            type="button"
            role="radio"
            aria-checked={selected}
            aria-label={key}
            title={key}
            disabled={disabled}
            onClick={() => onChange(key)}
            className={cn(
              'flex size-7 items-center justify-center rounded-md border border-transparent text-fg-secondary hover:bg-accent hover:text-fg-primary',
              selected && 'border-border bg-accent text-fg-primary',
            )}
          >
            <Icon className="size-3.5" aria-hidden />
          </button>
        )
      })}
    </div>
  )
}
