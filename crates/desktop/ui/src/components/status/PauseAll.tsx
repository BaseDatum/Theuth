// The master kill switch in the status bar (desktop and iPad) and on the phone line. Idle: a small "Pause" button whose
// popover is the stray-hit guard (pausing ends running turns, and they are not replayed). Paused: one "Automation
// paused · Resume" chip. Unknown (the read failed): a quiet "Pause state unknown" button whose popover offers Retry and
// Pause everything, never Resume: pausing is idempotent, so pausing without knowing is harmless (and must stay
// possible exactly when the engine is too loaded to answer), while resuming blind could restart what the owner stopped.
// All read and write only through `usePauseAll`, so Settings and the chat banner follow.

import { ChevronUp, Pause } from 'lucide-react'
import { useState } from 'react'
import { Button } from '@/components/ui/button'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { cn } from '@/lib/utils'
import { type PauseAllView, pausedWhen, usePauseAll } from '@/store/pause-all'

/** The amber the public-share pill uses (`--share-amber`): this palette's `--status-warning-*` is blue. */
export const PAUSED_TINT = 'linear-gradient(color-mix(in oklab, var(--share-amber) 18%, transparent), color-mix(in oklab, var(--share-amber) 18%, transparent))'

const FOCUS = 'outline-hidden focus-visible:ring-2 focus-visible:ring-ring'

/** Whether the bar or line is tinted: the switch is available and thrown. */
export function usePausedTint(): boolean {
  const p = usePauseAll()
  return p.available && p.paused && !p.unknown
}

/** `phone`: the 14 px line's sizing and a finger-sized target around the chip or button. */
export function PauseAllStatus({ phone = false }: { phone?: boolean }) {
  const p = usePauseAll()
  if (!p.available) return null
  if (p.unknown) return <UnknownControl p={p} phone={phone} />
  return p.paused ? <ResumeChip p={p} phone={phone} /> : <PauseButton p={p} phone={phone} />
}

function Reach({ phone }: { phone: boolean }) {
  // A finger-sized target over the 14 px line, without growing the band.
  return phone ? <span aria-hidden className="absolute -inset-x-2 top-1/2 h-11 -translate-y-1/2" /> : null
}

function PauseButton({ p, phone }: { p: PauseAllView; phone: boolean }) {
  const [open, setOpen] = useState(false)
  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        if (o) p.clearError()
        setOpen(o)
      }}
    >
      <PopoverTrigger asChild>
        <button
          type="button"
          data-pause-all="pause"
          aria-label="Pause agents"
          className={cn(
            'relative inline-flex shrink-0 items-center gap-1 rounded px-1.5 font-medium text-fg-secondary hover:bg-layer-2 hover:text-foreground',
            phone ? 'h-[14px] text-[10px]' : 'h-[16px] text-[11px] ios:text-[10px]',
            FOCUS,
          )}
        >
          <Reach phone={phone} />
          <Pause aria-hidden className={phone ? 'size-2.5' : 'size-3 ios:size-2.5'} />
          Pause
        </button>
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="end"
        sideOffset={6}
        data-pause-all-popover=""
        className="flex w-auto max-w-[calc(100vw-16px)] flex-wrap items-center gap-x-3 gap-y-2 rounded-lg border-border bg-card p-2 pl-3 text-xs text-foreground shadow-lg"
      >
        <p>Pause agent automation on all your machines?</p>
        <Button type="button" size="sm" variant="destructive" className="pointer-coarse:min-h-11" disabled={p.pending} onClick={() => void p.set(true)}>
          Pause everything
        </Button>
        {p.error && (
          <p role="alert" className="basis-full text-destructive">
            {p.error}
          </p>
        )}
      </PopoverContent>
    </Popover>
  )
}

/** The state is unknown: the trigger reads as a button that opens something; the popover is the Pause guard plus Retry. */
function UnknownControl({ p, phone }: { p: PauseAllView; phone: boolean }) {
  const [open, setOpen] = useState(false)
  return (
    <>
      {/* Announces the change: the Resume chip's live region went away with the chip. Beside the button, not around it. */}
      <span role="status" className="sr-only">
        Pause state unknown
      </span>
      <Popover
        open={open}
        onOpenChange={(o) => {
          if (o) p.clearError()
          setOpen(o)
        }}
      >
        <PopoverTrigger asChild>
          <button
            type="button"
            data-pause-all="unknown"
            aria-label="Pause state unknown, open options"
            title="The engine did not answer for the pause state."
            className={cn(
              'relative inline-flex shrink-0 items-center gap-1 rounded px-1.5 font-medium whitespace-nowrap text-fg-tertiary hover:bg-layer-2 hover:text-foreground',
              phone ? 'h-[14px] text-[10px]' : 'h-[16px] text-[11px] ios:text-[10px]',
              FOCUS,
            )}
          >
            <Reach phone={phone} />
            Pause state unknown
            <ChevronUp aria-hidden className={phone ? 'size-2.5' : 'size-3 ios:size-2.5'} />
          </button>
        </PopoverTrigger>
        <PopoverContent
          side="top"
          align="end"
          sideOffset={6}
          data-pause-all-popover=""
          className="flex w-auto max-w-[calc(100vw-16px)] flex-wrap items-center gap-x-3 gap-y-2 rounded-lg border-border bg-card p-2 pl-3 text-xs text-foreground shadow-lg"
        >
          <p>Pause state unknown.</p>
          <Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={p.retrying} aria-busy={p.retrying} onClick={() => void p.retry()}>
            Retry
          </Button>
          <Button type="button" size="sm" variant="destructive" className="pointer-coarse:min-h-11" disabled={p.pending} onClick={() => void p.set(true)}>
            Pause everything
          </Button>
          {p.error && (
            <p role="alert" className="basis-full text-destructive">
              {p.error}
            </p>
          )}
        </PopoverContent>
      </Popover>
    </>
  )
}

function ResumeChip({ p, phone }: { p: PauseAllView; phone: boolean }) {
  return (
    <>
      {/* The live region sits beside the button, not around it: a status role over a control hides its own name. The
          button's name already says "Automation paused", so the region adds only when and where. */}
      <span role="status" className="sr-only">
        {pausedWhen(p)}
      </span>
      <button
        type="button"
        data-pause-all="paused"
        aria-label="Automation paused · Resume automation"
        title={`${pausedWhen(p)} · click to resume`}
        disabled={p.pending}
        onClick={() => void p.set(false)}
        className={cn(
          'relative inline-flex shrink-0 items-center gap-1 rounded border border-[color-mix(in_oklab,var(--share-amber)_60%,transparent)] bg-[color-mix(in_oklab,var(--share-amber)_24%,transparent)] px-1.5 font-medium whitespace-nowrap text-foreground hover:bg-[color-mix(in_oklab,var(--share-amber)_36%,transparent)] disabled:opacity-60',
          phone ? 'h-[14px] text-[10px]' : 'h-[16px] text-[11px] ios:text-[10px]',
          FOCUS,
        )}
      >
        <Reach phone={phone} />
        <Pause aria-hidden className={phone ? 'size-2.5' : 'size-3 ios:size-2.5'} />
        {/* A crowded desktop bar (narrow end, 768–800 px) drops the prefix first; "Resume" stays. The phone line has room. */}
        <span className={phone ? undefined : 'max-[800px]:hidden'}>Automation paused · </span>
        Resume
      </button>
      {p.error && (
        <span role="alert" className="max-w-56 shrink truncate text-danger" title={p.error}>
          {p.error}
        </span>
      )}
    </>
  )
}
