import { Link } from '@tanstack/react-router'
import { useEffect, useState } from 'react'
import { DoubleChip, preselect } from '@/components/chat/DoubleChip'
import { useTask } from '@/components/tasks/queries'
import { age } from '@/components/tasks/helpers'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'
import type { AttentionItem } from "@/rpc/bindings/method.roster.output"
import { PacketBoard } from './PacketBoard'
import { PacketMarkdown } from './PacketMarkdown'
import { Pointers } from './Pointers'
import { Bundle, type Pick, allAnswered, allRecommended, bundleAnswer } from './Bundle'
import { usePrediction } from '@/store/double'
import { useInboxActions, usePacket } from './queries'
import { TONE_ACCENT, TONE_SUCCESS } from './actions'
import { Body, Chip, Footer, IfWrong, OptionCards, PrioritySelect, SectionTitle, useResolved } from './shared'

/**
 * 101 D8: who asks · the task · age → the question → the forwarding manager's recommendation (103 F2) → the agent's
 * board (101b R4; the `summary` when there is none) → "Look at" → the bundle (103 F3) → option cards (recommended
 * pre-picked) + "Type your own…" → one Answer (plus **Approve all as recommended** for a bundle). A pick alone answers
 * nothing (mis-tap protection); no confirm after Answer. Without a packet (an item raised before this build) the
 * question is the title and the free text still works.
 */
export function DecisionScreen({ item }: { item: AttentionItem }) {
  const packet = usePacket(item.packet)
  const task = useTask(item.task ?? '', item.task !== null)
  const act = useInboxActions()
  const onResolved = useResolved(item)
  // `undefined` = untouched, so the recommendation applies once the packet lands without an effect.
  const [picked, setPicked] = useState<number | null | undefined>(undefined)
  const [own, setOwn] = useState('')
  const [bundle, setBundle] = useState<Pick[] | undefined>(undefined)
  const p = packet.data ?? null
  const options = p?.options ?? []
  // 126 §9.2: at L1 the double's option is the pick until the owner touches the card; the packet's `recommended` badge stays.
  const prediction = usePrediction(item.packet, item.decision, item.id)
  const doublePick = preselect(prediction, options.map((o: { label: string }) => o.label))
  useEffect(() => {
    if (doublePick !== null) setPicked((cur) => (cur === undefined ? doublePick : cur))
  }, [doublePick])
  const items = p?.items ?? []
  const picks = bundle ?? items.map((it) => it.recommended)
  const choice = picked === undefined ? (p?.recommendation?.option ?? p?.recommended ?? null) : picked
  const typed = own.trim()
  const top = typed || (choice !== null ? (options[choice]?.label ?? '') : '')
  const answer = items.length > 0 ? (allAnswered(items, picks) ? bundleAnswer(items, picks, top) : '') : top
  const by = p?.by.replace(/^agent:/, '')
  const rec = p?.recommendation ?? null
  const recommendedLabel = rec?.option !== null && rec?.option !== undefined ? options[rec.option]?.label : undefined
  const busy = act.decide.isPending
  const send = () => {
    if (!item.decision || !answer) return
    void act.decide.mutateAsync({ decision: item.decision, answer }).then(onResolved, () => undefined)
  }
  return (
    <Body>
      <div className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2 text-xs text-fg-tertiary">
          <Chip kind="decision" />
          {(item.task_key ?? task.data?.key) && (
            <span data-slot="task-key" className="rounded bg-layer-2 px-1.5 py-px font-mono text-[11px] font-medium text-fg-secondary">
              {item.task_key ?? task.data?.key}
            </span>
          )}
          <span>{item.agent ? `${item.agent} asks` : 'asks'}</span>
          {item.task && (
            <Link to="/tasks/$id" params={{ id: item.task }} className="min-w-0 truncate hover:underline">
              · {task.data?.title ?? item.title}
            </Link>
          )}
          <span className="ml-auto tabular-nums">{age(item.at_ms)}</span>
        </div>
        <h1 className="text-xl font-semibold leading-snug md:text-2xl">{p?.question ?? item.title}</h1>
        <DoubleChip ids={[item.packet, item.decision, item.id]} recommended={recommendedLabel ?? (p?.recommended !== null && p?.recommended !== undefined ? options[p.recommended]?.label : undefined)} className="w-fit" />
      </div>

      {rec && (
        <div className="rounded-md border border-info-border bg-info-bg px-3 py-2 text-sm">
          <span className="font-medium text-info">{by} recommends:</span> {recommendedLabel && <span className="font-medium">{recommendedLabel} — </span>}
          {rec.text}
        </div>
      )}

      {item.packet !== null && packet.isPending ? (
        <div className="flex flex-col gap-2">
          <Skeleton className="h-4 w-full" />
          <Skeleton className="h-4 w-5/6" />
          <Skeleton className="h-4 w-2/3" />
        </div>
      ) : p ? (
        p.board ? <PacketBoard board={p.board} summary={p.summary} /> : <PacketMarkdown text={p.summary} />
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
        <section className="flex flex-col gap-2">
          <SectionTitle>Look at</SectionTitle>
          <Pointers list={p.pointers} />
        </section>
      )}

      <form
        className="flex flex-col gap-2"
        onSubmit={(e) => {
          e.preventDefault()
          send()
        }}
      >
        {items.length > 0 && (
          <>
            <SectionTitle>{items.length} decisions</SectionTitle>
            <Bundle items={items} picks={picks} onPick={(i, pick) => setBundle(picks.map((x, j) => (j === i ? pick : x)))} anchored={!!p?.board} />
          </>
        )}
        {options.length > 0 && <SectionTitle>{items.length > 0 ? 'Overall' : 'Options'}</SectionTitle>}
        {/* 132 D2: the cost of a wrong answer, directly above the option cards. */}
        <IfWrong text={p?.if_wrong} />
        <OptionCards
          options={options}
          picked={typed ? null : choice}
          recommended={p?.recommended}
          onPick={(i) => {
            setPicked(i)
            setOwn('')
          }}
        />
        <Input
          value={own}
          onChange={(e) => {
            setOwn(e.target.value)
            if (e.target.value.trim()) setPicked(null)
          }}
          placeholder="Type your own…"
          aria-label="Your own answer"
          className={cn('h-9 text-base md:text-sm', typed && 'border-fg-accent')}
        />
        <div className="flex flex-wrap gap-2">
          {items.length > 0 && (
            <Button type="submit" size="sm" className={cn('w-full sm:w-fit', TONE_SUCCESS)} disabled={busy || !answer || !item.decision || !allRecommended(items, picks) || !!typed}>
              Approve all as recommended
            </Button>
          )}
          <Button type="submit" size="sm" variant={items.length > 0 ? 'outline' : 'default'} className={cn('w-full sm:w-fit', TONE_ACCENT)} disabled={busy || !answer || !item.decision}>
            Answer
          </Button>
        </div>
      </form>

      <Footer item={item} onResolved={onResolved}>
        <PrioritySelect item={item} />
      </Footer>
    </Body>
  )
}
