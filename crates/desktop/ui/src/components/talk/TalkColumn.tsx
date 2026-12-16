// Shared talk column and session hook, used by both `/talk/$session` (full view) and the chat composer's
// inline talk mode (compact variant).

import { useEffect, useRef, useState } from 'react'
import { Orb } from '@/components/talk/Orb'
import { Subtitles } from '@/components/talk/Subtitles'
import { useTalkWave } from '@/components/talk/wave'
import { VoiceWave, type VoiceState } from '@/components/voice/VoiceWave'
import type { FrameSource, VisualFrame } from '@/lib/audio/types'
import { useApi } from '@/lib/rpc'
import * as talk from '@/lib/talk'
import { cn } from '@/lib/utils'
import type { State } from '@/rpc/bindings/method.talk.output'
import { useSessionField } from '@/store/sessions'

export const COMPACT_ORB_PX = 104
export const COMPACT_ORB_NARROW_PX = 80
export const COMPACT_ORB_BREAKPOINT_PX = 360

/** Orb diameter (px) for the compact composer talk column: 104 px normally, 80 px under 360 px width. */
export function compactOrbSize(width: number | undefined): number {
  return width !== undefined && width < COMPACT_ORB_BREAKPOINT_PX ? COMPACT_ORB_NARROW_PX : COMPACT_ORB_PX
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
 * h-7 waveform, 15 px subtitles, 12 px gaps).
 */
export function TalkColumn({
  view,
  size,
  compact = false,
  className,
}: {
  view: TalkSessionView
  size?: number
  compact?: boolean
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
      className={cn('flex w-full min-w-0 flex-col items-center justify-center', compact ? 'gap-3 py-2' : 'gap-10', className)}
    >
      <p aria-live="polite" className={cn('h-[1lh] text-center text-xs text-fg-tertiary transition-opacity duration-150 motion-reduce:transition-none', view.phase ? 'opacity-100' : 'opacity-0')}>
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
