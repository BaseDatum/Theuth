// The owner's rule: a routine with no machine pinned does not run, so it says so wherever it is shown and can be pinned
// in one press. `pin_schedule(name, null)` pins to the engine serving the call; `(name, id)` to that machine.
import { Play } from 'lucide-react'
import { ATTENTION_KEY } from '@/components/hud/queries'
import { useAction } from '@/components/settings/shared'
import { routineMachines } from '@/components/tasks/home'
import { useMesh } from '@/components/tasks/queries'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { LOCAL, useEngines } from '@/link/engines'
import { type Container, container } from '@/lib/platform'
import { useSupported } from '@/rpc/capabilities'
import { KEY, useRoutinesApi } from './queries'

export const UNPINNED_TITLE = 'This routine will not run until a machine is pinned'

/** The words in this machine's parentheses: `this Mac` when the app talks to its own engine on macOS, else `this machine`. */
export const hereLabel = (local: boolean, c: Container): string => (local && c === 'macos' ? 'this Mac' : 'this machine')

/** `hereLabel` for the connection the app has now. */
export function useHereLabel(): string {
  const local = useEngines((s) => s.active === LOCAL)
  return hereLabel(local, container())
}

/** Text, not colour alone: the badge a routine with no machine pinned wears in the list and the detail. */
export function UnpinnedBadge() {
  return (
    <Badge variant="outline" className="border-danger-border font-normal text-danger" title={UNPINNED_TITLE}>
      No machine pinned
    </Badge>
  )
}

/** `pin_schedule` for one routine; a failure toasts the engine's words, success refetches the table and the inbox (the engine clears its item). */
function usePin(name: string) {
  const api = useRoutinesApi()
  return useAction((engine: string | null) => api.pin_schedule(name, engine), { keys: [KEY, ATTENTION_KEY] })
}

/** `pin_schedule` is feature-detected, not a route requirement: an engine without it keeps the Routines tab and only loses the pin actions. */
export function useCanPin(): boolean {
  return useSupported({ methods: ['pin_schedule'] })
}

/** Primary one-press fix: pins to the machine this app is connected to. */
export function RunHereButton({ name }: { name: string }) {
  const pin = usePin(name)
  if (!useCanPin()) return null
  return (
    <Button
      size="xs"
      disabled={pin.isPending}
      onClick={(e) => {
        e.preventDefault()
        e.stopPropagation()
        pin.mutate(null)
      }}
    >
      <Play /> Run on this machine
    </Button>
  )
}

/** The detail's fix: Run on this machine, and Pin to… any paired machine. */
export function PinActions({ name }: { name: string }) {
  const pin = usePin(name)
  const mesh = useMesh().data
  const here = useHereLabel()
  if (!useCanPin()) return null
  return (
    <span className="flex flex-wrap items-center gap-2">
      <Button size="xs" disabled={pin.isPending} onClick={() => pin.mutate(null)}>
        <Play /> Run on this machine
      </Button>
      <select
        aria-label="Pin to…"
        className="h-6 rounded-md border border-input bg-transparent px-1.5 text-xs"
        disabled={pin.isPending}
        value=""
        onChange={(e) => e.target.value && pin.mutate(e.target.value)}
      >
        <option value="">Pin to…</option>
        {routineMachines(mesh, null, here).map((o) => (
          <option key={o.value} value={o.value}>
            {o.label}
          </option>
        ))}
      </select>
    </span>
  )
}
