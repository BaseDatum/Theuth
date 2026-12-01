// Status-bar quiet chip for permanent webhook event endpoints (`events.<name>.<domain>`).
// Shown only while >=1 endpoint exists (active or awaiting approval); clicks open a compact popover
// with per-endpoint counters/approval state and a link to Settings › Sharing › Events.

import { useNavigate } from '@tanstack/react-router'
import { useEffect, useState } from 'react'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { motionAllowed, useAnimations } from '@/lib/animations'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import { useConnection } from '@/store/connection'
import { eventsChipModel, formatLastDelivery, isAwaitingApproval, shortenEndpointPath, useEventsStatus } from '@/store/events-status'
import { onTopic } from '@/store/sessions'

const POLL_MS = 15_000

async function refreshEvents(): Promise<void> {
  const api = useConnection.getState().api
  if (!api) return
  try {
    const [receiver, endpoints] = await Promise.all([api.events_receiver_status(), api.events_list()])
    useEventsStatus.getState().replace(receiver, endpoints)
  } catch {
    // Keep last known state on transient failure; connection reset clears it.
  }
}

export function EventsChip() {
  const supported = useQuerySupport(['events_list', 'events_receiver_status'])
  const client = useConnection((s) => s.client)
  const open = useConnection((s) => s.state === 'open')

  useEffect(() => {
    if (!open) {
      useEventsStatus.getState().reset()
      return
    }
    if (!supported || !client) return
    useEventsStatus.getState().reset()
    void refreshEvents()
    const offChanged = onTopic('share.changed@1', (e) => {
      if (e.share.source === 'receiver') void refreshEvents()
    })
    const offTraffic = onTopic('share.traffic@1', () => {
      void refreshEvents()
    })
    const timer = window.setInterval(() => {
      if (document.visibilityState === 'hidden') return
      void refreshEvents()
    }, POLL_MS)
    return () => {
      offChanged()
      offTraffic()
      window.clearInterval(timer)
    }
  }, [supported, client, open])

  return <EventsChipView onOpenRefresh={supported && open ? refreshEvents : undefined} />
}

export function EventsChipView({ onOpenRefresh }: { onOpenRefresh?: () => Promise<void> }) {
  const navigate = useNavigate()
  const receiver = useEventsStatus((s) => s.receiver)
  const endpoints = useEventsStatus((s) => s.endpoints)
  const blipSeq = useEventsStatus((s) => s.blipSeq)
  const animationsOn = useAnimations((s) => s.enabled)
  const [popOpen, setPopOpen] = useState(false)

  const model = eventsChipModel(receiver, endpoints)
  if (!model) return null

  const now = Date.now()
  const animateBlip = blipSeq > 0 && model.tone === 'ok' && animationsOn && motionAllowed()
  const openEventsSettings = () => {
    setPopOpen(false)
    void navigate({ to: '/settings/$tab', params: { tab: 'events' } })
  }

  return (
    <Popover
      open={popOpen}
      onOpenChange={(next) => {
        setPopOpen(next)
        if (next) void onOpenRefresh?.()
      }}
    >
      <PopoverTrigger asChild>
        <button
          type="button"
          data-events-chip=""
          data-tone={model.tone}
          title={model.host ? `Webhook events · ${model.host}` : 'Webhook events'}
          className={cn(
            'inline-flex h-[16px] shrink-0 items-center gap-1.5 rounded px-1.5 leading-none transition-colors hover:bg-layer-2/70 focus-visible:outline-1 focus-visible:outline-ring',
            model.tone === 'amber' ? 'text-[var(--share-amber)]' : 'text-fg-tertiary hover:text-fg-secondary',
          )}
        >
          <span
            key={animateBlip ? blipSeq : 'idle'}
            aria-hidden
            data-events-dot=""
            data-blip={animateBlip ? String(blipSeq) : undefined}
            className={cn(
              'inline-block size-[7px] shrink-0 rounded-full',
              model.tone === 'amber' ? 'bg-[var(--share-amber)]' : 'bg-success',
              animateBlip && 'events-dot-blip',
            )}
          />
          <span className="truncate">
            events
            {model.host && (
              <>
                {' → '}
                <span className={cn('font-mono font-medium', model.tone === 'ok' && 'text-fg-secondary')}>{model.host}</span>
              </>
            )}
            {model.pendingLabel && <> · {model.pendingLabel}</>}
          </span>
        </button>
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="end"
        sideOffset={6}
        data-events-popover=""
        className="w-[330px] max-w-[calc(100vw-16px)] rounded-lg border-border bg-card p-3 text-xs text-foreground shadow-lg"
      >
        <div className="mb-1.5 flex items-center gap-1.5 text-xs font-semibold">
          <span
            aria-hidden
            className={cn('inline-block size-[7px] shrink-0 rounded-full', model.tone === 'amber' ? 'bg-[var(--share-amber)]' : 'bg-success')}
          />
          <span className="truncate">
            Events{model.host ? ` · ${model.host}` : ''}
          </span>
        </div>

        <div className="divide-y divide-border-subtle">
          {model.endpoints.map((ep) => {
            const awaiting = isAwaitingApproval(ep)
            const last = formatLastDelivery(ep.counters.last_ms, now)
            const path = shortenEndpointPath(ep.id)
            return (
              <div key={ep.name} data-events-row={ep.name} className="flex items-center gap-2 py-1.5">
                <span className="w-[78px] shrink-0 truncate text-fg-tertiary" title={ep.name}>
                  {ep.name}
                </span>
                {awaiting ? (
                  <>
                    <span className="min-w-0 flex-1 truncate text-[var(--share-amber)]">awaiting approval</span>
                    <button
                      type="button"
                      onClick={openEventsSettings}
                      className="shrink-0 rounded border border-border px-1.5 py-0.5 text-[11px] text-foreground hover:bg-layer-2"
                    >
                      Review
                    </button>
                  </>
                ) : ep.approval === 'invalid' ? (
                  <>
                    <span className="min-w-0 flex-1 truncate text-danger">invalid config</span>
                    <button
                      type="button"
                      onClick={openEventsSettings}
                      className="shrink-0 rounded border border-border px-1.5 py-0.5 text-[11px] text-foreground hover:bg-layer-2"
                    >
                      Review
                    </button>
                  </>
                ) : (
                  <>
                    <span className="shrink-0 font-mono text-foreground">{path}</span>
                    <span className="ml-auto shrink-0 text-fg-tertiary tabular-nums">
                      {ep.counters.accepted}
                      {last ? ` · last ${last}` : ''}
                    </span>
                  </>
                )}
              </div>
            )
          })}
        </div>

        <div className="mt-2 flex flex-wrap items-center gap-x-1.5 gap-y-1 border-t border-border-subtle pt-2 text-[11px] text-fg-tertiary">
          {model.rejectedTotal > 0 && (
            <span>
              Rejected requests ({model.rejectedTotal}) ·
            </span>
          )}
          <button type="button" onClick={openEventsSettings} className="underline underline-offset-2 hover:text-foreground">
            Settings › Sharing › Events
          </button>
        </div>
      </PopoverContent>
    </Popover>
  )
}
