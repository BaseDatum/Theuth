import { useKeyboardInset } from '@/lib/mobile'
import { useUnlockRequests } from '@/store/unlock-requests'
import { UnlockRequestCard } from './UnlockCard'

/**
 * 221 §9.4: the unlock cards agents' calls are waiting on, above every route (the request belongs to no chat: a
 * connection is engine-wide). Answering one, declining it, or its `ExternalUnlockResolved` from elsewhere drops it.
 * Uses `useKeyboardInset` + `--visible-band` so the card lifts above the iOS software keyboard instead of hiding
 * behind it when the password field is focused.
 */
export function UnlockHost() {
  const pending = useUnlockRequests((s) => s.pending)
  const inset = useKeyboardInset()
  if (pending.length === 0) return null
  return (
    <div
      data-unlock-host=""
      className="fixed right-4 z-50 flex w-96 max-w-[calc(100vw-2rem)] flex-col gap-2 overflow-y-auto overscroll-contain"
      style={
        inset > 0
          ? {
              bottom: `calc(${inset}px + var(--safe-bottom) + 0.75rem)`,
              maxHeight: 'calc(var(--visible-band, 100dvh) - var(--safe-top, 0px) - 1.5rem)',
            }
          : {
              bottom: 'calc(3rem + var(--safe-bottom))',
              maxHeight: 'calc(var(--visible-band, 100dvh) - var(--safe-top, 0px) - var(--safe-bottom, 0px) - 3.75rem)',
            }
      }
      role="region"
      aria-label="Unlock requests"
    >
      {pending.map((r) => (
        <UnlockRequestCard key={r.id} request={r} onDone={() => useUnlockRequests.getState().resolve(r.id)} />
      ))}
    </div>
  )
}
