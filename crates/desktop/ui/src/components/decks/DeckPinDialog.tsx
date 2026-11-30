import { PinOff, Search, Slash } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { LEGACY_COLORS } from '@/lib/project-style'
import { cn } from '@/lib/utils'
import {
  DECK_PIN_COLORS,
  DEFAULT_DECK_PIN_ICON,
  deckPinColorClass,
  deckPinIcon,
  deckPinSwatchClass,
  searchDeckPinIcons,
} from './DeckPinIcons'
import type { DeckPin } from './types'

export type DeckPinSaveValues = {
  icon: string
  color: string | null
  label: string | null
}

export type DeckPinDialogProps = {
  open: boolean
  onOpenChange(open: boolean): void
  deckTitle: string
  /** Existing pin metadata when customizing an already-pinned Deck; `null`/`undefined` when pinning. */
  pin?: DeckPin | null
  /** Focus the label input when opened (used by rail "Rename label"). */
  focusLabel?: boolean
  busy?: boolean
  onSave(values: DeckPinSaveValues): void | Promise<void>
  onUnpin?(): void | Promise<void>
}

/**
 * Searchable Lucide icon + mineral accent colour + optional sidebar label picker for pinning a Deck.
 * Reuses the app's `--project-*` colour palette from `project-style.ts` (matching `ProjectStyle.tsx`).
 */
