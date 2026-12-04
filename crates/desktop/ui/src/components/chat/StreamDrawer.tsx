import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { ExternalLink, Square, X } from 'lucide-react'
import { useState } from 'react'
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet'
import { costShort } from '@/lib/money'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { type DeskStream, streamTaskLabel } from '@/lib/streams'
import { fmtThought } from '@/lib/time'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import { useSessionLoad } from './LiveSession'
import { Transcript } from './Transcript'

/** Pane width breakpoint (px) above which `StreamDrawer` docks beside the desk transcript instead of opening as a Sheet. */
export const STREAM_DRAWER_DOCK_PX = 960

export type StreamDrawerProps = {
  stream: DeskStream | null
  /** `true` on wide panes (≥ 960 px): renders a non-modal docked right panel; `false`: overlay `Sheet`. */
  docked: boolean
  onClose(): void
}

/**
 * Live read-only side drawer for a selected desk stream (live or recently finished).
 * - Wide panes (`docked === true`, ≥ 960 px): non-modal docked right flex panel (380–420 px) beside the desk transcript.
 * - Narrow panes & mobile (`docked === false`): overlay `Sheet` (`side="right"`).
 * Reuses `<Transcript compact readOnly forkSeq />` + `useSessionLoad(stream.id)`, with **Stop** (live only) and **Open as chat**.
 */
export function StreamDrawer({ stream, docked, onClose }: StreamDrawerProps) {
  if (!stream) return null

  if (docked) {
    return (
      <aside
        aria-label={`Stream ${stream.label} transcript`}
        data-stream-drawer="docked"
        data-stream-id={stream.id}
        className="flex h-full w-[380px] shrink-0 flex-col border-l border-border-subtle bg-layer-1 lg:w-[420px]"
      >
        <DrawerInner stream={stream} onClose={onClose} />
      </aside>
    )
  }

  return (
    <Sheet open onOpenChange={(open) => { if (!open) onClose() }}>
      <SheetContent
        side="right"
        showCloseButton={false}
        data-stream-drawer="sheet"
        data-stream-id={stream.id}
        className="w-full gap-0 border-l border-border-subtle bg-layer-1 p-0 sm:max-w-[420px]"
      >
        <SheetTitle className="sr-only">Stream {stream.label} transcript</SheetTitle>
        <SheetDescription className="sr-only">Read-only live transcript for desk stream {stream.label}.</SheetDescription>
        <DrawerInner stream={stream} onClose={onClose} />
      </SheetContent>
    </Sheet>
  )
}

function DrawerInner({ stream, onClose }: { stream: DeskStream; onClose(): void }) {
  const api = useApi()
  const canCost = useQuerySupport(['session_cost'])
  const [stopping, setStopping] = useState(false)

  useSessionLoad(stream.id)

  const costQuery = useQuery({
    enabled: canCost,
    queryKey: queryKeys.sessionCost(stream.id),
    queryFn: () => api.session_cost(stream.id),
  })

  const costText = costQuery.data ? costShort(costQuery.data.total) : null
  const elapsedMs = stream.startedAt
    ? Math.max(0, (stream.finishedAt ? Date.parse(stream.finishedAt) : Date.now()) - Date.parse(stream.startedAt))
    : null
  const elapsedText = elapsedMs !== null && Number.isFinite(elapsedMs) ? fmtThought(elapsedMs) : null

  const metaParts: string[] = []
  if (stream.forkSeq != null) metaParts.push(`forked at seq ${stream.forkSeq}`)
  metaParts.push('log mode')
  if (costText && costText !== '$0.00') metaParts.push(costText)
  if (elapsedText) metaParts.push(elapsedText)

  const taskText = streamTaskLabel(stream.task, stream.title !== stream.label ? stream.title : '')
  const canStop = stream.live && !stream.archived

  const handleStop = async () => {
    if (!canStop || stopping) return
    setStopping(true)
    try {
      await api.cancel(stream.id, null, 'stop')
    } catch (e) {
      toast.error(String(e))
    } finally {
      setStopping(false)
    }
  }

  return (
    <>
      <div className="flex shrink-0 flex-col gap-1.5 border-b border-border-subtle bg-layer-1 px-3.5 py-2.5">
        <div className="flex items-center gap-2">
          <span
            className={cn('size-[7px] shrink-0 rounded-full', stream.running && 'motion-safe:animate-pulse')}
            style={
              stream.live
                ? { backgroundColor: stream.color }
                : { border: `1.5px solid ${stream.color}`, backgroundColor: 'transparent' }
            }
            aria-hidden="true"
          />
          <span className="shrink-0 rounded bg-layer-2/70 px-1.5 py-0.5 font-mono text-xs font-semibold text-foreground">
            {stream.label}
          </span>
          <span
            className={cn(
              'shrink-0 rounded-full px-1.5 py-0.5 text-[10.5px] font-semibold leading-none',
              stream.live ? 'bg-success-bg text-success' : 'bg-info-bg text-info',
            )}
          >
            {stream.live ? 'live' : 'done'}
          </span>
          {stream.task?.id ? (
            <Link
              to="/tasks/$id"
              params={{ id: stream.task.id }}
              className="min-w-0 flex-1 truncate text-[13px] font-semibold text-foreground hover:underline"
              title={taskText}
            >
              {taskText}
            </Link>
          ) : (
            <span className="min-w-0 flex-1 truncate text-[13px] font-semibold text-foreground" title={taskText}>
              {taskText || `stream ${stream.label}`}
            </span>
          )}
          <button
            type="button"
            onClick={onClose}
            aria-label="Close stream drawer"
            title="Close drawer"
            className="inline-flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-md text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring"
          >
            <X className="size-3.5" aria-hidden="true" />
          </button>
        </div>

        <div className="text-[11.5px] text-fg-tertiary tabular-nums">{metaParts.join(' · ')}</div>

        <div className="mt-0.5 flex items-center gap-1.5">
          {canStop && (
            <button
              type="button"
              disabled={stopping}
              onClick={() => void handleStop()}
              className="inline-flex h-[27px] cursor-pointer items-center gap-1.5 rounded-lg border border-danger-border/50 bg-danger-bg px-2.5 text-[11.5px] font-medium text-danger transition-colors hover:border-danger-border disabled:opacity-50 focus-visible:outline-2 focus-visible:outline-ring"
            >
              <Square className="size-2.5 fill-current" aria-hidden="true" />
              {stopping ? 'Stopping…' : 'Stop'}
            </button>
          )}
          <Link
            to="/c/$session"
            params={{ session: stream.id }}
            className="inline-flex h-[27px] items-center gap-1.5 rounded-lg border border-border-default bg-bg-page px-2.5 text-[11.5px] font-medium text-foreground transition-colors hover:bg-layer-2 focus-visible:outline-2 focus-visible:outline-ring"
          >
            <ExternalLink className="size-3" aria-hidden="true" />
            Open as chat
          </Link>
        </div>
      </div>

      {/* Live read-only transcript */}
      <div className="flex min-h-0 flex-1 flex-col bg-bg-page">
        <Transcript
          key={`stream-drawer:${stream.id}`}
          session={stream.id}
          compact
          readOnly
          forkSeq={stream.forkSeq}
        />
      </div>

      <div className="flex shrink-0 items-center justify-between border-t border-border-subtle bg-layer-1 px-3.5 py-2 text-[11px] text-fg-tertiary">
        <span>
          {stream.live
            ? 'Read-only live transcript · Open as chat to reply'
            : 'Archived stream transcript · Open as chat to inspect'}
        </span>
      </div>
    </>
  )
}
