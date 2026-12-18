// 248 §5 (`briefing-desktop.html`): the desktop "Brief me" panel. Status and controls, the transcript — every spoken
// sentence linked to its item (click focuses the Inbox card) with its source fields on hover — what was heard and how
// it was classified, the answer chips, the read-back yes/no, Undo while its window is open, the recap and the
// briefing log. Wide (≥ 64 rem container: the fixture, a full pane) it is the mock's three columns; in the Inbox's
// side panel the same blocks stack.

import { Pause, Play, SkipForward, Undo2, X } from 'lucide-react'
import { type ReactNode, useEffect, useRef, useState } from 'react'
import { effortColorVar } from '@/components/attention/effort-style'
import { Button } from '@/components/ui/button'
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
import {
  type AnswerSource,
  type BriefingHeard,
  type BriefingLogRow,
  type BriefingSentence,
  type BriefingState,
  type BriefingUtterance,
  pendingReadBack,
  undoLeftMs,
} from '@/lib/briefing'
import { notify } from '@/lib/notify'
import { cn } from '@/lib/utils'
import {
  type BriefItemInfo,
  type Tone,
  chipAnswer,
  classifierLabel,
  clock,
  currentChips,
  fieldLabel,
  heardAfter,
  itemOrdinal,
  outcomeLine,
  progress,
  queueTag,
  splitRef,
  statusLine,
  undoFraction,
  undoSeconds,
  validatorVerdict,
} from './model'

export type BriefingActions = {
  answer(transcript: string, opts: { source: AnswerSource; label: string }): Promise<void>
  undo(): Promise<void>
  next(): Promise<void>
  /** `briefing_stop`: the engine keeps the cursor 30 min. */
  pause(): Promise<void>
  /** Brief me again (`resume: true`). */
  resume(): Promise<void>
  /** Pause and hand the talk back; the panel closes. */
  end(): Promise<void>
}

export type BriefingPanelProps = {
  state: BriefingState
  actions: BriefingActions
  /** `briefing_log` rows; omitted = the log section is hidden. */
  log?: BriefingLogRow[] | null
  describe?: (item: string) => BriefItemInfo | undefined
  /** A transcript sentence was clicked: focus that item's card. */
  onFocusItem?: (item: string) => void
  /** Talk reported echo cancellation (`true`), none (`false`), or unknown. */
  aec?: boolean | null
  /** A frozen clock (fixture screenshots); live time otherwise. */
  now?: number
  /** Force one sentence's source tooltip open (`{ seq, sentence }`), for screenshots. */
  hover?: { seq: number; sentence: number } | null
  className?: string
}

const FIXED_SAY =
  'option name · more · repeat · skip · later / tomorrow · talk to it · answer plus a note · let theuth decide · undo · go back · stop'

const TONE_TEXT: Record<Tone, string> = {
  ok: 'text-success',
  warn: 'text-warning',
  danger: 'text-danger',
  muted: 'text-fg-tertiary',
  accent: 'text-fg-accent',
}
const TONE_TAG: Record<Tone, string> = {
  ok: 'bg-success-bg text-success',
  warn: 'bg-warning-bg text-warning',
  danger: 'bg-danger-bg text-danger',
  muted: 'bg-layer-2 text-fg-tertiary',
  accent: 'bg-fg-accent/12 text-fg-accent',
}

function Tag({ tone, children, className }: { tone: Tone; children: ReactNode; className?: string }) {
  return (
    <span
      className={cn(
        'inline-flex h-[18px] shrink-0 items-center rounded-[5px] px-1.5 text-[10px] font-semibold tracking-[0.04em] uppercase',
        TONE_TAG[tone],
        className,
      )}
    >
      {children}
    </span>
  )
}

/** Live time: ticks every `ms` while `live`, frozen when `frozen` is given. */
function useNow(frozen: number | undefined, live: boolean, ms: number): number {
  const [now, setNow] = useState(() => frozen ?? Date.now())
  useEffect(() => {
    if (frozen !== undefined || !live) return
    setNow(Date.now())
    const t = window.setInterval(() => setNow(Date.now()), ms)
    return () => window.clearInterval(t)
  }, [frozen, live, ms])
  return frozen ?? now
}

