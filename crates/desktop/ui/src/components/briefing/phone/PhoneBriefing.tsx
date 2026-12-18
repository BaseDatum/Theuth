// 248 §5.4 (`briefing-phone.html`, `png/briefing-phone-{light,dark}.png`): the phone briefing screen — the
// CallKit-style call view while a briefing runs: who and where (call line), the current item card (what theuth said,
// what you said, the read-back with yes/no), answer chips, the counts, the call keys (mute · undo · skip · pause or
// resume · queue · end), the transcript with every line linked to its item, and the recap once done. The call
// screen is dark in both themes, as in the mock.

import { List, Mic, MicOff, Pause, Play, SkipForward, Undo2, X } from 'lucide-react'
import { type ReactNode, useEffect, useState } from 'react'
import { type AnswerSource, type BriefingState, undoLeftMs } from '@/lib/briefing'
import { notify } from '@/lib/notify'
import { cn } from '@/lib/utils'
import { type BriefItemInfo, chipAnswer, queueTag, undoSeconds } from '../model'
import { type PhoneKey, callLine, currentCard, phoneCounts, phoneKeys, transcriptLines } from './model'

export type PhoneBriefingActions = {
  answer(transcript: string, opts: { source: AnswerSource; label: string }): Promise<void>
  undo(): Promise<void>
  skip(): Promise<void>
  pause(): Promise<void>
  resume(): Promise<void>
  end(): Promise<void>
  /** `null` when the call cannot be muted from here (no native call). */
  mute: ((muted: boolean) => Promise<void>) | null
}

const run = (what: string, p: Promise<void>) =>
  void p.catch((e: unknown) => notify.error(`${what}: ${e instanceof Error ? e.message : String(e)}`))