export function DeckPinDialog({
  open,
  onOpenChange,
  deckTitle,
  pin,
  focusLabel = false,
  busy = false,
  onSave,
  onUnpin,
}: DeckPinDialogProps) {
  const isEditing = Boolean(pin)
  const [icon, setIcon] = useState(pin?.icon || DEFAULT_DECK_PIN_ICON)
  const [color, setColor] = useState<string | null>(
    pin?.color ? (LEGACY_COLORS[pin.color] ?? pin.color) : null,
  )
  const [label, setLabel] = useState(pin?.label ?? '')
  const [query, setQuery] = useState('')
  const labelRef = useRef<HTMLInputElement>(null)
  const searchRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    if (!open) return
    setIcon(pin?.icon || DEFAULT_DECK_PIN_ICON)
    setColor(pin?.color ? (LEGACY_COLORS[pin.color] ?? pin.color) : null)
    setLabel(pin?.label ?? '')
    setQuery('')
    requestAnimationFrame(() => {
      if (focusLabel) labelRef.current?.focus()
      else searchRef.current?.focus()
    })
  }, [open, pin?.icon, pin?.color, pin?.label, focusLabel])

  const filteredIcons = useMemo(() => searchDeckPinIcons(query), [query])
  const PreviewIcon = deckPinIcon(icon)
  const previewColor = deckPinColorClass(color)
  const previewTitle = label.trim() || deckTitle || 'Untitled Deck'

  const submit = () => {
    if (busy) return
    void onSave({
      icon: icon || DEFAULT_DECK_PIN_ICON,
      color,
      label: label.trim() || null,
    })
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className="flex max-h-[85vh] w-[420px] max-w-[calc(100%-2rem)] flex-col gap-3 p-4"
        data-deck-pin-dialog
      >
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 text-sm">
            <PreviewIcon className={cn('size-4 shrink-0', previewColor ?? 'text-fg-secondary')} aria-hidden />
            <span className="truncate">{isEditing ? 'Customize pinned deck' : 'Pin deck to sidebar'}</span>
          </DialogTitle>
        </DialogHeader>

        {/* Live sidebar row preview */}
        <div className="flex items-center gap-2 rounded-[10px] border border-border-subtle bg-sidebar px-2.5 py-2 text-sm text-sidebar-foreground">
          <PreviewIcon className={cn('size-4 shrink-0', previewColor ?? 'text-fg-secondary')} aria-hidden />
          <span className="min-w-0 flex-1 truncate font-medium" data-deck-pin-preview>
            {previewTitle}
          </span>
        </div>

        {/* Optional sidebar label override */}
        <div className="space-y-1">
          <label htmlFor="deck-pin-label" className="text-xs font-medium text-fg-secondary">
            Sidebar label <span className="font-normal text-fg-tertiary">(optional)</span>
          </label>
          <Input
            id="deck-pin-label"
            ref={labelRef}
            value={label}
            maxLength={80}
            placeholder={deckTitle || 'Untitled Deck'}
            onChange={(e) => setLabel(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                submit()
              }
            }}
            className="h-8 text-xs"
            data-deck-pin-label-input
          />
        </div>

        {/* Accent colour picker (reusing project-style mineral tokens) */}
        <div className="space-y-1">
          <div className="text-xs font-medium text-fg-secondary">Accent colour</div>
          <div role="radiogroup" aria-label="Accent colour" className="flex flex-wrap items-center gap-1">
            <button
              type="button"
              role="radio"
              aria-checked={color === null}
              aria-label="Default colour"
              title="Default colour"
              disabled={busy}
              className="flex size-8 items-center justify-center rounded-md hover:bg-accent"
              onClick={() => setColor(null)}
              data-deck-pin-color="default"
            >
              <span
                className={cn(
                  'flex size-5 items-center justify-center rounded-full border border-border text-fg-tertiary',
                  color === null && 'ring-2 ring-ring ring-offset-2 ring-offset-background',
                )}
              >
                <Slash className="size-3" />
              </span>
            </button>
            {DECK_PIN_COLORS.map((key) => {
              const selected = color === key
              const nice = key[0]!.toUpperCase() + key.slice(1)
              return (
                <button
                  key={key}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  aria-label={nice}
                  title={nice}
                  disabled={busy}
                  className="flex size-8 items-center justify-center rounded-md hover:bg-accent"
                  onClick={() => setColor(key)}
                  data-deck-pin-color={key}
                >
                  <span
                    className={cn(
                      'size-5 rounded-full',
                      deckPinSwatchClass(key),
                      selected && 'ring-2 ring-ring ring-offset-2 ring-offset-background',
                    )}
                  />
                </button>
              )
            })}
          </div>
        </div>

        {/* Searchable icon grid */}
        <div className="flex min-h-0 flex-1 flex-col gap-1.5">
          <div className="relative">
            <Search
              className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-tertiary"
              aria-hidden
            />
            <Input
              ref={searchRef}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Search icons (e.g. rocket, chart, server, fire)…"
              aria-label="Search icons"
              className="h-8 pl-8 text-xs"
              data-deck-pin-icon-search
            />
          </div>

          <div
            role="radiogroup"
            aria-label="Icon"
            className="grid max-h-56 grid-cols-8 gap-1 overflow-y-auto rounded-lg border border-border-subtle bg-layer-1/40 p-1.5"
            data-deck-pin-icon-grid
          >
            {filteredIcons.map((entry) => {
              const Icon = entry.icon
              const selected = icon === entry.key
              return (
                <button
                  key={entry.key}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  aria-label={entry.label}
                  title={`${entry.label} (${entry.key})`}
                  disabled={busy}
                  className={cn(
                    'flex size-9 items-center justify-center rounded-md transition-colors hover:bg-accent',
                    selected && 'bg-accent ring-1 ring-ring',
                  )}
                  onClick={() => setIcon(entry.key)}
                  data-deck-pin-icon={entry.key}
                >
                  <Icon className={cn('size-4', previewColor ?? 'text-foreground')} />
                </button>
              )
            })}
            {filteredIcons.length === 0 && (
              <p
                className="col-span-full py-6 text-center text-xs text-fg-tertiary"
                data-deck-pin-no-icons
              >
                No icons matching &ldquo;{query.trim()}&rdquo;
              </p>
            )}
          </div>
        </div>

        <DialogFooter className="flex-row items-center justify-between gap-2 pt-1 sm:justify-between">
          <div>
            {isEditing && onUnpin && (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="text-danger hover:text-danger"
                disabled={busy}
                onClick={() => void onUnpin()}
                data-deck-pin-unpin-btn
              >
                <PinOff className="size-3.5" /> Unpin
              </Button>
            )}
          </div>
          <div className="flex items-center gap-1.5">
            <Button type="button" variant="ghost" size="sm" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="button" size="sm" disabled={busy} onClick={submit} data-deck-pin-save-btn>
              {isEditing ? 'Save' : 'Pin to sidebar'}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
