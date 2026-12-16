// Persistent viewing indicator shown on the host node whenever its desktop is being streamed
// (desktop StatusBar Popover + phone PhoneStatusLine compact Sheet).
// Mirrors `PublicSharePill` so it stays strictly on-theme.

import { Monitor } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Sheet, SheetContent, SheetTitle } from '@/components/ui/sheet'
import { stopDesktopViewing } from '@/components/window/DesktopViewingHost'
import { motionAllowed, useAnimations } from '@/lib/animations'
import { cn } from '@/lib/utils'
import { useDesktopViewing } from '@/store/desktop-viewing'

function formatDisplayLabel(id: string): string {
  const m = /^display-(\d+)$/.exec(id)
  if (m) return `Display ${m[1]}`
  if (id === 'display-main') return 'Primary display'
  return id
}

export function DesktopViewingPill({ compact = false }: { compact?: boolean }) {
  const activeViewers = useDesktopViewing((s) => s.activeViewers)
  const displays = useDesktopViewing((s) => s.displays)
  const animationsOn = useAnimations((s) => s.enabled)

  const [open, setOpen] = useState(false)
  const [stopping, setStopping] = useState(false)

  useEffect(() => {
    if (activeViewers === 0) setOpen(false)
  }, [activeViewers])

  if (activeViewers <= 0) return null

  const animate = animationsOn && motionAllowed()
  const label =
    activeViewers === 1
      ? 'Desktop being viewed'
      : `Desktop being viewed (${activeViewers})`
  const compactLabel =
    activeViewers === 1 ? 'Viewing' : `Viewing · ${activeViewers}`

  const handleStop = async () => {
    setStopping(true)
    try {
      await stopDesktopViewing()
    } finally {
      setStopping(false)
    }
  }

  const pillColors = 'border-danger/50 bg-danger/20 text-danger'
  const dotClass = cn(
    'inline-block shrink-0 rounded-full bg-danger',
    compact ? 'size-[5px]' : 'size-[7px]',
    animate && 'share-pill-breathe-fast',
  )

  const details = (
    <div className="space-y-3">
      <div className="flex items-start justify-between gap-2">
        <div className="flex items-center gap-2">
          <Monitor className="size-4 shrink-0 text-danger" />
          <div>
            <div className="text-xs font-medium text-foreground">
              {label}
            </div>
            <div className="text-[11px] text-fg-tertiary">
              {activeViewers === 1
                ? '1 active viewer stream on this machine.'
                : `${activeViewers} active viewer streams on this machine.`}
            </div>
          </div>
        </div>
      </div>

      {displays.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {displays.map((id) => (
            <span
              key={id}
              className="inline-flex items-center rounded border border-border-subtle bg-surface px-1.5 py-0.5 font-mono text-[10px] text-fg-secondary"
            >
              {formatDisplayLabel(id)}
            </span>
          ))}
        </div>
      )}

      <div className="flex justify-end border-t border-border-subtle pt-2.5">
        <button
          type="button"
          data-desktop-viewing-stop-all=""
          disabled={stopping}
          onClick={() => void handleStop()}
          className="inline-flex h-7 items-center rounded-md border border-danger/40 bg-danger/15 px-2.5 text-xs font-medium text-danger transition-colors hover:bg-danger/25 disabled:opacity-50"
        >
          {stopping ? 'Stopping…' : 'Stop viewing'}
        </button>
      </div>
    </div>
  )

  if (compact) {
    return (
      <>
        <button
          type="button"
          data-desktop-viewing-pill=""
          data-compact=""
          aria-label={label}
          onClick={() => setOpen(true)}
          className={cn(
            'relative inline-flex h-[14px] shrink-0 items-center gap-1 rounded border px-1.5 text-[10px] leading-none font-medium tabular-nums',
            pillColors,
          )}
        >
          <span
            aria-hidden
            className="absolute -inset-x-2 top-1/2 h-9 -translate-y-1/2"
          />
          <span aria-hidden className={dotClass} />
          <span className="truncate">{compactLabel}</span>
        </button>
        <Sheet open={open} onOpenChange={setOpen}>
          <SheetContent
            side="bottom"
            className="max-h-[60vh] gap-0 rounded-t-xl p-4"
            data-desktop-viewing-popover=""
            onOpenAutoFocus={(e) => e.preventDefault()}
          >
            <SheetTitle className="sr-only">Desktop being viewed</SheetTitle>
            {details}
          </SheetContent>
        </Sheet>
      </>
    )
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <span
        role="status"
        aria-live="polite"
        data-desktop-viewing-pill=""
        className={cn(
          'inline-flex h-[16px] shrink-0 items-center rounded border text-[11px] leading-none font-medium tabular-nums',
          pillColors,
        )}
      >
        <PopoverTrigger asChild>
          <button
            type="button"
            data-desktop-viewing-trigger=""
            className="inline-flex h-full items-center gap-1.5 px-1.5 outline-hidden hover:opacity-90 focus-visible:underline"
          >
            <span aria-hidden className={dotClass} />
            <span className="max-w-52 truncate">{label}</span>
          </button>
        </PopoverTrigger>
        <button
          type="button"
          data-desktop-viewing-stop=""
          disabled={stopping}
          onClick={() => void handleStop()}
          className="h-full shrink-0 border-l border-danger/50 px-1.5 opacity-85 hover:opacity-100 disabled:opacity-50"
        >
          {stopping ? '…' : 'Stop'}
        </button>
      </span>
      <PopoverContent
        side="top"
        align="end"
        sideOffset={6}
        data-desktop-viewing-popover=""
        className="w-[300px] max-w-[calc(100vw-16px)] rounded-lg border-border bg-card p-3 text-xs text-foreground shadow-lg"
      >
        {details}
      </PopoverContent>
    </Popover>
  )
}
