import { ToggleGroup as ToggleGroupPrimitive } from 'radix-ui'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { MEMORY_MODE_LABELS } from '@/lib/memoryDefaults'
import { cn } from '@/lib/utils'
import type { MemoryMode } from '@/rpc/bindings/method.agent.output'

export { MEMORY_MODE_LABELS }
export const MEMORY_MODES: readonly MemoryMode[] = ['epochs', 'endless', 'log'] as const

/** One-line mode summaries shared by `ModeInfo` and `ModePicker`'s default tooltips so copy does not drift. */
export const MEMORY_MODE_SUMMARIES: Record<MemoryMode, string> = {
  epochs: 'Classic context windows, folded into a summary when full.',
  endless: 'Older turns summarised into a zoomable tree.',
  log: 'Older turns kept verbatim in a searchable local log.',
}

const tooltipFor = (mode: MemoryMode): string => {
  const s = MEMORY_MODE_SUMMARIES[mode].replace(/\.$/, '')
  return `${MEMORY_MODE_LABELS[mode]}: ${s.slice(0, 1).toLowerCase()}${s.slice(1)}`
}

// No module-level table built from MEMORY_MODE_LABELS: in the production bundle that import can still be
// uninitialised when this module evaluates (shared-chunk cycle), which crashed the desktop at start with
// "undefined is not an object (evaluating 'M[e]')". Compute titles at render instead.

export type ModePickerVariant = 'flat' | 'segmented'

export type ModePickerProps = {
  value: MemoryMode
  onChange(mode: MemoryMode): void
  disabled?: boolean
  /** Disable individual modes; pass a string to explain why in the item's tooltip (`title`). */
  disabledModes?: Partial<Record<MemoryMode, boolean | string>>
  /** Optional per-mode tooltip overrides when enabled. */
  titles?: Partial<Record<MemoryMode, string>>
  'aria-label'?: string
  /** Visual presentation: `'flat'` (plain underlined text tabs, default) or `'segmented'` (bordered 3-way group). */
  variant?: ModePickerVariant
  size?: 'sm' | 'default' | 'lg'
  className?: string
}

/** 3-way context mode picker (`Epochs | Fractal | Log`): flat text tabs by default, or `variant="segmented"` for bordered controls. */
export function ModePicker({
  value,
  onChange,
  disabled = false,
  disabledModes,
  titles,
  'aria-label': ariaLabel = 'Context mode',
  variant = 'flat',
  size = 'sm',
  className,
}: ModePickerProps) {
  const handleValueChange = (v: string) => {
    if (v === 'epochs' || v === 'endless' || v === 'log') onChange(v)
  }

  if (variant === 'segmented') {
    return (
      <ToggleGroup
        type="single"
        variant="outline"
        size={size}
        value={value}
        disabled={disabled}
        aria-label={ariaLabel}
        className={className}
        onValueChange={handleValueChange}
      >
        {MEMORY_MODES.map((mode) => {
          const block = disabledModes?.[mode]
          const itemDisabled = disabled || Boolean(block)
          const title = typeof block === 'string' && block ? block : (titles?.[mode] ?? tooltipFor(mode))
          return (
            <ToggleGroupItem key={mode} value={mode} disabled={itemDisabled} title={title} className="touch-manipulation pointer-coarse:min-h-10">
              {MEMORY_MODE_LABELS[mode]}
            </ToggleGroupItem>
          )
        })}
      </ToggleGroup>
    )
  }

  return (
    <ToggleGroupPrimitive.Root
      type="single"
      data-slot="toggle-group"
      data-variant="flat"
      data-size={size}
      value={value}
      disabled={disabled}
      aria-label={ariaLabel}
      className={cn('inline-flex w-fit items-center gap-3.5 px-1', className)}
      onValueChange={handleValueChange}
    >
      {MEMORY_MODES.map((mode) => {
        const block = disabledModes?.[mode]
        const itemDisabled = disabled || Boolean(block)
        const title = typeof block === 'string' && block ? block : (titles?.[mode] ?? tooltipFor(mode))
        return (
          <ToggleGroupPrimitive.Item
            key={mode}
            value={mode}
            disabled={itemDisabled}
            title={title}
            data-slot="toggle-group-item"
            data-variant="flat"
            data-size={size}
            className="cursor-pointer touch-manipulation border-b-[1.5px] border-transparent bg-transparent py-1 text-[13px] leading-none font-medium text-fg-tertiary transition-colors outline-none hover:text-fg-secondary focus-visible:rounded-xs focus-visible:ring-2 focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-45 data-[state=on]:border-foreground data-[state=on]:text-foreground pointer-coarse:min-h-10 pointer-coarse:px-1.5"
          >
            {MEMORY_MODE_LABELS[mode]}
          </ToggleGroupPrimitive.Item>
        )
      })}
    </ToggleGroupPrimitive.Root>
  )
}
