// Shared talk column and session hook, used by both `/talk/$session` (full view) and the chat composer's
// inline talk mode (compact variant and phone collapsed bar).

import { ChevronDown, ChevronUp } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { Orb } from '@/components/talk/Orb'
import { Subtitles } from '@/components/talk/Subtitles'
import { useTalkWave } from '@/components/talk/wave'
import { VoiceWave, type VoiceState } from '@/components/voice/VoiceWave'
import type { FrameSource, VisualFrame } from '@/lib/audio/types'
import { isIos, isIpad } from '@/lib/platform'
import { useApi } from '@/lib/rpc'
import * as talk from '@/lib/talk'
import { cn } from '@/lib/utils'
import type { State } from '@/rpc/bindings/method.talk.output'
import { useSessionField } from '@/store/sessions'

export const COMPACT_ORB_PX = 104
export const COMPACT_ORB_NARROW_PX = 80
export const COMPACT_ORB_BREAKPOINT_PX = 360
export const COLLAPSED_ORB_PX = 40

/** Orb diameter (px) for the compact composer talk column: 104 px normally, 80 px under 360 px width. */
export function compactOrbSize(width: number | undefined): number {
  return width !== undefined && width < COMPACT_ORB_BREAKPOINT_PX ? COMPACT_ORB_NARROW_PX : COMPACT_ORB_PX
}

/** Whether the Talk-mode composer offers phone collapse: narrow mobile viewport (< 768 px) or iPhone shell (excludes iPad/desktop). */
export function isTalkCollapsible(isMobile: boolean, ios = isIos(), ipad = isIpad()): boolean {
  return isMobile || (ios && !ipad)
}

/** Esc while the agent thinks, works, speaks or holds cancels the agent's turn (76 §5.2). */
export function canCancelTalkOnEsc(here: boolean, state: State): boolean {
  return here && state !== 'listening' && state !== 'idle' && state !== 'interrupted'
}

/** Accessible label for the orb button across active, connecting, elsewhere, and idle states. */
export function talkAriaLabel(
  here: boolean,
  elsewhere: boolean,
  otherTitle?: string,
  phase?: talk.Talk['phase'],
): string {
  if (here && phase === 'starting') return 'Connecting…'
  return here ? 'Stop talking' : elsewhere ? `Talking in ${otherTitle || 'another chat'}` : 'Start talking'
}

/**
 * Action taken when the user taps the Talk orb.
 * While `starting` (CallKit / Noise handshake still connecting) or `stopping`, tapping the orb is a
 * no-op so an accidental double-tap or a tap during connect never hangs up the call; only the
 * explicit End talk button or a tap once `phase === 'on'` stops it.
 */
export function talkOrbAction(
  here: boolean,
  elsewhere: boolean,
  phase: talk.Talk['phase'],
  session: string | null,
): 'start' | 'stop' | 'noop' {
  if (here) return phase === 'starting' || phase === 'stopping' ? 'noop' : 'stop'
  if (!elsewhere && session) return 'start'
  return 'noop'
}

export type TalkOpenAction =
  | { kind: 'inline' }
  | { kind: 'open-chat'; session: string }
  | { kind: 'open-elsewhere'; session: string }

/** What the composer should do after `talk.open(api, currentSession)` resolves to `targetSession`. */
export function talkOpenAction(currentSession: string | null, targetSession: string, wasElsewhere: boolean): TalkOpenAction {
  if (wasElsewhere) return { kind: 'open-elsewhere', session: targetSession }
  if (currentSession === null) return { kind: 'open-chat', session: targetSession }
  if (targetSession === currentSession) return { kind: 'inline' }
  return { kind: 'open-elsewhere', session: targetSession }
}

export interface TalkSessionView {
  talk: talk.Talk
  here: boolean
  elsewhere: boolean
  otherTitle: string | undefined
  state: State
  orb: talk.OrbState
  wave: VoiceState
  source: FrameSource<VisualFrame> | null
  phase: string
  hint: string | null
  label: string
  agentSub: string
  userSub: string
  caption: string | null
  toggle: () => void
  stop: () => void
}

export type CollapsedTalkPreview = {
  text: string
  tone: 'agent' | 'user' | 'caption' | 'hint'
}

