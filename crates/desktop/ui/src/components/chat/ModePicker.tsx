import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { MEMORY_MODE_LABELS } from '@/lib/memoryDefaults'
import type { MemoryMode } from '@/rpc/bindings/method.agent.output'

export { MEMORY_MODE_LABELS }
export const MEMORY_MODES: readonly MemoryMode[] = ['epochs', 'endless', 'log'] as const

const DEFAULT_TITLES: Record<MemoryMode, string> = {
  epochs: 'Epochs: classic context windows folded into a summary head when full',
  endless: 'Fractal: older turns summarised into a zoomable tree',
  log: 'Log: older turns kept verbatim in a searchable local log',
}

export type ModePickerProps = {
  value: MemoryMode
  onChange(mode: MemoryMode): void
  disabled?: boolean
  /** Disable individual modes; pass a string to explain why in the item's tooltip (`title`). */
  disabledModes?: Partial<Record<MemoryMode, boolean | string>>
  /** Optional per-mode tooltip overrides when enabled. */
  titles?: Partial<Record<MemoryMode, string>>
  'aria-label'?: string
  size?: 'sm' | 'default' | 'lg'
  className?: string
}

/** Segmented 3-way context mode picker (`Epochs | Fractal | Log`), sized to sit flush with `Button size="sm"` bars. */
export function ModePicker({
  value,
  onChange,
  disabled = false,
  disabledModes,
  titles,
  'aria-label': ariaLabel = 'Context mode',
  size = 'sm',
  className,
}: ModePickerProps) {
  return (
    <ToggleGroup
      type="single"
      variant="outline"
      size={size}
      value={value}
      disabled={disabled}
      aria-label={ariaLabel}
      className={className}
      onValueChange={(v) => {
        if (v === 'epochs' || v === 'endless' || v === 'log') onChange(v)
      }}
    >
      {MEMORY_MODES.map((mode) => {
        const block = disabledModes?.[mode]
        const itemDisabled = disabled || Boolean(block)
        const title = typeof block === 'string' && block ? block : (titles?.[mode] ?? DEFAULT_TITLES[mode])
        return (
          <ToggleGroupItem key={mode} value={mode} disabled={itemDisabled} title={title}>
            {MEMORY_MODE_LABELS[mode]}
          </ToggleGroupItem>
        )
      })}
    </ToggleGroup>
  )
}
