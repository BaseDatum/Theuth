import { Link } from '@tanstack/react-router'
import { Info } from 'lucide-react'
import { useEffect, useState } from 'react'
import { DoubleChip, preselect } from '@/components/chat/DoubleChip'
import { age } from '@/components/tasks/helpers'
import { useTask } from '@/components/tasks/queries'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { usePrediction } from '@/store/double'
import { SnoozeMenu, TONE_DANGER } from './actions'
import { Bundle, type Pick, allAnswered, allRecommended, bundleAnswer } from './Bundle'
import { dismissHint, dismissLabel } from './labels'
import { PacketBoard } from './PacketBoard'
import { PacketMarkdown } from './PacketMarkdown'
import { Pointers } from './Pointers'
import { useAttentionBulk, useInboxActions, usePacket } from './queries'
import { ActionDock, AskHeader, Body, MoreActionsMenu, OptionCards, SectionTitle, useResolved } from './shared'

const INPUT_GUARD = 'input,textarea,select,[contenteditable="true"],[role="menu"],[role="dialog"],[role="listbox"],[role="combobox"]'

/**
 * 101 D8 + T-815 Variant B: editorial Decision screen — AskHeader · Recommendation callout · Context & Trade-offs
 * (board or markdown with readable Mermaid) · Evidence pointers · Bundle (collapsed custom inputs) · Options +
 * collapsible "+ Type your own direction…" · Sticky single-row ActionDock (outside Body!) with slim IfWrong ribbon.
 */
