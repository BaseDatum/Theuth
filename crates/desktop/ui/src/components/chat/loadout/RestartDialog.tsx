import { useState } from 'react'
import { cn } from 'cn'
import { errorText } from '@/components/settings/shared'
import { formatTokens } from '@/components/profiles/format'
import { useProfiles } from '@/components/profiles/queries'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { useIsMobile } from '@/hooks/use-mobile'
import type { SessionLoadout } from '@/rpc/bindings/method.agent.output'
import { APPLY_NOTE } from './LoadoutPanel'
import { PhoneScreen } from './PhoneScreen'
import { neverEntries, useRestartWithProfiles } from './queries'

const TITLE = 'Restart with profiles'

/** The primary button's label: it states the consequence. */
export const restartLabel = (n: number) => `Restart this chat with ${n} ${n === 1 ? 'profile' : 'profiles'}`

/**
 * Pick the profiles for a new chat and restart this one on them: `session_restart_with_profiles(session, profiles,
 * tools_extra, never)`. The engine archives this chat and starts a new one, which `onRestarted` opens. The current
 * profiles are preselected. `tools_extra` is sent as `null` (the loadout's `extra_tools` mixes the old profiles' own
 * tools in, so it cannot be handed back as the extras); `never` carries what this chat forbade, so a restart never
 * widens it (`null` when nothing was forbidden). Dialog on desktop and iPad, full-screen sheet on a phone.
 */
export function RestartDialog({
  session,
  loadout,
  running,
  onClose,
  onRestarted,
}: {
  session: string
  loadout: SessionLoadout | undefined
  running: boolean
  onClose: () => void
  onRestarted: (newSession: string) => void
}) {
  const mobile = useIsMobile()
  const profiles = useProfiles()
  const [picked, setPicked] = useState<string[] | null>(null)
  const never = loadout ? neverEntries(loadout) : []
  const restart = useRestartWithProfiles(session, { onSuccess: onRestarted })

  const listed = profiles.data
  // Until the owner touches a chip: the profiles this chat runs on that are still saved (a deleted one cannot be resolved).
  const selected = picked ?? (listed && loadout ? loadout.profiles.filter((p) => listed.some((l) => l.name === p)) : [])
  const toggle = (name: string) => setPicked(selected.includes(name) ? selected.filter((n) => n !== name) : [...selected, name])
  const go = () => restart.mutate({ profiles: selected, tools_extra: null, never: never.length > 0 ? never : null })
  const label = selected.length === 0 ? 'Pick at least one profile' : restartLabel(selected.length)

  const body = (
    <div className="flex min-w-0 flex-col gap-4">
      {mobile && <p className="text-[13px] text-fg-secondary">{APPLY_NOTE}</p>}
      {profiles.isPending ? (
        <p role="status" className="text-sm text-fg-tertiary">Loading profiles…</p>
      ) : profiles.isError ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-sm">
          <p className="text-danger">Could not load profiles: {errorText(profiles.error)}</p>
          <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={() => void profiles.refetch()}>
            Try again
          </Button>
        </div>
      ) : profiles.data.length === 0 ? (
        <p className="text-sm text-fg-secondary">No profiles yet. Create one in Settings › Agent › Profiles.</p>
      ) : (
        <div role="group" aria-label="Profiles" className="flex flex-wrap gap-2">
          {profiles.data.map((p) => {
            const on = selected.includes(p.name)
            return (
              <button
                key={p.name}
                type="button"
                aria-pressed={on}
                title={p.description ?? undefined}
                onClick={() => toggle(p.name)}
                className={cn(
                  'flex max-w-full min-w-0 items-baseline gap-2 rounded-full border px-3 py-1.5 text-left text-sm outline-none transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:min-h-11 pointer-coarse:items-center',
                  on ? 'border-fg-accent bg-fg-accent text-primary-foreground' : 'border-border bg-layer-1 text-fg-primary hover:bg-layer-2',
                )}
              >
                <span className="min-w-0 truncate font-mono">{p.name}</span>
                <span className={cn('shrink-0 text-xs tabular-nums', on ? 'text-primary-foreground/80' : 'text-fg-secondary')} title={`measured for ${p.token_model}`}>
                  {formatTokens(p.token_size)}
                </span>
              </button>
            )
          })}
        </div>
      )}
      <ul className="flex flex-col gap-1 text-xs text-fg-secondary">
        <li>This chat is archived: it stays in your history. The new chat opens right away.</li>
        {running && <li>The turn in progress is stopped.</li>}
        {never.length > 0 && <li>What this chat never allows carries over.</li>}
        <li>Stacked profiles give the most permissive state per group.</li>
      </ul>
      {restart.isError && (
        <p role="alert" className="text-sm text-danger">
          {errorText(restart.error)}
        </p>
      )}
    </div>
  )
  const primary = (
    <Button className="w-full pointer-coarse:min-h-11 sm:w-auto" disabled={selected.length === 0 || restart.isPending} onClick={go}>
      {restart.isPending ? 'Restarting…' : label}
    </Button>
  )

  if (mobile)
    return (
      <PhoneScreen label={TITLE} onClose={onClose} footer={primary}>
        {body}
      </PhoneScreen>
    )
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{TITLE}</DialogTitle>
          <DialogDescription>{APPLY_NOTE}</DialogDescription>
        </DialogHeader>
        {body}
        <DialogFooter>
          <Button variant="outline" className="pointer-coarse:min-h-11" onClick={onClose}>
            Cancel
          </Button>
          {primary}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
