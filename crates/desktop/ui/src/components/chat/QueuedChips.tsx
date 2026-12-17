import { AppWindow, Sparkles, X } from 'lucide-react'
import { useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { parseAppInput } from '@/components/apps/lifecycle'
import { ChannelIcon } from '@/components/icons/channels'
import { originLabel, shownText } from '@/lib/channel-origin'
import { routed } from '@/lib/owner'
import { useApi } from '@/lib/rpc'
import { classify } from '@/lib/injected'
import { touch } from '@/lib/platform'
import { cn } from '@/lib/utils'
import type { Api } from '@/rpc/bindings/client'
import type { QueuedInput } from "@/rpc/bindings/method.agent.output"
import { useSessionField } from '@/store/sessions'
import { Attachments } from './Attachments'

/** A queued input's chip: a skill injection shows the skills icon, its name and the words; an app input its app and message;
 * a channel steer (172) its channel icon (label on hover) and the shown text; anything else `◇ text`. */
function label(q: QueuedInput) {
  const { text, channel } = q
  if (channel)
    return (
      <>
        <span title={originLabel(channel)}>
          <ChannelIcon via={channel.via} className="mr-1 inline size-3.5 align-[-2px]" />
        </span>
        {shownText(q)}
      </>
    )
  const app = parseAppInput(text)
  if (app) {
    return (
      <>
        <AppWindow className="mr-1 inline size-3.5 align-[-2px]" />
        <span className="font-medium">{app.name}</span>
        {`  ${app.message}`}
      </>
    )
  }
  const skill = classify(text)?.[0]
  if (skill?.kind !== 'skill') return `◇ ${text}`
  return (
    <>
      <Sparkles className="mr-1 inline size-3.5 align-[-2px]" />
      <span className="font-medium">{skill.name}</span>
      {skill.words && `  ${skill.words}`}
    </>
  )
}

/** A queued input taken back into the composer (`edit`). */
export type QueuedEdit = (text: string, files: string[]) => void

/**
 * Withdraw queued input `q`; with `onEdit`, into the composer: its text and (171F4) its attached files, so editing a
 * queued message loses neither. A refused withdraw (already delivered) toasts and edits nothing.
 */
export async function withdrawInto(api: Pick<Api, 'withdraw'>, session: string, q: { id: string; files?: string[] }, onEdit: QueuedEdit | null) {
  try {
    // 183 §4.4: the owner's call; unreachable, it waits behind the card (`undefined`) and nothing moves into the box.
    const text = await routed(session, () => api.withdraw(session, q.id))
    if (text !== undefined) onEdit?.(text, q.files ?? [])
  } catch (e) {
    toast.error(e instanceof Error ? e.message : String(e))
  }
}

const heldButton =
  'rounded-full px-2.5 py-1 text-xs text-fg-secondary hover:bg-layer-3 hover:text-foreground disabled:pointer-events-none disabled:opacity-50 pointer-coarse:min-h-11 pointer-coarse:px-4'

/** Steers waiting for the current tool batch: click edits (withdraws into the composer), × withdraws. The last chip
 * names the interrupt gesture that delivers them now (item 8). A chip a "Stop and hold queue" kept out of the drain is
 * `Held`: dashed, with Send now (`queue_release_held(session, [id])`: re-queued at the front, the rest stay held) and
 * Discard; two or more held add a group row with Send all (no ids: every held input) and Discard all. */
export function QueuedChips({ session, onEdit }: { session: string; onEdit: QueuedEdit }) {
  const api = useApi()
  const queued = useSessionField(session, 'queued')
  /** The held call in flight (all held buttons wait for it), and what its failure said. */
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  if (!queued?.length) return null
  const held = queued.filter((q) => q.held)
  const lastLive = queued.findLast((q) => !q.held)
  const run = async (key: string, call: () => Promise<unknown>) => {
    setBusy(key)
    setError(null)
    try {
      await routed(session, call)
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(null)
    }
  }
  const sendNow = (id: string) => run(`release:${id}`, () => api.queue_release_held(session, [id]))
  const sendAll = () => run('release-all', () => api.queue_release_held(session))
  const discard = (id: string) => run(`discard:${id}`, () => api.queue_discard_held(session, [id]))
  return (
    <div className="mb-2 flex flex-wrap gap-2">
      {queued.map((q) => (
        <div key={q.id} className="flex max-w-full flex-col items-start gap-1">
          {/* 171F4 N7: the steer's own attachments at once, as its bubble will show them (thumbnails kept small here). */}
          <Attachments files={q.files} className="[&_img]:max-h-16" />
          <div className="flex max-w-full flex-wrap items-center gap-1">
            <span
              className={cn(
                'flex max-w-full items-center gap-1 rounded-full pl-3 pr-1 text-sm text-fg-secondary',
                q.held ? 'border border-dashed border-border-strong bg-transparent' : 'bg-layer-2',
              )}
              data-held={q.held ? '' : undefined}
            >
              <button
                type="button"
                className="truncate py-1 hover:text-foreground"
                title="Edit"
                onClick={() => void withdrawInto(api, session, q, onEdit)}
              >
                {/* The chip's accessible name carries the held state ("Held: <message>"); the visible marker below is aria-hidden. */}
                {q.held && <span className="sr-only">Held: </span>}
                {label(q)}
                {q.defer && <span className="ml-1 text-xs text-fg-tertiary">next turn</span>}
                {q === lastLive && (
                  <span className="ml-1 text-xs text-fg-tertiary">
                    {touch() ? 'queued · hold Steer to interrupt' : 'queued'}
                  </span>
                )}
              </button>
              {/* Outside the truncating button: a long message never ellipsizes the Held marker away. */}
              {q.held && (
                <span aria-hidden="true" className="shrink-0 text-xs font-medium text-fg-secondary">
                  Held
                </span>
              )}
              <button
                type="button"
                aria-label="Withdraw"
                className="rounded-full p-1 hover:bg-layer-3"
                onClick={() => void withdrawInto(api, session, q, null)}
              >
                <X className="size-3.5" />
              </button>
            </span>
            {q.held && (
              <span className="flex flex-wrap gap-1">
                <button type="button" className={heldButton} disabled={busy !== null} onClick={() => void sendNow(q.id)}>
                  Send now
                </button>
                <button type="button" className={heldButton} disabled={busy !== null} onClick={() => void discard(q.id)}>
                  Discard
                </button>
              </span>
            )}
          </div>
        </div>
      ))}
      {held.length > 1 && (
        <div className="flex basis-full flex-wrap items-center gap-1">
          <span className="text-xs text-fg-tertiary">{held.length} held</span>
          <button type="button" className={heldButton} disabled={busy !== null} onClick={() => void sendAll()}>
            Send all
          </button>
          <button
            type="button"
            className={heldButton}
            disabled={busy !== null}
            onClick={() => void run('discard-all', () => api.queue_discard_held(session))}
          >
            Discard all
          </button>
        </div>
      )}
      {error && (
        <p role="alert" className="basis-full text-xs text-danger">
          {error}
        </p>
      )}
    </div>
  )
}
