import { Link } from '@tanstack/react-router'
import { CheckCircle2, Circle } from 'lucide-react'
import { useEffect, useState } from 'react'
import { age, ownerText } from '@/components/tasks/helpers'
import { useTask } from '@/components/tasks/queries'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { SnoozeMenu } from './actions'
import { PacketBoard } from './PacketBoard'
import { PacketMarkdown } from './PacketMarkdown'
import { Pointers } from './Pointers'
import { useAttentionBulk, useInboxActions, usePacket } from './queries'
import { ActionDock, AskHeader, Body, MoreActionsMenu, OptionCards, SectionTitle, useResolved } from './shared'

const INPUT_GUARD = 'input,textarea,select,[contenteditable="true"],[role="menu"],[role="dialog"],[role="listbox"],[role="combobox"]'

/**
 * 101 D9 + T-815 Variant B: editorial Review screen — AskHeader · Summary / PacketBoard · Acceptance
 * (with X of Y complete) · Review these (single-gutter diffs & pointers) · Next move OptionCards (1-9 keys)
 * · Sticky single-row ActionDock with slim one-line IfWrong ribbon.
 */
export function ReviewScreen({ item }: { item: AttentionItem }) {
  const packet = usePacket(item.packet)
  const task = useTask(item.task ?? '', item.task !== null)
  const act = useInboxActions()
  const bulk = useAttentionBulk()
  const onResolved = useResolved(item)
  const [sendingBack, setSendingBack] = useState(false)
  const [note, setNote] = useState('')
  // `undefined` = untouched, so the recommendation applies once the packet lands without an effect.
  const [picked, setPicked] = useState<number | null | undefined>(undefined)
  const p = packet.data ?? null
  const moves = p?.options ?? []
  const next = picked === undefined ? (p?.recommended ?? null) : picked
  /** The lit next move, only when it indexes a real option — what `Approve` names and sends. */
  const pick = next !== null && moves[next] ? next : undefined
  const nextLabel = pick === undefined ? undefined : moves[pick]?.label
  const busy = act.move.isPending || bulk.pending
  const by = item.agent ?? (task.data ? ownerText(task.data.owner).replace(/^agent:/, '') : null)
  const taskKey = item.task_key ?? task.data?.key ?? null

  const move = (state: 'done' | 'doing', n: string | null) => {
    if (!item.task) return
    void act.move.mutateAsync({ id: item.task, state, note: n, next: state === 'done' ? pick : undefined }).then(onResolved, () => undefined)
  }
  const doneBulk = (pr: Promise<{ resolution: string }[]>) => void pr.then((outs) => outs.some((o) => o.resolution !== 'failed') && onResolved())

  // Number keys 1-9 select Next move options.
  useEffect(() => {
    if (moves.length === 0) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey) return
      const target = e.target instanceof Element ? e.target : null
      if (target?.closest(INPUT_GUARD)) return
      if (e.key >= '1' && e.key <= '9') {
        const idx = Number(e.key) - 1
        if (idx < moves.length) {
          e.preventDefault()
          setPicked((cur) => {
            const current = cur === undefined ? (p?.recommended ?? null) : cur
            return current === idx ? null : idx
          })
        }
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [moves.length, p?.recommended])

  const doneChecks = p ? p.checks.filter((c) => c.done).length : 0
  const pointerSummary = p && p.pointers.length > 0 ? `Review these · ${p.pointers.length} ${p.pointers.length === 1 ? 'item' : 'items'}` : 'Review these'

  return (
    <>
      <Body>
        <AskHeader
          item={item}
          taskKey={taskKey}
          meta={
            <>
              {by && (
                <span>
                  by <strong className="font-semibold text-foreground">{by}</strong>
                </span>
              )}
              <span className="tabular-nums">· {age(item.at_ms)} ago</span>
            </>
          }
          title={
            item.task ? (
              <Link to="/tasks/$id" params={{ id: item.task }} className="hover:underline">
                {task.data?.title ?? item.title}
              </Link>
            ) : (
              item.title
            )
          }
        />

        {item.packet !== null && packet.isPending ? (
          <div className="flex flex-col gap-2">
            <Skeleton className="h-4 w-full" />
            <Skeleton className="h-4 w-5/6" />
            <Skeleton className="h-4 w-2/3" />
          </div>
        ) : p ? (
          p.board ? (
            <PacketBoard board={p.board} summary={p.summary} label="Summary · Packet board" />
          ) : (
            <section className="flex flex-col gap-2.5">
              <SectionTitle>Summary</SectionTitle>
              <PacketMarkdown text={p.summary} />
            </section>
          )
        ) : (
          <p className="text-sm text-fg-tertiary">No summary from the agent — read the thread.</p>
        )}

        {(task.data?.done_when || (p && p.checks.length > 0)) && (
          <section className="flex flex-col gap-2.5">
            <SectionTitle>
              {p && p.checks.length > 0 ? `Acceptance · ${doneChecks} of ${p.checks.length} complete` : 'Acceptance'}
            </SectionTitle>
            {task.data?.done_when && <p className="text-sm whitespace-pre-wrap text-fg-secondary">{task.data.done_when}</p>}
            {p && p.checks.length > 0 && (
              <ul className="flex flex-col gap-2">
                {p.checks.map((c, i) => (
                  <li key={i} className="flex items-start gap-2.5 text-sm">
                    {c.done ? (
                      <CheckCircle2 className="mt-0.5 size-4 shrink-0 text-success" aria-label="done" />
                    ) : (
                      <Circle className="mt-0.5 size-4 shrink-0 text-fg-tertiary" aria-label="not done" />
                    )}
                    <span className="min-w-0 flex-1 text-foreground">
                      {c.text}
                      {c.note && <span className="block text-xs text-fg-tertiary">{c.note}</span>}
                    </span>
                  </li>
                ))}
              </ul>
            )}
          </section>
        )}

        {p && p.pointers.length > 0 && (
          <section className="flex flex-col gap-2.5">
            <SectionTitle>{pointerSummary}</SectionTitle>
            <Pointers list={p.pointers} />
          </section>
        )}

        {moves.length > 0 && (
          <section className="flex flex-col gap-2.5">
            <SectionTitle>Next move after approval</SectionTitle>
            <OptionCards options={moves} picked={next} recommended={p?.recommended} onPick={(i) => setPicked(next === i ? null : i)} />
          </section>
        )}
      </Body>

      <ActionDock
        ifWrong={p?.if_wrong}
        drawer={
          sendingBack ? (
            <form
              className="flex flex-col gap-2"
              onSubmit={(e) => {
                e.preventDefault()
                if (note.trim()) move('doing', note.trim())
              }}
            >
              <Textarea
                value={note}
                onChange={(e) => setNote(e.target.value)}
                placeholder="What needs to change…"
                aria-label="Send-back note"
                rows={3}
                autoFocus
                className="bg-background text-base sm:text-sm"
              />
              <div className="flex gap-1.5">
                <Button type="submit" size="sm" variant="outline" disabled={busy || !note.trim()}>
                  Send back with note
                </Button>
                <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => setSendingBack(false)}>
                  Cancel
                </Button>
              </div>
            </form>
          ) : null
        }
        primary={
          <>
            <Button
              size="default"
              className="h-10 min-w-0 flex-[1.4] rounded-[8px] font-semibold sm:h-9 sm:flex-initial"
              disabled={busy || !item.task}
              onClick={() => move('done', null)}
            >
              <span className="truncate">Approve → {nextLabel ?? 'done'}</span>
            </Button>
            {!sendingBack && (
              <Button
                size="default"
                variant="outline"
                className="h-10 shrink-0 rounded-[8px] border-border-default bg-background text-foreground hover:bg-layer-2 sm:h-9"
                disabled={busy || !item.task}
                onClick={() => setSendingBack(true)}
              >
                Send back
              </Button>
            )}
          </>
        }
        secondary={
          <>
            {item.task && (
              <Button asChild variant="ghost" size="sm" className="hidden text-fg-secondary hover:text-foreground sm:inline-flex">
                <Link to="/tasks/$id" params={{ id: item.task }}>
                  Open task
                </Link>
              </Button>
            )}
            <span className="hidden sm:inline-flex">
              <SnoozeMenu size="sm" disabled={busy} onPick={(until) => doneBulk(bulk.snooze([item.id], until))} />
            </span>
            <MoreActionsMenu
              item={item}
              onResolved={onResolved}
              showPriority
              showOpenTask
              showDismissAlways
            />
          </>
        }
      />
    </>
  )
}