const hueVar = (info: BriefItemInfo | undefined): string | undefined =>
  info?.hue === undefined ? undefined : effortColorVar(info.hue)

function Dot({ info }: { info: BriefItemInfo | undefined }) {
  return (
    <span
      aria-hidden
      className="inline-block size-2 shrink-0 rounded-full bg-fg-tertiary"
      style={{ backgroundColor: hueVar(info) }}
    />
  )
}

export function BriefingPanel({
  state: st,
  actions,
  log,
  describe,
  onFocusItem,
  aec,
  now: frozen,
  hover,
  className,
}: BriefingPanelProps) {
  const live = st.status === 'running' || st.status === 'awaiting_read_back'
  const undoActive = frozen === undefined && undoLeftMs(st, Date.now()) > 0
  const now = useNow(frozen, live || undoActive, undoActive ? 250 : 1000)
  const undoLeft = undoLeftMs(st, now)
  const [busy, setBusy] = useState(false)
  const run = (f: () => Promise<void>) => {
    if (busy) return
    setBusy(true)
    void f()
      .catch((e: unknown) => notify.error(`Briefing: ${e instanceof Error ? e.message : String(e)}`))
      .finally(() => setBusy(false))
  }
  const answer = (label: string) => run(() => actions.answer(...chipAnswer(label)))
  const ids = st.items.map((i) => i.item)
  const info = (item: string | null | undefined) => (item ? describe?.(item) : undefined)
  const { done, total } = progress(st)
  const chips = currentChips(st)
  const readBack = pendingReadBack(st)
  const last = st.said[st.said.length - 1]
  const lastLine = last?.sentences[last.sentences.length - 1]?.text
  const lastHeard = st.heard[st.heard.length - 1]
  const polished = st.said.some((u) => u.polished)
  /** Log refs for people: `Build fixer · ask_line, outcomes`, one group per item. */
  const refsLine = (refs: string[]): string => {
    const groups = new Map<string, string[]>()
    for (const r of refs) {
      const p = splitRef(r, ids)
      const who = p.item ? (info(p.item)?.title ?? p.item) : 'briefing'
      const fs = groups.get(who) ?? []
      if (p.field && !fs.includes(p.field)) fs.push(p.field)
      groups.set(who, fs)
    }
    return [...groups].map(([who, fs]) => (fs.length ? `${who} · ${fs.join(', ')}` : who)).join(' — ')
  }

  // The transcript follows the newest line (what is being said or was just heard).
  const end = useRef<HTMLDivElement>(null)
  const lines = st.said.length + st.heard.length
  useEffect(() => {
    end.current?.scrollIntoView({ block: 'nearest' })
  }, [lines])
  const headTone: Tone = st.status === 'running' ? 'ok' : st.status === 'awaiting_read_back' ? 'warn' : 'muted'
  const headText =
    st.status === 'running' ? '● Live' : st.status === 'awaiting_read_back' ? 'Read-back' : statusLine(st)
  const phase =
    st.status === 'awaiting_read_back'
      ? 'Waiting for yes or no'
      : st.status === 'paused'
        ? 'Paused — Resume picks up where you stopped'
        : st.status === 'done'
          ? 'Briefing finished'
          : chips.length > 0
            ? `Listening — say ${chips.slice(0, 4).join(', ')}…`
            : 'Speaking'

  const utteranceTitle = (u: BriefingUtterance): ReactNode => {
    const who = info(u.item)?.title
    const ord = u.item ? itemOrdinal(st, u.item) : null
    switch (u.kind) {
      case 'overview':
        return 'Overview'
      case 'item':
        return ord ? `Item ${ord.n} of ${ord.of}${who ? ` · ${who}` : ''}` : (who ?? 'Item')
      case 'more':
        return `More${who ? ` · ${who}` : ''}`
      case 'read_back':
        return 'Read-back'
      case 'confirm':
        return 'Confirm'
      case 'boundary':
        return 'Lane boundary'
      case 'recap':
        return 'Recap'
      case 'notice':
        return 'New'
    }
  }

  const sentence = (u: BriefingUtterance, s: BriefingSentence, i: number) => {
    const item = s.item ?? u.item ?? null
    const color = hueVar(info(item))
    const forced = hover?.seq === u.seq && hover.sentence === i
    const parts = s.refs.map((r) => ({ ref: r, ...splitRef(r, ids) }))
    const fields = [...new Set(parts.map((p) => p.field || p.item || p.ref))]
    return (
      <span key={i}>
        <Tooltip open={forced || undefined}>
          <TooltipTrigger asChild>
            <button
              type="button"
              data-sentence={`${u.seq}.${i}`}
              onClick={() => item && onFocusItem?.(item)}
              className={cn(
                'inline cursor-pointer rounded-[3px] text-left underline decoration-dotted decoration-[1.5px] underline-offset-[5px] hover:bg-accent focus-visible:bg-accent focus-visible:outline-none',
                !color && 'decoration-border',
                forced && 'bg-accent',
              )}
              style={color ? { textDecorationColor: color } : undefined}
            >
              {s.text}
            </button>
          </TooltipTrigger>
          <TooltipContent side="top" className="max-w-[340px] text-left">
            {parts.length === 0 ? (
              <span>No source field (connective)</span>
            ) : (
              <span className="flex flex-col gap-1">
                <span className="text-[10px] font-semibold tracking-[0.06em] uppercase opacity-70">From</span>
                {parts.map((p) => (
                  <span key={p.ref} className="flex flex-col">
                    <span className="font-semibold">
                      {(p.item && info(p.item)?.title) ?? p.item ?? 'Briefing'} · {fieldLabel(p.field)}
                    </span>
                    <span className="font-mono text-[10.5px] opacity-70">{p.ref}</span>
                  </span>
                ))}
                {item && onFocusItem && <span className="opacity-70">Click to show the card</span>}
              </span>
            )}
          </TooltipContent>
        </Tooltip>
        {fields.length > 0 && (
          <span className="mx-1 inline-flex items-center rounded-[4px] bg-layer-2 px-1 align-[2px] font-mono text-[10px] leading-4 text-fg-tertiary">
            {fields.join(' · ')}
          </span>
        )}{' '}
      </span>
    )
  }

  const heardRow = (h: BriefingHeard, k: number) => {
    const out = outcomeLine(h.outcome)
    const undoHere = h.outcome.kind === 'acted' && h.outcome.undo_until_ms === st.undo_until_ms && undoLeft > 0
    return (
      <div key={k} className="mt-3">
        <div className="flex items-start gap-2.5">
          <span className="flex size-[26px] shrink-0 items-center justify-center rounded-full bg-primary text-[10px] font-bold text-primary-foreground">
            You
          </span>
          <div className="min-w-0 flex-1">
            <div className="rounded-xl bg-layer-2 px-3 py-2 text-[14px]">“{h.transcript}”</div>
            <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11.5px]">
              {h.answer ? (
                <>
                  <span className="text-fg-tertiary">{classifierLabel(h.answer.classifier)} ·</span>
                  <span className="rounded-full border border-foreground px-2 font-semibold text-foreground tabular-nums">
                    {h.answer.label} {Math.round(h.answer.confidence * 100)}%
                  </span>
                </>
              ) : (
                <span className="text-fg-tertiary">not classified ·</span>
              )}
              <span className={cn('font-medium', TONE_TEXT[out.tone])}>{out.text}</span>
              {h.answer?.note && <span className="truncate text-fg-tertiary">note: “{h.answer.note}”</span>}
            </div>
          </div>
        </div>
        {undoHere && (
          <div className="mt-3 flex items-center gap-2.5 rounded-[10px] border border-border-subtle bg-card px-3 py-2.5">
            <span className="font-bold text-success">✓</span>
            <div className="min-w-0 flex-1 text-[13px]">
              <b className="font-semibold">{h.outcome.kind === 'acted' ? h.outcome.action : ''}</b>
              {h.answer?.note && <span className="text-fg-tertiary"> · note: “{h.answer.note}”</span>}
            </div>
            <div className="h-1 w-[90px] overflow-hidden rounded-full bg-layer-2" aria-hidden>
              <i className="block h-full bg-success" style={{ width: `${undoFraction(undoLeft) * 100}%` }} />
            </div>
            <Button size="xs" variant="outline" disabled={busy} onClick={() => run(actions.undo)}>
              <Undo2 />
              Undo {undoSeconds(undoLeft)} s
            </Button>
          </div>
        )}
      </div>
    )
  }

  const utterance = (u: BriefingUtterance) => {
    const isPendingReadBack = u.kind === 'read_back' && readBack !== undefined && u.seq === last?.seq
    const color = hueVar(info(u.item))
    const isLast = u.seq === last?.seq
    return (
      <div
        key={u.seq}
        className={cn(
          'mt-3.5 rounded-[10px] border px-4 py-3.5',
          u.kind === 'read_back' ? 'border-danger/60 bg-danger-bg' : 'border-border-subtle bg-card',
        )}
      >
        <div className="mb-2 flex items-center gap-2 text-[11px] font-semibold tracking-[0.06em] text-fg-tertiary uppercase">
          {u.item && (
            <span
              aria-hidden
              className="inline-block size-3 rounded-[4px] bg-fg-tertiary"
              style={{ backgroundColor: color }}
            />
          )}
          <span className={cn(u.kind === 'read_back' && 'text-danger')}>{utteranceTitle(u)}</span>
          <span className="flex-1" />
          {u.polished && <span className="tracking-normal normal-case">polished</span>}
          <span className="tabular-nums">{u.words} words</span>
        </div>
        <div className="text-[14.5px] leading-[1.75]">{u.sentences.map((s, i) => sentence(u, s, i))}</div>
        {isPendingReadBack && (
          <div className="mt-2.5 flex flex-wrap items-center gap-2">
            <Button size="sm" disabled={busy} onClick={() => answer('yes')}>
              Yes{readBack?.answer ? ` — ${readBack.answer.label}` : ''}
            </Button>
            <Button size="sm" variant="outline" disabled={busy} onClick={() => answer('no')}>
              No
            </Button>
            <span className="text-xs text-fg-tertiary">or say “yes” / “no”</span>
          </div>
        )}
        {heardAfter(st, u.seq).map(heardRow)}
        {isLast && chips.length > 0 && (
          <div className="mt-3 flex flex-wrap items-center gap-1.5">
            <span className="text-[11.5px] text-fg-tertiary">Answer</span>
            {chips.map((c) => (
              <Button
                key={c}
                size="xs"
                variant="outline"
                className="rounded-full"
                disabled={busy}
                onClick={() => answer(c)}
              >
                {c}
              </Button>
            ))}
          </div>
        )}
      </div>
    )
  }

  return (
    <TooltipProvider delayDuration={150}>
      <section
        data-testid="briefing-panel"
        className={cn('@container min-h-0 overflow-hidden bg-background text-[13px] text-foreground', className)}
      >
        {/* Narrow: status on top, the rest scrolls. Wide: three columns, each scrolling on its own. */}
        <div className="flex h-full flex-col @5xl:grid @5xl:grid-cols-[300px_minmax(0,1fr)_320px] @5xl:grid-rows-1">
          {/* Status and controls */}
          <aside className="flex shrink-0 flex-col border-b border-border-subtle bg-layer-1 px-5 py-4 @5xl:min-h-0 @5xl:overflow-y-auto @5xl:border-r @5xl:border-b-0 @5xl:py-5">
            <div className="flex w-full items-center gap-2">
              <Tag tone={headTone} className="normal-case tracking-normal">
                {headText}
              </Tag>
              <span className="truncate text-xs font-medium text-fg-tertiary tabular-nums">
                Briefing{st.surface === 'desktop' ? '' : ` · ${st.surface}`} · {clock(st.started_ms, now)}
              </span>
              <span className="flex-1" />
              {(st.push_to_talk || aec !== undefined) && (
                <span className="shrink-0 rounded-[4px] border border-border-subtle px-1 font-mono text-[10.5px] text-fg-tertiary">
                  {st.push_to_talk ? 'push-to-talk' : aec ? 'AEC on' : 'AEC off'}
                </span>
              )}
            </div>
            <div
              aria-hidden
              className="mx-auto mt-8 mb-4 hidden size-[132px] rounded-full bg-[radial-gradient(circle_at_35%_30%,color-mix(in_oklab,var(--fg-accent)_35%,white),var(--fg-accent)_55%,color-mix(in_oklab,var(--fg-accent)_55%,black))] shadow-[0_0_0_10px_color-mix(in_oklab,var(--fg-accent)_12%,transparent),0_0_0_22px_color-mix(in_oklab,var(--fg-accent)_6%,transparent)] @5xl:block"
            />
            <p className="mt-2 text-xs font-medium text-fg-tertiary @5xl:text-center">{phase}</p>
            <div className="mt-2.5 flex items-center gap-2 text-xs text-fg-tertiary tabular-nums">
              <span>
                <b className="font-semibold text-foreground">{done}</b> of {total} done
              </span>
              <div className="h-1 flex-1 overflow-hidden rounded-full bg-layer-2" aria-hidden>
                <i className="block h-full bg-fg-accent" style={{ width: `${total ? (done / total) * 100 : 0}%` }} />
              </div>
            </div>
            {lastLine && <p className="mt-4 text-[15px] leading-snug font-medium @5xl:text-center">“{lastLine}”</p>}
            {lastHeard && (
              <p className="mt-2 text-[13px] text-fg-tertiary @5xl:text-center">You: “{lastHeard.transcript}”</p>
            )}
            <div className="mt-4 flex flex-wrap gap-1.5 @5xl:mt-auto @5xl:justify-center @5xl:pt-6">
              {st.status === 'paused' ? (
                <Button size="xs" variant="outline" disabled={busy} onClick={() => run(actions.resume)}>
                  <Play />
                  Resume
                </Button>
              ) : (
                <Button
                  size="xs"
                  variant="outline"
                  disabled={busy || st.status === 'done'}
                  onClick={() => run(actions.pause)}
                >
                  <Pause />
                  Pause
                </Button>
              )}
              <Button
                size="xs"
                variant="outline"
                disabled={busy || st.status !== 'running'}
                onClick={() => run(actions.next)}
              >
                <SkipForward />
                Next
              </Button>
              <Button size="xs" variant="outline" disabled={busy || undoLeft === 0} onClick={() => run(actions.undo)}>
                <Undo2 />
                Undo
              </Button>
              <Button
                size="xs"
                variant="outline"
                className="text-danger"
                disabled={busy}
                onClick={() => run(actions.end)}
              >
                <X />
                {st.status === 'done' ? 'Close' : 'End'}
              </Button>
            </div>
            {st.push_to_talk && st.status !== 'done' && (
              <p className="mt-2.5 text-[11.5px] leading-snug text-fg-tertiary @5xl:text-center">
                Hold the voice key to answer — no echo cancellation on this mic.
              </p>
            )}
          </aside>

          {/* Transcript */}
          <div className="min-h-0 flex-1 overflow-y-auto @5xl:contents">
            <main className="min-w-0 px-5 pb-4 @5xl:min-h-0 @5xl:overflow-y-auto @5xl:px-7 @5xl:pb-5">
              <div className="sticky top-0 z-10 -mx-5 flex items-baseline gap-2 bg-background px-5 pt-4 pb-1 @5xl:-mx-7 @5xl:px-7 @5xl:pt-5">
                <h2 className="text-[18px] font-bold">Brief me</h2>
                <span className="text-fg-tertiary">· transcript</span>
                <span className="flex-1" />
                <span className="rounded-full bg-layer-2 px-2 py-0.5 text-[11.5px] font-medium text-fg-tertiary">
                  {polished ? 'template + polish' : 'template'}
                </span>
              </div>
              {st.said.length === 0 && <p className="mt-4 text-fg-tertiary">Starting…</p>}
              {st.said.map(utterance)}
              {st.recap && (
                <div className="mt-3.5 rounded-[10px] border border-success-border bg-success-bg px-4 py-3.5">
                  <div className="mb-1.5 text-[11px] font-semibold tracking-[0.06em] text-success uppercase">Recap</div>
                  <p className="text-[14.5px] leading-relaxed">{st.recap.text}</p>
                  <p className="mt-1.5 text-xs text-fg-secondary tabular-nums">
                    {[
                      [st.recap.acted, 'acted'],
                      [st.recap.forwarded, 'sent to agents'],
                      [st.recap.later, 'for later'],
                      [st.recap.skipped, 'skipped'],
                      [st.recap.needs_screen, 'need your screen'],
                      [st.recap.answered_elsewhere, 'answered on screen'],
                      [st.recap.failed, 'failed'],
                    ]
                      .filter(([n]) => (n as number) > 0)
                      .map(([n, what]) => `${n} ${what}`)
                      .join(' · ') || 'Nothing acted'}
                  </p>
                </div>
              )}
              <div ref={end} aria-hidden />
            </main>

            {/* Queue, what to say, the log */}
            <aside className="min-w-0 border-t border-border-subtle bg-layer-1 px-5 py-4 @5xl:min-h-0 @5xl:overflow-y-auto @5xl:border-t-0 @5xl:border-l @5xl:py-5">
              <h3 className="mb-1.5 text-[13px] font-semibold">Queue</h3>
              <ol>
                {st.items.map((it) => {
                  const tag = queueTag(it.state)
                  const i = info(it.item)
                  return (
                    <li
                      key={it.item}
                      className="flex items-start gap-2.5 border-b border-border-subtle py-2 text-[12.5px] last:border-b-0"
                    >
                      <span
                        className={cn(
                          'w-[58px] shrink-0 pt-0.5 text-[10.5px] font-bold tracking-[0.04em] uppercase',
                          TONE_TEXT[tag.tone],
                        )}
                      >
                        {tag.text}
                      </span>
                      <button
                        type="button"
                        className="min-w-0 flex-1 text-left leading-snug hover:underline"
                        onClick={() => onFocusItem?.(it.item)}
                        title={it.item}
                      >
                        <span className="inline-flex items-center gap-1.5">
                          <Dot info={i} />
                          <b className="font-semibold">{i?.title ?? it.item}</b>
                        </span>
                        {(it.action || i?.detail) && (
                          <span className="text-fg-secondary"> — {it.action ?? i?.detail}</span>
                        )}
                        {it.lane === 'when_you_can' && (
                          <span className="block text-[11.5px] text-fg-tertiary">when you can</span>
                        )}
                      </button>
                    </li>
                  )
                })}
              </ol>

              <h3 className="mt-5 mb-1.5 text-[13px] font-semibold">Say</h3>
              <p className="text-[12.5px] leading-[1.7] text-fg-tertiary">
                {chips.length > 0 && <b className="font-semibold text-foreground">{chips.join(' · ')} · </b>}
                {FIXED_SAY}
              </p>

              {log && (
                <>
                  <h3 className="mt-5 mb-1.5 text-[13px] font-semibold">Briefing log</h3>
                  {log.length === 0 ? (
                    <p className="text-[12.5px] text-fg-tertiary">Nothing logged yet.</p>
                  ) : (
                    <ol data-testid="briefing-log">
                      {log.map((r) => {
                        const v = validatorVerdict(r.validator)
                        return (
                          <li
                            key={`${r.seq}:${r.at_ms}`}
                            className="border-b border-border-subtle py-2 text-[12px] last:border-b-0"
                          >
                            <div className="flex items-center gap-1.5">
                              <span className="font-mono text-[10.5px] text-fg-tertiary">#{r.seq}</span>
                              <Tag tone={v.tone} className="normal-case tracking-normal">
                                {v.text}
                              </Tag>
                              <span className="truncate font-mono text-[10.5px] text-fg-tertiary">
                                {r.model ?? 'no model'}
                              </span>
                            </div>
                            <p className="mt-1 leading-snug">{r.text}</p>
                            {r.refs.length > 0 && (
                              <p className="mt-0.5 font-mono text-[10px] leading-snug text-fg-tertiary">
                                {refsLine(r.refs)}
                              </p>
                            )}
                          </li>
                        )
                      })}
                    </ol>
                  )}
                </>
              )}
            </aside>
          </div>
        </div>
      </section>
    </TooltipProvider>
  )
}