export function DecisionScreen({ item }: { item: AttentionItem }) {
  const packet = usePacket(item.packet)
  const task = useTask(item.task ?? '', item.task !== null)
  const act = useInboxActions()
  const bulk = useAttentionBulk()
  const leaves = useQuerySupport(['attention_dismiss_many'])
  const onResolved = useResolved(item)
  // `undefined` = untouched, so the recommendation applies once the packet lands without an effect.
  const [picked, setPicked] = useState<number | null | undefined>(undefined)
  const [own, setOwn] = useState('')
  const [showOwn, setShowOwn] = useState(false)
  const [bundle, setBundle] = useState<Pick[] | undefined>(undefined)
  const p = packet.data ?? null
  const options = p?.options ?? []
  // 126 §9.2: at L1 the double's option is the pick until the owner touches the card; the packet's `recommended` badge stays.
  const prediction = usePrediction(item.packet, item.decision, item.id)
  const doublePick = preselect(
    prediction,
    options.map((o: { label: string }) => o.label),
  )
  useEffect(() => {
    if (doublePick !== null) setPicked((cur) => (cur === undefined ? doublePick : cur))
  }, [doublePick])

  const items = p?.items ?? []
  const picks = bundle ?? items.map((it) => it.recommended)
  const choice = picked === undefined ? (p?.recommendation?.option ?? p?.recommended ?? null) : picked
  const typed = own.trim()
  const top = typed || (choice !== null ? (options[choice]?.label ?? '') : '')
  const answer = items.length > 0 ? (allAnswered(items, picks) ? bundleAnswer(items, picks, top) : '') : top
  const by = p?.by.replace(/^agent:/, '') ?? item.agent
  const rec = p?.recommendation ?? null
  const recommendedIdx = rec?.option ?? p?.recommended ?? null
  const recommendedLabel = recommendedIdx !== null && recommendedIdx !== undefined ? options[recommendedIdx]?.label : undefined
  const busy = act.decide.isPending || bulk.pending
  const taskKey = item.task_key ?? task.data?.key ?? null

  const send = () => {
    if (!item.decision || !answer || busy) return
    void act.decide.mutateAsync({ decision: item.decision, answer }).then(onResolved, () => undefined)
  }
  const doneBulk = (pr: Promise<{ resolution: string }[]>) => void pr.then((outs) => outs.some((o) => o.resolution !== 'failed') && onResolved())

  // Number keys 1-9 select top-level options (when not in a bundle or text input).
  useEffect(() => {
    if (options.length === 0 || items.length > 0) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey) return
      const target = e.target instanceof Element ? e.target : null
      if (target?.closest(INPUT_GUARD)) return
      if (e.key >= '1' && e.key <= '9') {
        const idx = Number(e.key) - 1
        if (idx < options.length) {
          e.preventDefault()
          setPicked(idx)
          setOwn('')
          setShowOwn(false)
        }
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [options.length, items.length])

  const isAllRec = items.length > 0 && allRecommended(items, picks) && !typed
  const answerBtnLabel = typed ? 'Answer · Custom direction' : top ? `Answer · ${top}` : 'Answer'
  const dismissText = dismissLabel(item, leaves)
  const showOwnInput = options.length === 0 || showOwn || typed !== ''

  return (
    <>
      <Body>
        <AskHeader
          item={item}
          taskKey={taskKey}
          meta={
            <>
              <span>
                {item.agent ? (
                  <>
                    <strong className="font-semibold text-foreground">{item.agent}</strong> asks
                  </>
                ) : (
                  'asks'
                )}
              </span>
              <span className="tabular-nums">· waiting {age(item.waiting_since_ms ?? item.at_ms)}</span>
              {item.task && task.data?.title && (
                <Link to="/tasks/$id" params={{ id: item.task }} className="min-w-0 truncate hover:underline">
                  · {task.data.title}
                </Link>
              )}
            </>
          }
          title={p?.question ?? item.title}
          lead={
            <DoubleChip
              ids={[item.packet, item.decision, item.id]}
              recommended={recommendedLabel}
              className="w-fit"
            />
          }
        />

        {rec && (
          <div className="flex gap-2.5 rounded-[9px] border border-info-border bg-info-bg px-3.5 py-3 text-[13.5px] leading-[1.5] text-foreground">
            <Info className="mt-0.5 size-4 shrink-0 text-info" aria-hidden />
            <div>
              <strong className="font-semibold text-info">
                {by} recommends{recommendedLabel ? `: ${recommendedLabel}` : ':'}
              </strong>{' '}
              {recommendedLabel && '— '}
              {rec.text}
            </div>
          </div>
        )}

        {item.packet !== null && packet.isPending ? (
          <div className="flex flex-col gap-2">
            <Skeleton className="h-4 w-full" />
            <Skeleton className="h-4 w-5/6" />
            <Skeleton className="h-4 w-2/3" />
          </div>
        ) : p ? (
          p.board ? (
            <PacketBoard board={p.board} summary={p.summary} label="Context & Trade-offs" />
          ) : (
            <section className="flex flex-col gap-2.5">
              <SectionTitle>Context &amp; Trade-offs</SectionTitle>
              <PacketMarkdown text={p.summary} />
            </section>
          )
        ) : (
          <p className="text-sm text-fg-tertiary">
            No summary — the question is in the task thread.{' '}
            {item.task && (
              <Link to="/tasks/$id" params={{ id: item.task }} className="underline underline-offset-2">
                Open task
              </Link>
            )}
          </p>
        )}

        {p && p.pointers.length > 0 && (
          <section className="flex flex-col gap-2.5">
            <SectionTitle>Evidence</SectionTitle>
            <Pointers list={p.pointers} />
          </section>
        )}

        <form
          id={`decision-form-${item.id}`}
          className="flex flex-col gap-4"
          onSubmit={(e) => {
            e.preventDefault()
            send()
          }}
        >
          {items.length > 0 && (
            <section className="flex flex-col gap-2.5">
              <SectionTitle>{items.length} decisions</SectionTitle>
              <Bundle
                items={items}
                picks={picks}
                onPick={(i, pick) => setBundle(picks.map((x, j) => (j === i ? pick : x)))}
                anchored={!!p?.board}
              />
            </section>
          )}

          <section className="flex flex-col gap-2.5">
            {options.length > 0 && <SectionTitle>{items.length > 0 ? 'Overall' : 'Options'}</SectionTitle>}
            {options.length > 0 && (
              <OptionCards
                options={options}
                picked={typed ? null : choice}
                recommended={recommendedIdx}
                showNumbers={items.length === 0}
                onPick={(i) => {
                  setPicked(i)
                  setOwn('')
                  setShowOwn(false)
                }}
              />
            )}
            {showOwnInput ? (
              <Input
                autoFocus={options.length > 0 && typed === ''}
                value={own}
                onChange={(e) => {
                  setOwn(e.target.value)
                  if (e.target.value.trim()) setPicked(null)
                }}
                placeholder="Type your own direction…"
                aria-label="Your own answer"
                className={cn('h-9.5 rounded-[9px] bg-layer-1 text-base sm:text-sm', typed && 'border-fg-accent')}
              />
            ) : (
              <button
                type="button"
                onClick={() => setShowOwn(true)}
                className="self-start px-0.5 py-1 text-[13px] font-medium text-fg-accent hover:underline"
              >
                + Type your own direction…
              </button>
            )}
          </section>
        </form>
      </Body>

      <ActionDock
        ifWrong={p?.if_wrong}
        primary={
          items.length > 0 ? (
            <>
              <Button
                type="button"
                size="default"
                className={cn(
                  'h-10 min-w-0 flex-[1.4] rounded-[8px] font-semibold sm:h-9 sm:flex-initial',
                  !isAllRec && 'hidden sm:inline-flex',
                )}
                disabled={busy || !answer || !item.decision || !isAllRec}
                onClick={send}
              >
                <span className="truncate">Approve all as recommended</span>
              </Button>
              <Button
                type="button"
                size="default"
                variant={isAllRec ? 'outline' : 'default'}
                className={cn(
                  'h-10 min-w-0 flex-1 rounded-[8px] font-semibold sm:h-9 sm:flex-initial',
                  isAllRec && 'hidden border-border-default bg-background text-foreground hover:bg-layer-2 sm:inline-flex',
                )}
                disabled={busy || !answer || !item.decision}
                onClick={send}
              >
                <span className="truncate">Answer</span>
              </Button>
            </>
          ) : (
            <Button
              type="button"
              size="default"
              className="h-10 min-w-0 flex-1 rounded-[8px] font-semibold sm:h-9 sm:max-w-[340px] sm:flex-initial"
              disabled={busy || !answer || !item.decision}
              onClick={send}
            >
              <span className="truncate">{answerBtnLabel}</span>
            </Button>
          )
        }
        secondary={
          <>
            <span className="hidden items-center gap-1.5 sm:inline-flex">
              <SnoozeMenu size="sm" disabled={busy} onPick={(until) => doneBulk(bulk.snooze([item.id], until))} />
              <Button
                type="button"
                size="sm"
                variant="outline"
                className={TONE_DANGER}
                disabled={busy}
                title={dismissHint(item, leaves)}
                onClick={() => doneBulk(bulk.dismiss([item.id]))}
              >
                {dismissText}
              </Button>
            </span>
            <MoreActionsMenu item={item} onResolved={onResolved} showPriority showOpenTask />
          </>
        }
      />
    </>
  )
}
