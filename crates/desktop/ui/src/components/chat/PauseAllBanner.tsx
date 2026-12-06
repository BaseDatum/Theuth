import { Pause } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { usePauseAll } from '@/store/pause-all'

/**
 * Above every chat composer while the master kill switch is thrown (`store/pause-all.ts`). The composer stays usable:
 * what is sent waits on the engine until Resume. It reads and writes the same state as the status bar and Settings.
 */
export function PauseAllBanner() {
  const p = usePauseAll()
  if (!p.available || !p.paused) return null
  return (
    <div data-pause-all-banner="" className="mb-2 flex flex-col gap-1">
      <div
        role="status"
        className="flex flex-wrap items-center gap-x-2 gap-y-1 rounded-xl border border-[color-mix(in_oklab,var(--share-amber)_50%,transparent)] bg-[color-mix(in_oklab,var(--share-amber)_14%,transparent)] px-3 py-2 text-sm"
      >
        <Pause className="size-4 shrink-0 text-[var(--share-amber)]" aria-hidden="true" />
        <span className="min-w-0 flex-1 basis-48 text-foreground">Everything is paused. Messages you send wait until you resume.</span>
        <Button type="button" size="sm" variant="outline" className="pointer-coarse:min-h-11" disabled={p.pending} onClick={() => void p.set(false)}>
          Resume
        </Button>
      </div>
      {p.error && (
        <p role="alert" className="px-1 text-[13px] text-destructive">
          {p.error}
        </p>
      )}
    </div>
  )
}