/** Pick the single live preview line shown beside the orb in the collapsed phone Talk bar. */
export function collapsedTalkPreview(
  view: Pick<TalkSessionView, 'state' | 'agentSub' | 'userSub' | 'caption' | 'hint'>,
): CollapsedTalkPreview {
  const agent = view.agentSub.trim()
  const user = view.userSub.trim()
  if ((view.state === 'speaking' || view.state === 'holding') && agent) return { text: agent, tone: 'agent' }
  if (user) return { text: user, tone: 'user' }
  if (agent) return { text: agent, tone: 'agent' }
  const caption = view.caption?.trim() ?? ''
  if (caption) return { text: caption, tone: 'caption' }
  const hint = view.hint?.trim() ?? ''
  return { text: hint, tone: 'hint' }
}

/** Live talk view-model for `session`: state, orb, waveform source, subtitles, labels and toggle/stop actions. */
export function useTalkSession(session: string | null, enabled = true): TalkSessionView {
  const api = useApi()
  const t = talk.useTalk()
  const activity = useSessionField(session ?? '', 'activity')
  const otherTitle = useSessionField(t.session ?? '', 'title')

  /** The talk runs on this session (started here or attached via `talk_status`). */
  const here = enabled && t.phase !== 'off' && session !== null && t.session === session
  /** …or on another one: the daemon holds one talk. */
  const elsewhere = t.phase !== 'off' && t.session !== null && t.session !== session
  const state: State = here ? t.state : 'idle'
  const orb = talk.orbState(state)
  // 82 §D: the band under the orb, off the talk's live frames (`components/talk/wave.ts`).
  const { wave, source } = useTalkWave(here, state)

  const toggle = () => {
    const act = talkOrbAction(here, elsewhere, t.phase, session)
    if (act === 'stop') void talk.stop(api)
    else if (act === 'start' && session) void talk.start(api, session)
  }
  const stop = () => {
    if (here) void talk.stop(api)
  }

  const connecting = here && t.phase === 'starting'
  const caption = here ? t.degraded : null
  // A2: the turn's phase, muted, above the orb (`talk.phaseLine`).
  const phase = connecting ? 'Connecting…' : here ? talk.phaseLine(state, activity === 'tool', t.subs.agent !== '') : ''
  // A4: what the tap does now, below the subtitles. Never show "Tap the orb to speak" while connecting.
  const hint = elsewhere || connecting ? null : talk.orbHint(state)
  const label = talkAriaLabel(here, elsewhere, otherTitle, t.phase)

  return {
    talk: t,
    here,
    elsewhere,
    otherTitle,
    state,
    orb,
    wave,
    source,
    phase,
    hint,
    label,
    agentSub: here ? t.subs.agent : '',
    userSub: here ? t.subs.user : '',
    caption,
    toggle,
    stop,
  }
}

/**
 * The vertical talk column: phase line, orb, voice waveform, subtitles, and tap hint.
 * `compact` renders the tighter variant inside the chat composer (104 px orb, 80 px under 360 px width,
 * h-7 waveform, 15 px subtitles, 12 px gaps). When `onCollapse` is provided (phone layout), a small
 * collapse chevron sits in the top-right corner without altering the vertical flow.
 */
export function TalkColumn({
  view,
  size,
  compact = false,
  onCollapse,
  className,
}: {
  view: TalkSessionView
  size?: number
  compact?: boolean
  onCollapse?: () => void
  className?: string
}) {
  const rootRef = useRef<HTMLDivElement>(null)
  const [autoSize, setAutoSize] = useState(COMPACT_ORB_PX)

  useEffect(() => {
    if (size !== undefined) return
    const el = rootRef.current
    if (!el) return
    if (el.clientWidth > 0) setAutoSize(compactOrbSize(el.clientWidth))
    if (typeof ResizeObserver === 'undefined') return
    const ro = new ResizeObserver(([e]) => {
      if (e && e.contentRect.width > 0) setAutoSize(compactOrbSize(e.contentRect.width))
    })
    ro.observe(el)
    return () => ro.disconnect()
  }, [size])

  const orbSize = size ?? autoSize

  return (
    <div
      ref={rootRef}
      data-talk-column=""
      className={cn(
        'flex w-full min-w-0 flex-col items-center justify-center',
        onCollapse && 'relative',
        compact ? 'gap-3 py-2' : 'gap-10',
        className,
      )}
    >
      {onCollapse && (
        <button
          type="button"
          data-talk-collapse=""
          aria-label="Collapse talk composer"
          aria-expanded={true}
          title="Collapse talk composer"
          onClick={onCollapse}
          className="absolute top-0 right-0 flex size-7 items-center justify-center rounded-full text-fg-tertiary transition-colors hover:bg-surface-hover hover:text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring motion-reduce:transition-none touch-manipulation after:absolute after:-inset-1.5"
        >
          <ChevronDown className="size-4" aria-hidden="true" />
        </button>
      )}
      <p
        aria-live="polite"
        className={cn(
          'h-[1lh] text-center text-xs text-fg-tertiary transition-opacity duration-150 motion-reduce:transition-none',
          onCollapse && 'px-8',
          view.phase ? 'opacity-100' : 'opacity-0',
        )}
      >
        {view.phase}
      </p>
      <Orb state={view.orb} size={orbSize} onClick={view.toggle} label={view.label} />
      <VoiceWave
        state={view.wave}
        source={view.source}
        label="Voice level"
        className={cn('shrink-0', compact ? 'h-7' : orbSize >= 320 ? 'h-16' : 'h-14')}
        style={{ width: orbSize }}
      />
      <Subtitles agent={view.agentSub} user={view.userSub} caption={view.caption} compact={compact} />
      <p className={cn('h-[1lh] text-center text-xs text-fg-tertiary transition-opacity duration-150 motion-reduce:transition-none', view.hint ? 'opacity-100' : 'opacity-0')}>
        {view.hint}
      </p>
    </div>
  )
}

