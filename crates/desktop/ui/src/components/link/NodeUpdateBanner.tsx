// The node this device is attached to is updating (a phone paired to one engine): its socket goes down for the restart and
// comes back by itself, and nothing here may read as an error. The banner says what stage the node is at (the relay's
// stage record, polled by `useUpdateProgress`) and clears itself when the node answers on the new version.

import { useEffect } from 'react'
import { Stepper, useWindowRow } from '@/components/settings/NodeUpdates'
import { bannerLine, stageWord, vee } from '@/components/settings/node-update'
import { Button } from '@/components/ui/button'
import { isIpad, isMobile } from '@/lib/platform'
import { useEngines } from '@/link/engines'
import { type UpdateWindow, useUpdateWindow, windowMs } from '@/store/update-window'

/** A finished update stays on screen this long. */
const DONE_MS = 6_000

const deviceWord = (): string => (isIpad() ? 'This iPad' : isMobile() ? 'This phone' : 'This device')

/**
 * Shown while the engine this window talks to is updating. That is the phone's only node, and still useful with other
 * engines on the device: the one on screen is going away on purpose and says so.
 */
export function NodeUpdateBanner() {
  const active = useEngines((s) => s.active)
  const win = useUpdateWindow((s) => Object.values(s.windows).find((w) => w.engine === active))
  return win ? <Banner win={win} /> : null
}

function Banner({ win }: { win: UpdateWindow }) {
  const { end, extend } = useUpdateWindow.getState()
  const { m, stage } = useWindowRow({
    // The engine this window covers is the one asked: before its first answer the banner knows only what the press knew.
    status: { peer: win.peer, name: win.name, state: 'available', current_version: win.from, latest_version: win.to, applied: false, can_update: true },
    isSelf: true,
    win,
    owner: true,
  })
  const name = win.name ?? 'this node'
  const done = m.kind === 'rejoined'
  useEffect(() => {
    if (!done) return
    const t = setTimeout(() => end(win.peer), DONE_MS)
    return () => clearTimeout(t)
  }, [done, end, win.peer])
  if (m.kind !== 'updating' && m.kind !== 'restarting' && m.kind !== 'rejoined' && m.kind !== 'failed' && m.kind !== 'timeout') return null

  const progress = m.kind === 'updating' || m.kind === 'restarting'
  const text = progress
    ? bannerLine(name, stageWord({ stage, win }, m.step ?? 'restarting'), deviceWord())
    : done
      ? `Updated ${name}${m.version ? ` to ${vee(m.version)}` : ''}.`
      : m.kind === 'failed'
        ? `The update of ${name} did not finish. ${m.note ?? ''}`
        : `No word from ${name} yet. ${m.note ?? ''}`
  return (
    <div className="mx-auto w-full shrink-0 px-4 py-1 md:max-w-[768px]">
      <div
        role="status"
        aria-live="polite"
        data-node-update-banner={m.kind}
        className="min-w-0 rounded-lg border border-info-border/40 bg-info-bg px-3 py-2 text-[13px] break-words text-foreground"
      >
        <p>{text}</p>
        {m.step && !done && <Stepper step={m.step} active={progress} />}
        {(m.kind === 'failed' || m.kind === 'timeout') && (
          <div className="mt-2 flex flex-wrap gap-2">
            {m.kind === 'timeout' && (
              <Button size="sm" variant="outline" className="pointer-coarse:min-h-11" onClick={() => extend(win.peer, Date.now() + windowMs())}>
                Keep waiting
              </Button>
            )}
            <Button size="sm" variant="ghost" className="pointer-coarse:min-h-11" onClick={() => end(win.peer)}>
              Dismiss
            </Button>
          </div>
        )}
      </div>
    </div>
  )
}
