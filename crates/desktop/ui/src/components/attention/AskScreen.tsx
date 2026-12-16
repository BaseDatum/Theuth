import { Link } from '@tanstack/react-router'
import { QuestionBlock } from '@/components/chat/AskCard'
import { allAnswered, recommendedLabel, toAnswer, useAskDraft } from '@/components/chat/ask-drafts'
import { DoubleChip } from '@/components/chat/DoubleChip'
import { age } from '@/components/tasks/helpers'
import { Button } from '@/components/ui/button'
import * as speech from '@/lib/speech'
import { useQuerySupport } from '@/rpc/capabilities'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import type { Answer } from '@/rpc/bindings/method.tasks.input'
import { usePrediction } from '@/store/double'
import { SnoozeMenu, TONE_DANGER } from './actions'
import { DISMISS_HINT, dismissLabel } from './labels'
import { askerOf, deadlineText } from './model'
import { useAttentionBulk, useInboxActions } from './queries'
import { ActionDock, AskHeader, Body, MoreActionsMenu, useResolved } from './shared'

/**
 * 104 A6 + T-815 Variant B: an `ask_user` from any session — AskHeader · spacious `QuestionBlock`s in the
 * 740 px reading column · sticky single-row ActionDock (Send · Snooze ▾ · Leave to agent · ⋯).
 */
export function AskScreen({ item }: { item: AttentionItem }) {
  const ask = item.ask
  const act = useInboxActions()
  const bulk = useAttentionBulk()
  const leaves = useQuerySupport(['attention_dismiss_many'])
  const onResolved = useResolved(item)
  const voice = speech.useVoice()
  const asker = askerOf(item)
  const deadline = deadlineText(item, Date.now())
  // 126 §9.2: the double's L1 pick pre-selects; the model's `recommended` badge stays, so a disagreement shows both.
  // 138: the draft is the chat card's too (`ask-drafts`), so it survives switching surfaces and remounts.
  const prediction = usePrediction(ask?.id)
  const { draft, pick, typeOwn, drop } = useAskDraft(ask, prediction)
  const answered = allAnswered(draft.picks)
  const busy = act.ask.isPending || bulk.pending
  const send = (answers: Answer[]) => {
    if (!ask) return
    void act.ask.mutateAsync({ id: ask.id, answers }).then(
      () => {
        drop()
        onResolved()
      },
      () => undefined,
    )
  }
  const leave = () => {
    void bulk.dismiss([item.id]).then((outs) => {
      if (!outs.some((o) => o.resolution !== 'failed')) return
      drop()
      onResolved()
    })
  }
  const doneBulk = (pr: Promise<{ resolution: string }[]>) => void pr.then((outs) => outs.some((o) => o.resolution !== 'failed') && onResolved())

  return (
    <>
      <Body>
        <AskHeader
          item={item}
          tags={
            deadline ? (
              <span className="inline-flex h-[21px] items-center rounded-[5px] bg-warning-bg px-1.5 text-[10.5px] font-semibold tracking-[0.04em] text-warning uppercase tabular-nums">
                {deadline}
              </span>
            ) : null
          }
          meta={
            <>
              <span>
                <strong className="font-semibold text-foreground">{asker.role}</strong> asks
              </span>
              <span className="tabular-nums">· waiting {age(item.waiting_since_ms ?? item.at_ms)}</span>
            </>
          }
          title={
            ask
              ? ask.questions.length === 1
                ? 'The agent has a question'
                : `The agent has ${ask.questions.length} questions`
              : item.title
          }
          lead={ask ? <DoubleChip ids={[ask.id]} recommended={recommendedLabel(ask.questions)} className="w-fit" /> : undefined}
        />

        {ask ? (
          <div className="flex flex-col gap-6 text-sm">
            {ask.questions.map((q, i) => (
              <QuestionBlock
                key={q.id}
                q={q}
                draft={draft.picks[i] ?? null}
                own={draft.own[i]}
                onChange={(d) => pick(i, d)}
                onOwn={(t) => typeOwn(i, t)}
                session={ask.session}
                entryKey={`${ask.id}/${q.id}`}
                voice={voice}
              />
            ))}
          </div>
        ) : (
          <p className="text-sm text-fg-secondary">
            The questions are not on this item (an older engine). Answer them in the session
            {item.session && (
              <>
                {' — '}
                <Link to="/c/$session" params={{ session: item.session }} className="underline underline-offset-2">
                  open it
                </Link>
              </>
            )}
            .
          </p>
        )}
      </Body>

      <ActionDock
        primary={
          <>
            <Button
              size="default"
              className="h-10 min-w-0 flex-1 rounded-[8px] font-semibold sm:h-9 sm:flex-initial"
              disabled={busy || !ask || !answered}
              onClick={() => send(draft.picks.map(toAnswer))}
            >
              Send
            </Button>
            {ask && !answered && (
              <span className="hidden truncate text-xs text-fg-tertiary sm:inline">Answer or skip every question</span>
            )}
          </>
        }
        secondary={
          <>
            <span className="hidden items-center gap-1.5 sm:inline-flex">
              <SnoozeMenu size="sm" disabled={busy} onPick={(until) => doneBulk(bulk.snooze([item.id], until))} />
              <Button
                size="sm"
                variant="outline"
                className={TONE_DANGER}
                disabled={busy}
                title={leaves ? DISMISS_HINT : 'Hide this question; the agent keeps waiting for it'}
                onClick={leave}
              >
                {dismissLabel(item, leaves)}
              </Button>
            </span>
            <MoreActionsMenu item={item} onResolved={onResolved} onDismiss={leave} />
          </>
        }
      />
    </>
  )
}