/** The phone screen for one briefing. `now` is injectable so the dev fixture can freeze the clock. */
export function PhoneBriefing({
  state,
  describe,
  actions,
  muted = false,
  now: fixedNow,
  onFocusItem,
  className,
}: {
  state: BriefingState
  describe: (item: string) => BriefItemInfo | undefined
  actions: PhoneBriefingActions
  muted?: boolean
  now?: number
  onFocusItem?: (item: string) => void
  className?: string
}) {
  const [tick, setTick] = useState(() => Date.now())
  const [queue, setQueue] = useState(false)
  useEffect(() => {
    if (fixedNow !== undefined) return
    const t = setInterval(() => setTick(Date.now()), 1000)
    return () => clearInterval(t)
  }, [fixedNow])
  const now = fixedNow ?? tick
  const card = currentCard(state)
  const info = card ? describe(card.item) : undefined
  const undoLeft = undoLeftMs(state, now)
  const lines = transcriptLines(state)

  const keys: Record<PhoneKey, { icon: ReactNode; label: string; on(): void; danger?: boolean; active?: boolean }> = {
    mute: {
      icon: muted ? <MicOff /> : <Mic />,
      label: muted ? 'unmute' : 'mute',
      on: () => actions.mute && run('Mute', actions.mute(!muted)),
      active: muted,
    },
    undo: { icon: <Undo2 />, label: `undo ${undoSeconds(undoLeft)}s`, on: () => run('Undo', actions.undo()) },
    skip: { icon: <SkipForward />, label: 'skip', on: () => run('Skip', actions.skip()) },
    pause: { icon: <Pause />, label: 'pause', on: () => run('Pause', actions.pause()) },
    resume: { icon: <Play />, label: 'resume', on: () => run('Resume', actions.resume()) },
    queue: { icon: <List />, label: 'queue', on: () => setQueue((q) => !q), active: queue },
    end: { icon: <X />, label: 'end', on: () => run('End', actions.end()), danger: true },
  }
  const shown = phoneKeys(state, now).filter((k) => k !== 'mute' || actions.mute)

  return (
    <section
      aria-label="Briefing"
      className={cn(
        'flex h-full min-h-0 flex-col bg-[linear-gradient(180deg,#1b1530,#08070c)] px-[22px] pt-6 pb-5 text-[#f2f0f7]',
        className,
      )}
    >
      <header className="text-center">
        <b className="text-[24px] font-[650]">theuth</b>
        <div className="mt-0.5 text-[14px] opacity-65" data-testid="call-line">
          {callLine(state, now)}
        </div>
      </header>

      <div className="mt-4 min-h-0 flex-1 overflow-y-auto">
        {card ? (
          <div className="rounded-2xl border border-white/12 bg-white/7 p-3.5">
            <button
              type="button"
              className="text-left text-[11px] font-semibold tracking-[.06em] uppercase opacity-60"
              onClick={() => onFocusItem?.(card.item)}
            >
              {info ? [info.title, info.detail].filter(Boolean).join(' · ') : card.item}
            </button>
            <p className="mt-1.5 text-[16px] leading-[1.45]">“{card.say}”</p>
            {card.you && <p className="mt-2.5 text-[14px] opacity-75">You: “{card.you}”</p>}
            {card.readBack && (
              <div className="mt-3 rounded-xl border border-[rgba(251,146,60,.6)] bg-[rgba(251,146,60,.15)] px-3 py-2.5 text-[14px]">
                <b>{card.readBack}</b>
                <div className="mt-0.5 text-[12.5px] opacity-75">Say “yes” or “no”</div>
                <div className="mt-2 flex gap-2">
                  {['yes', 'no'].map((l) => (
                    <button
                      key={l}
                      type="button"
                      className="h-9 flex-1 rounded-lg bg-white/14 text-[14px] font-medium capitalize"
                      onClick={() => run('Answer', actions.answer(...chipAnswer(l)))}
                    >
                      {l}
                    </button>
                  ))}
                </div>
              </div>
            )}
            {card.chips.length > 0 && (
              <div className="mt-3 flex flex-wrap gap-2" aria-label="Answers">
                {card.chips.map((l) => (
                  <button
                    key={l}
                    type="button"
                    className="h-8 rounded-full bg-white/14 px-3 text-[13px] font-medium"
                    onClick={() => run('Answer', actions.answer(...chipAnswer(l)))}
                  >
                    {l}
                  </button>
                ))}
              </div>
            )}
          </div>
        ) : state.recap ? (
          <div className="rounded-2xl border border-white/12 bg-white/7 p-3.5" aria-label="Recap">
            <div className="text-[11px] font-semibold tracking-[.06em] uppercase opacity-60">Recap</div>
            <p className="mt-1.5 text-[16px] leading-[1.45]">{state.recap.text}</p>
          </div>
        ) : null}

        <div className="mt-3.5 text-center text-[12.5px] opacity-60">{phoneCounts(state)}</div>

        {queue ? (
          <ol className="mt-3 space-y-1.5" aria-label="Queue">
            {state.items.map((i, n) => {
              const d = describe(i.item)
              const tag = queueTag(i.state)
              return (
                <li key={i.item}>
                  <button
                    type="button"
                    className="flex w-full items-center gap-2 text-left text-[13px]"
                    onClick={() => onFocusItem?.(i.item)}
                  >
                    <span className="w-4 tabular-nums opacity-60">{n + 1}</span>
                    <span className="min-w-0 flex-1 truncate">{d?.title ?? i.item}</span>
                    <span
                      className={cn(
                        'rounded px-1.5 text-[10px] font-semibold uppercase',
                        tag.tone === 'accent' ? 'bg-[#a78bfa]/30' : 'bg-white/10 opacity-80',
                      )}
                    >
                      {tag.text}
                    </span>
                  </button>
                </li>
              )
            })}
          </ol>
        ) : (
          <ol className="mt-3 space-y-1" aria-label="Transcript">
            {lines.map((l) => (
              <li key={l.key} className={cn('text-[13px] leading-snug', l.who === 'you' ? 'text-right' : 'opacity-80')}>
                <button
                  type="button"
                  disabled={!l.item}
                  className="text-inherit text-left disabled:cursor-default"
                  onClick={() => l.item && onFocusItem?.(l.item)}
                  title={l.item ? (describe(l.item)?.title ?? l.item) : undefined}
                >
                  {l.who === 'you' ? `“${l.text}”` : l.text}
                  {l.note && <span className="ml-1 text-[11px] opacity-60">· {l.note}</span>}
                </button>
              </li>
            ))}
          </ol>
        )}
      </div>

      <nav className="mt-4 grid grid-cols-3 justify-items-center gap-y-4" aria-label="Call keys">
        {shown.map((k) => {
          const key = keys[k]
          return (
            <button
              key={k}
              type="button"
              className="flex flex-col items-center gap-1.5 text-[12px] opacity-90"
              onClick={key.on}
              aria-label={key.label}
            >
              <span
                className={cn(
                  'flex size-16 items-center justify-center rounded-full [&_svg]:size-6',
                  key.danger ? 'bg-[#ef4444]' : key.active ? 'bg-white/40' : 'bg-white/14',
                )}
              >
                {key.icon}
              </span>
              {key.label}
            </button>
          )
        })}
      </nav>
    </section>
  )
}