/**
 * Compact collapsed phone Talk bar: small orb on the left (same `talkOrbAction` tap semantics), live
 * status indicator + truncated 1–2 line preview to its right (tapping expands), expand chevron on the
 * right, and a thin live waveform strip along the bottom edge.
 */
export function TalkCollapsedBar({
  view,
  onExpand,
  className,
}: {
  view: TalkSessionView
  onExpand: () => void
  className?: string
}) {
  const preview = collapsedTalkPreview(view)
  const pulsing = view.orb === 'thinking' || view.talk.phase === 'starting'

  return (
    <div data-talk-collapsed="" className={cn('relative flex w-full min-w-0 flex-col overflow-hidden rounded-2xl', className)}>
      <div className="flex min-w-0 items-center gap-3 px-3 pt-2 pb-1">
        <Orb state={view.orb} size={COLLAPSED_ORB_PX} onClick={view.toggle} label={view.label} />
        <div
          data-talk-preview=""
          onClick={onExpand}
          className="flex min-w-0 flex-1 cursor-pointer flex-col justify-center gap-0.5 text-left select-none"
        >
          {view.phase && (
            <div
              data-talk-status=""
              aria-live="polite"
              className="flex min-w-0 items-center gap-1.5 text-[11px] font-medium leading-tight text-fg-tertiary"
            >
              <span
                aria-hidden="true"
                data-talk-status-dot={view.orb}
                className={cn(
                  'size-1.5 shrink-0 rounded-full',
                  view.orb === 'speaking'
                    ? 'bg-fg-accent'
                    : pulsing
                      ? 'bg-fg-accent/80 talk-status-dot-pulse'
                      : view.state === 'listening'
                        ? 'bg-fg-accent/70'
                        : 'bg-fg-tertiary/60',
                )}
              />
              <span className="truncate">{view.phase}</span>
            </div>
          )}
          {preview.text && (
            <p
              data-talk-preview-text=""
              data-tone={preview.tone}
              aria-live="polite"
              className={cn(
                'line-clamp-2 break-words text-[13px] leading-snug',
                preview.tone === 'agent'
                  ? 'text-foreground'
                  : preview.tone === 'user'
                    ? 'text-fg-secondary'
                    : 'text-fg-tertiary',
              )}
            >
              {preview.text}
            </p>
          )}
        </div>
        <button
          type="button"
          data-talk-expand=""
          aria-label="Expand talk composer"
          aria-expanded={false}
          title="Expand talk composer"
          onClick={(e) => {
            e.stopPropagation()
            onExpand()
          }}
          className="relative flex size-8 shrink-0 items-center justify-center rounded-full text-fg-tertiary transition-colors hover:bg-surface-hover hover:text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring motion-reduce:transition-none touch-manipulation after:absolute after:-inset-1.5"
        >
          <ChevronUp className="size-4" aria-hidden="true" />
        </button>
      </div>
      <div className="px-3 pb-1">
        <VoiceWave state={view.wave} source={view.source} label="Voice level" className="h-5 w-full" />
      </div>
    </div>
  )
}
