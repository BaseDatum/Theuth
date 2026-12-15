import { useQueryClient } from '@tanstack/react-query'
import { type KeyboardEvent, useRef, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { bgColorFor, ICONS, PROJECT_COLOR_KEYS, type ProjectColorKey, colorFor, iconFor, resolveColorKey, useProjectStyles } from '@/lib/project-style'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { ProjectStyle } from "@/rpc/bindings/method.agent.output"

export type ProjectColorPickerSize = 'lg' | 'md' | 'sm'
export type ProjectIconPickerSize = 'lg' | 'md'

const ICON_NAMES = Object.keys(ICONS)

const PICKER_SIZES: Record<ProjectColorPickerSize, { gap: string; button: string; swatch: string; noneText: string }> = {
  lg: { gap: 'gap-0.5', button: 'size-11', swatch: 'size-5', noneText: 'text-[10px]' },
  md: { gap: 'gap-1', button: 'size-8 pointer-coarse:size-10', swatch: 'size-5', noneText: 'text-[10px]' },
  sm: { gap: 'gap-1', button: 'size-6', swatch: 'size-4', noneText: 'text-[9px]' },
}

const ICON_PICKER_SIZES: Record<ProjectIconPickerSize, { grid: string; button: string; icon: string }> = {
  lg: { grid: 'grid-cols-6 gap-0.5', button: 'size-11', icon: 'size-5' },
  md: { grid: 'grid-cols-6 gap-1 sm:grid-cols-8', button: 'size-9 sm:size-8 pointer-coarse:size-10', icon: 'size-4' },
}

/** Arrow / Home / End navigation within a radiogroup of buttons; moves focus and selects the target radio. */
function handleRadioGroupKeyDown(
  e: KeyboardEvent<HTMLDivElement>,
  container: HTMLDivElement | null,
  columns: number,
  selectIndex: (index: number) => void,
) {
  if (!container) return
  const radios = [...container.querySelectorAll<HTMLButtonElement>('[role="radio"]:not(:disabled)')]
  if (radios.length === 0) return
  const current = radios.indexOf(document.activeElement as HTMLButtonElement)
  if (current < 0) return
  let next: number | null = null
  if (e.key === 'ArrowRight') next = (current + 1) % radios.length
  else if (e.key === 'ArrowLeft') next = (current - 1 + radios.length) % radios.length
  else if (e.key === 'ArrowDown') next = (current + columns) % radios.length
  else if (e.key === 'ArrowUp') next = (current - columns + radios.length) % radios.length
  else if (e.key === 'Home') next = 0
  else if (e.key === 'End') next = radios.length - 1
  if (next === null) return
  e.preventDefault()
  radios[next]?.focus()
  selectIndex(next)
}

/**
 * Allow-listed Lucide icon picker shared by project creation and project styling dialogs.
 * Icons tint live with `color` through theme-following `text-project-*` tokens.
 */
export function ProjectIconPicker({
  value,
  onChange,
  color,
  size = 'lg',
  disabled = false,
  className,
}: {
  value: string | null | undefined
  onChange(icon: string | undefined): void
  color?: string | null | undefined
  size?: ProjectIconPickerSize
  disabled?: boolean
  className?: string
}) {
  const groupRef = useRef<HTMLDivElement>(null)
  const sz = ICON_PICKER_SIZES[size]
  const cols = size === 'lg' ? 6 : 6

  return (
    <div
      ref={groupRef}
      role="radiogroup"
      aria-label="Icon"
      className={cn('grid', sz.grid, className)}
      onKeyDown={(e) =>
        handleRadioGroupKeyDown(e, groupRef.current, cols, (index) => {
          const picked = ICON_NAMES[index]
          if (picked) onChange(picked)
        })
      }
    >
      {Object.entries(ICONS).map(([name, Icon]) => {
        const selected = value === name
        return (
          <button
            key={name}
            type="button"
            role="radio"
            aria-checked={selected}
            aria-label={name}
            title={name}
            disabled={disabled}
            className={cn(
              'flex items-center justify-center rounded-md outline-hidden hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring',
              sz.button,
              selected && 'bg-accent ring-1 ring-ring',
            )}
            onClick={() => onChange(name)}
          >
            <Icon className={cn(sz.icon, colorFor(color))} aria-hidden />
          </button>
        )
      })}
    </div>
  )
}

/**
 * Mineral palette colour picker shared by project styling and workspaces. Swatches use theme-following `bg-project-*`
 * utilities so they switch automatically between light and dark mode.
 */
export function ProjectColorPicker({
  value,
  onChange,
  allowNone = false,
  size = 'lg',
  disabled = false,
  className,
}: {
  value: string | null | undefined
  onChange(color: ProjectColorKey | undefined): void
  allowNone?: boolean
  size?: ProjectColorPickerSize
  disabled?: boolean
  className?: string
}) {
  const groupRef = useRef<HTMLDivElement>(null)
  const selectedKey = resolveColorKey(value)
  const sz = PICKER_SIZES[size]
  const options: (ProjectColorKey | undefined)[] = allowNone ? [undefined, ...PROJECT_COLOR_KEYS] : [...PROJECT_COLOR_KEYS]

  return (
    <div
      ref={groupRef}
      role="radiogroup"
      aria-label="Colour"
      className={cn('flex flex-wrap', sz.gap, className)}
      onKeyDown={(e) =>
        handleRadioGroupKeyDown(e, groupRef.current, 1, (index) => {
          if (index >= 0 && index < options.length) onChange(options[index])
        })
      }
    >
      {allowNone && (
        <button
          type="button"
          role="radio"
          aria-checked={selectedKey === undefined}
          aria-label="No colour"
          title="No colour"
          disabled={disabled}
          className={cn(
            'flex items-center justify-center rounded-md outline-hidden hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring',
            sz.button,
          )}
          onClick={() => onChange(undefined)}
        >
          <span
            aria-hidden
            className={cn(
              'flex items-center justify-center rounded-full border border-border text-fg-tertiary',
              sz.swatch,
              sz.noneText,
              selectedKey === undefined && 'ring-2 ring-ring ring-offset-2 ring-offset-background',
            )}
          >
            ×
          </span>
        </button>
      )}
      {PROJECT_COLOR_KEYS.map((key) => {
        const selected = selectedKey === key
        const label = key[0]!.toUpperCase() + key.slice(1)
        return (
          <button
            key={key}
            type="button"
            role="radio"
            aria-checked={selected}
            aria-label={label}
            title={label}
            disabled={disabled}
            className={cn(
              'flex items-center justify-center rounded-md outline-hidden hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring',
              sz.button,
            )}
            onClick={() => onChange(key)}
          >
            <span
              className={cn(
                'rounded-full',
                sz.swatch,
                bgColorFor(key),
                selected && 'ring-2 ring-ring ring-offset-2 ring-offset-background',
              )}
            />
          </button>
        )
      })}
    </div>
  )
}

/** Live preview chip for a project's chosen icon, colour and name (falls back to neutral `Folder` and placeholder). */
export function ProjectChipPreview({
  name,
  icon,
  color,
  placeholder = 'Project name',
  className,
}: {
  name: string
  icon: string | null | undefined
  color: string | null | undefined
  placeholder?: string
  className?: string
}) {
  const Icon = iconFor(icon)
  const label = name.trim() || placeholder
  const isPlaceholder = !name.trim()
  return (
    <span
      data-project-preview=""
      data-icon={icon ?? ''}
      data-color={resolveColorKey(color) ?? ''}
      className={cn(
        'inline-flex max-w-full items-center gap-1.5 rounded-md border border-border-subtle bg-layer-2 px-2.5 py-1 text-xs font-medium',
        isPlaceholder ? 'text-fg-tertiary' : 'text-foreground',
        className,
      )}
    >
      <Icon className={cn('size-3.5 shrink-0', colorFor(color))} aria-hidden />
      <span className="min-w-0 truncate">{label}</span>
    </span>
  )
}

/**
 * A project's glyph in its colour (51 §3 as-built); a neutral `Folder` in `text-fg-tertiary` while unstyled, so the
 * slot never appears or disappears. `project === null` (Ungrouped) gets the same neutral glyph.
 */
export function ProjectIcon({ project, className }: { project: string | null; className?: string }) {
  const style = useProjectStyles()[project ?? '']
  const Icon = iconFor(style?.icon)
  return <Icon className={cn('shrink-0', colorFor(style?.color), className)} aria-hidden />
}

/**
 * The project header's "Icon & colour…" dialog: a grid of the allow-listed icons, a row of palette swatches and
 * Clear. Every tap applies at once (optimistic on the `projectStyles` cache, then a refetch); 44 px targets for touch.
 */
export function ProjectStyleDialog({ project, open, onOpenChange }: { project: string; open: boolean; onOpenChange(open: boolean): void }) {
  const api = useApi()
  const qc = useQueryClient()
  const current = useProjectStyles()[project]
  const [busy, setBusy] = useState(false)

  const apply = async (icon: string | null, color: string | null) => {
    setBusy(true)
    qc.setQueryData<ProjectStyle[]>(queryKeys.projectStyles, (rows = []) => {
      const rest = rows.filter((r) => r.name !== project)
      return icon || color ? [...rest, { name: project, icon, color }] : rest
    })
    try {
      await api.set_project_style(project, icon, color)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
      void qc.invalidateQueries({ queryKey: queryKeys.projectStyles })
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="w-fit max-w-[calc(100%-2rem)] gap-3 p-4">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 text-sm">
            <ProjectIcon project={project} className="size-4" />
            <span className="truncate">{project}</span>
          </DialogTitle>
        </DialogHeader>
        <ProjectIconPicker
          value={current?.icon}
          color={current?.color}
          disabled={busy}
          onChange={(name) => void apply(name ?? null, current?.color ?? null)}
        />
        <ProjectColorPicker
          value={current?.color}
          disabled={busy}
          onChange={(color) => void apply(current?.icon ?? null, color ?? null)}
        />
        <Button variant="ghost" size="sm" className="self-start" disabled={busy || !current} onClick={() => void apply(null, null)}>
          Clear
        </Button>
      </DialogContent>
    </Dialog>
  )
}
