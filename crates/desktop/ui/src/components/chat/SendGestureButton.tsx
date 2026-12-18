import { Ban, ChevronUp, CornerDownLeft, GitFork, X, Zap } from 'lucide-react'
import { ContextMenu } from 'radix-ui'
import {
  type CSSProperties,
  type PointerEvent as ReactPointerEvent,
  type SyntheticEvent,
  useEffect,
  useRef,
  useState,
} from 'react'
import { createPortal } from 'react-dom'
import { SendMark } from '@/components/Mark'
import { Button } from '@/components/ui/button'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { haptics } from '@/lib/haptics'
import { touch } from '@/lib/platform'
import {
  DRAG_UP_PX,
  dragProgress,
  HOLD_MS,
  SEND_IDLE,
  type SendGestureCaps,
  type SendGestureEvent,
  type SendGestureState,
  stepSendGesture,
  supportsHoldGesture,
} from '@/lib/send-gesture'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { cn } from '@/lib/utils'

const MENU_CONTENT = 'z-70 min-w-52 rounded-lg border border-border-subtle bg-popover p-1 text-popover-foreground shadow-lg'
const MENU_ITEM =
  'relative flex cursor-default items-center gap-2 rounded-md px-2.5 py-1.5 text-sm outline-hidden select-none focus:bg-accent focus:text-accent-foreground data-[disabled]:pointer-events-none data-[disabled]:opacity-50 pointer-coarse:min-h-11'

const BUTTON_TOUCH_STYLE: CSSProperties = {
  touchAction: 'none',
  userSelect: 'none',
  WebkitUserSelect: 'none',
  WebkitTouchCallout: 'none',
}

export type SendGestureChords = {
  send: string
  interject: string
  fork: string
}

export type SendGestureAffordanceProps = {
  state: SendGestureState
  running: boolean
  canFork: boolean
  forkRefusal: string | null
  /** True when the drag-up "New stream" target should be rendered at all. */
  showForkTarget: boolean
  /** Optional inline mode for dev fixtures (renders positioned relative to its container instead of fixed viewport portal). */
  inline?: boolean
  anchor?: { x: number; y: number; right: number } | null
}

/**
 * Rising vertical track & action pill shown once a hold registers on the send button.
 * Modeled on iOS Voice Memos / WhatsApp hold-to-record:
 * - Top target: "New stream" (highlights in Egyptian blue when armed; shows disabled with refusal reason when refused)
 * - Middle rail: upward chevron + live fill proportional to upward drag progress
 * - Bottom status pill: current release action ("Release to interrupt", "Release for new stream", "Can't fork — release to cancel", etc.)
 */
export function SendGestureAffordance({
  state,
  running,
  canFork,
  forkRefusal,
  showForkTarget,
  inline = false,
  anchor = null,
}: SendGestureAffordanceProps) {
  const active =
    state.phase === 'held' || state.phase === 'armed' || state.phase === 'refused' || state.phase === 'cancelled'
  if (!active) return null

  const armed = state.phase === 'armed'
  const refused = state.phase === 'refused'
  const cancelled = state.phase === 'cancelled'
  const forkDisabled = !canFork && forkRefusal !== null
  const progress = dragProgress(state)

  const actionLabel = cancelled
    ? 'Cancelled — release'
    : armed
      ? 'Release for new stream'
      : refused
        ? "Can't fork — release to cancel"
        : running
          ? 'Release to interrupt'
          : 'Release to send'

  const content = (
    <div
      data-send-gesture-affordance=""
      data-phase={state.phase}
      className={cn(
        'pointer-events-none flex flex-col items-end gap-1.5',
        !inline && 'fixed z-70',
      )}
      style={
        inline
          ? undefined
          : anchor
            ? {
                right: Math.max(12, (typeof window !== 'undefined' ? window.innerWidth : 400) - anchor.right),
                bottom: Math.max(12, (typeof window !== 'undefined' ? window.innerHeight : 800) - anchor.y + 10),
              }
            : undefined
      }
      aria-hidden="true"
    >
      {/* Top target: New stream (enabled or refused) */}
      {showForkTarget && !cancelled && (
        <div
          data-send-stream-target=""
          data-armed={armed ? 'true' : 'false'}
          data-refusal={forkDisabled ? forkRefusal ?? undefined : undefined}
          className={cn(
            'flex max-w-[min(16rem,calc(100vw-24px))] flex-col items-end rounded-2xl border px-3 py-2 shadow-lg motion-safe:transition-[background-color,border-color,color,transform,opacity] motion-safe:duration-150 motion-reduce:transition-none',
            armed
              ? 'border-fg-accent bg-fg-accent text-primary-foreground motion-safe:-translate-y-1 motion-safe:scale-[1.03]'
              : refused
                ? 'border-dashed border-border-strong bg-popover/95 text-fg-tertiary opacity-90'
                : forkDisabled
                  ? 'border-border-subtle bg-popover/90 text-fg-tertiary opacity-75'
                  : 'border-border-subtle bg-popover text-fg-primary',
          )}
        >
          <div className="flex items-center gap-1.5 text-xs font-medium whitespace-nowrap">
            {forkDisabled ? (
              <Ban className="size-3.5 shrink-0" />
            ) : (
              <GitFork className={cn('size-3.5 shrink-0', !armed && 'text-fg-accent')} />
            )}
            <span>New stream</span>
          </div>
          {forkDisabled && forkRefusal && (
            <span className="mt-0.5 text-right text-[11px] leading-tight text-fg-tertiary">
              {forkRefusal}
            </span>
          )}
        </div>
      )}

      {/* Vertical track + upward chevron aligned directly over the send button center */}
      {showForkTarget && !cancelled && (
        <div className="mr-[11px] flex flex-col items-center gap-0.5">
          <ChevronUp
            className={cn(
              'size-3.5 motion-safe:transition-colors motion-safe:duration-120 motion-reduce:transition-none',
              armed
                ? 'text-fg-accent'
                : forkDisabled
                  ? 'text-fg-tertiary/60'
                  : 'text-fg-tertiary motion-safe:animate-bounce',
            )}
          />
          <div className="relative h-7 w-1.5 overflow-hidden rounded-full bg-border-subtle">
            <div
              className={cn(
                'absolute right-0 bottom-0 left-0 rounded-full motion-safe:transition-[height,background-color] motion-safe:duration-75 motion-reduce:transition-none',
                armed ? 'bg-fg-accent' : forkDisabled ? 'bg-fg-tertiary/40' : 'bg-fg-accent/70',
              )}
              style={{ height: `${Math.round(Math.max(12, progress * 100))}%` }}
            />
          </div>
        </div>
      )}

      {/* Current release action label pill */}
      <div
        data-send-gesture-label=""
        className={cn(
          'flex max-w-[min(18rem,calc(100vw-24px))] items-center gap-1.5 rounded-full border px-3 py-1.5 text-xs font-medium whitespace-nowrap shadow-lg motion-safe:transition-colors motion-safe:duration-120 motion-reduce:transition-none',
          armed
            ? 'border-fg-accent bg-fg-accent text-primary-foreground'
            : cancelled || refused
              ? 'border-border-subtle bg-popover text-fg-tertiary'
              : running
                ? 'border-border-strong bg-primary text-primary-foreground'
                : 'border-border-subtle bg-popover text-fg-primary',
        )}
      >
        {cancelled ? (
          <X className="size-3.5 shrink-0" />
        ) : armed ? (
          <GitFork className="size-3.5 shrink-0" />
        ) : refused ? (
          <Ban className="size-3.5 shrink-0" />
        ) : running ? (
          <Zap className="size-3.5 shrink-0" />
        ) : (
          <CornerDownLeft className="size-3.5 shrink-0" />
        )}
        <span>{actionLabel}</span>
      </div>
    </div>
  )

  if (inline) return content
  if (typeof document === 'undefined') return null
  return createPortal(content, document.body)
}

export type SendGestureButtonProps = {
  /** True while a turn is running. */
  running: boolean
  /** True when the composer box has sendable content. */
  filled: boolean
  /** True when steers are already queued behind the running turn. */
  hasQueued?: boolean
  /** True when sending is blocked (busy / readOnly / starting / uploading). */
  blocked?: boolean
  /** Upload or draft waiting reason shown in tooltip when idle & blocked. */
  waiting?: string | null
  /** Whether parallel stream forking is a concept on this composer (session exists, !broadcast, !deliver). */
  showForkOption: boolean
  /** Refusal reason from `parallelStreamRefusal` when forking is disallowed on this session. */
  streamRefusal: string | null
  /** Formatted keyboard chords for tooltip, aria-description, and context menu. */
  chords: SendGestureChords
  /** Tap when idle. */
  onSend: () => void
  /** Tap when running (queues steer). */
  onQueue: () => void
  /** Hold + release when running (interrupt / flush). */
  onInterrupt: () => void
  /** Hold + drag up + release (fork_stream_send). */
  onFork: () => void
  /** Visual animation props inherited from SendButton. */
  sent?: number
  playing?: boolean
  arrive?: boolean
  onArrived?: () => void
}

export function SendGestureButton({
  running,
  filled,
  hasQueued = false,
  blocked = false,
  waiting = null,
  showForkOption,
  streamRefusal,
  chords,
  onSend,
  onQueue,
  onInterrupt,
  onFork,
  sent = 0,
  playing = false,
  arrive = false,
  onArrived,
}: SendGestureButtonProps) {
  const [gesture, setGesture] = useState<SendGestureState>(SEND_IDLE)
  const [anchor, setAnchor] = useState<{ x: number; y: number; right: number } | null>(null)
  const [tipShown, setTipShown] = useState(false)
  const btnRef = useRef<HTMLButtonElement>(null)
  const timerRef = useRef<number | undefined>(undefined)
  const swallowClickRef = useRef(false)
  const swallowTimerRef = useRef<number | undefined>(undefined)
  const stateRef = useRef<SendGestureState>(gesture)
  stateRef.current = gesture

  const canTap = filled && !blocked && waiting === null
  const canInterrupt = running && (filled || hasQueued) && !blocked && waiting === null
  const canFork = showForkOption && streamRefusal === null && filled && !blocked && waiting === null
  const forkRefusal = showForkOption && filled ? streamRefusal : null
  const showForkTarget = showForkOption && filled && (canFork || forkRefusal !== null)

  const caps: SendGestureCaps = {
    running,
    canTap,
    canInterrupt,
    canFork,
    forkRefusal,
  }
  const capsRef = useRef(caps)
  capsRef.current = caps

  const cbRef = useRef({ onSend, onQueue, onInterrupt, onFork })
  cbRef.current = { onSend, onQueue, onInterrupt, onFork }

  const measure = () => {
    const r = btnRef.current?.getBoundingClientRect()
    if (r) setAnchor({ x: r.left + r.width / 2, y: r.top, right: r.right })
  }

  const dispatch = (event: SendGestureEvent) => {
    const [next, verb] = stepSendGesture(stateRef.current, event, capsRef.current)
    stateRef.current = next
    setGesture(next)
    if (next.phase !== 'pressed') clearTimeout(timerRef.current)
    if (next.phase === 'idle') setAnchor(null)

    switch (verb) {
      case 'hold':
        haptics.tick()
        measure()
        break
      case 'arm':
        haptics.tick()
        break
      case 'cancel':
        haptics.cancel()
        break
      case 'send':
        cbRef.current.onSend()
        break
      case 'queue':
        cbRef.current.onQueue()
        break
      case 'interrupt':
        cbRef.current.onInterrupt()
        break
      case 'fork':
        cbRef.current.onFork()
        break
      case 'disarm':
      case null:
        break
    }
  }

  const activeHold =
    gesture.phase === 'held' ||
    gesture.phase === 'armed' ||
    gesture.phase === 'refused' ||
    gesture.phase === 'cancelled'

  useEffect(() => {
    if (!activeHold) return
    document.body.classList.add('voice-hold')
    const onCancel = () => {
      clearTimeout(timerRef.current)
      dispatch({ type: 'cancel' })
    }
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        onCancel()
      }
    }
    window.addEventListener('blur', onCancel)
    window.addEventListener('keydown', onKey)
    return () => {
      document.body.classList.remove('voice-hold')
      window.removeEventListener('blur', onCancel)
      window.removeEventListener('keydown', onKey)
    }
  }, [activeHold])

  useEffect(
    () => () => {
      clearTimeout(timerRef.current)
      clearTimeout(swallowTimerRef.current)
    },
    [],
  )

  const onPointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0) return
    if (!capsRef.current.canTap && !capsRef.current.canInterrupt && !capsRef.current.canFork) return
    swallowClickRef.current = false
    clearTimeout(swallowTimerRef.current)
    try {
      e.currentTarget.setPointerCapture(e.pointerId)
    } catch {
      // jsdom or detached targets may throw on setPointerCapture
    }
    clearTimeout(timerRef.current)
    if (supportsHoldGesture(capsRef.current)) {
      timerRef.current = window.setTimeout(() => dispatch({ type: 'timer' }), HOLD_MS)
    }
    dispatch({ type: 'down', x: e.clientX, y: e.clientY })
  }

  const onPointerMove = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (stateRef.current.phase === 'idle') return
    dispatch({ type: 'move', x: e.clientX, y: e.clientY })
  }

  const onPointerUp = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (stateRef.current.phase === 'idle') return
    clearTimeout(timerRef.current)
    swallowClickRef.current = true
    clearTimeout(swallowTimerRef.current)
    swallowTimerRef.current = window.setTimeout(() => {
      swallowClickRef.current = false
    }, 400)
    try {
      if (e.currentTarget.hasPointerCapture?.(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId)
      }
    } catch {}
    dispatch({ type: 'up', x: e.clientX, y: e.clientY })
  }

  const onPointerCancel = (e: ReactPointerEvent<HTMLButtonElement>) => {
    clearTimeout(timerRef.current)
    swallowClickRef.current = true
    clearTimeout(swallowTimerRef.current)
    swallowTimerRef.current = window.setTimeout(() => {
      swallowClickRef.current = false
    }, 400)
    try {
      if (e.currentTarget.hasPointerCapture?.(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId)
      }
    } catch {}
    dispatch({ type: 'cancel' })
  }

  const onClick = () => {
    if (swallowClickRef.current) {
      swallowClickRef.current = false
      clearTimeout(swallowTimerRef.current)
      return
    }
    if (!capsRef.current.canTap) return
    if (capsRef.current.running) cbRef.current.onQueue()
    else cbRef.current.onSend()
  }

  // Suppress touch long-press context menu while a pointer hold gesture is live;
  // right-click (button !== 0, phase === 'idle') and VoiceOver/keyboard still open Radix ContextMenu.
  const onContextMenuCapture = (e: SyntheticEvent) => {
    if (stateRef.current.phase !== 'idle') {
      e.preventDefault()
      e.stopPropagation()
    }
  }

  const isTouch = touch()
  const forkNote = !showForkOption
    ? null
    : streamRefusal !== null
      ? `New stream unavailable: ${streamRefusal}`
      : isTouch
        ? 'Hold and drag up for new stream'
        : `Hold and drag up or ${chords.fork} for new stream`

  const description = running
    ? [
        isTouch ? 'Tap to queue' : `Tap or ${chords.send} to queue`,
        isTouch ? 'Hold to interrupt' : `Hold or ${chords.interject} to interrupt`,
        forkNote,
      ]
        .filter(Boolean)
        .join(' · ')
    : [
        isTouch ? 'Tap to send' : `Send (${chords.send})`,
        canFork ? forkNote : null,
      ]
        .filter(Boolean)
        .join(' · ')

  const tooltipText = waiting ?? description

  const ariaLabel =
    gesture.phase === 'armed'
      ? 'Release for new stream'
      : gesture.phase === 'refused'
        ? "Can't start new stream — release to cancel"
        : gesture.phase === 'cancelled'
          ? 'Send cancelled'
          : gesture.phase === 'held'
            ? running
              ? 'Release to interrupt'
              : 'Release to send'
            : running
              ? filled
                ? 'Queue message'
                : 'Interrupt with queued messages'
              : 'Send'

  // When running with an empty box but queued steers, keep the button clickable/holdable (aria-disabled, not disabled).
  const hardDisabled = !running ? !canTap : !canTap && !canInterrupt
  const visuallyDimmed = !canTap && (!running || !canInterrupt)

  const buttonNode = (
    <span
      className="relative inline-flex shrink-0 rounded-full"
      onAnimationEnd={arrive ? (e) => e.animationName === 'send-arrive-bar' && onArrived?.() : undefined}
    >
      {arrive && (
        <span aria-hidden className="send-arrive-fill pointer-events-none absolute inset-0 rounded-full bg-danger">
          <span className="send-arrive-square bg-background" />
        </span>
      )}
      <Button
        ref={btnRef}
        data-send-gesture=""
        data-drag-row=""
        data-gesture-phase={gesture.phase}
        style={BUTTON_TOUCH_STYLE}
        {...noSidebarSwipe}
        className={cn(
          'relative size-9 shrink-0 rounded-full bg-transparent p-0 text-fg-primary select-none touch-none hover:bg-transparent hover:opacity-80 motion-safe:transition-transform motion-safe:duration-120 motion-safe:ease-out motion-reduce:transition-none',
          playing && 'disabled:opacity-100',
          visuallyDimmed && 'opacity-50',
          running && !filled && canInterrupt && 'opacity-65',
          gesture.phase === 'pressed' && 'motion-safe:scale-[1.08]',
          gesture.phase === 'held' && 'motion-safe:scale-[1.14] ring-2 ring-fg-primary/35',
          gesture.phase === 'armed' && 'motion-safe:scale-[1.18] ring-2 ring-fg-accent text-fg-accent',
          (gesture.phase === 'refused' || gesture.phase === 'cancelled') && 'opacity-60',
        )}
        aria-label={ariaLabel}
        aria-description={description}
        aria-disabled={hardDisabled || (!filled && running)}
        disabled={hardDisabled}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerCancel}
        onClick={onClick}
        onContextMenuCapture={onContextMenuCapture}
      >
        <SendMark pulse={sent} arrive={arrive} className="size-8" />
      </Button>
    </span>
  )

  const triggerNode = (
    <span
      data-send-waiting={waiting !== null ? '' : undefined}
      tabIndex={hardDisabled && waiting !== null ? 0 : undefined}
      aria-label={hardDisabled && waiting !== null ? waiting : undefined}
      className="inline-flex shrink-0 rounded-full outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
    >
      {buttonNode}
    </span>
  )

  return (
    <>
      <SendGestureAffordance
        state={gesture}
        running={running}
        canFork={canFork}
        forkRefusal={forkRefusal}
        showForkTarget={showForkTarget}
        anchor={anchor}
      />
      <ContextMenu.Root>
        <Tooltip open={activeHold ? false : tipShown} onOpenChange={setTipShown}>
          <ContextMenu.Trigger asChild>
            <TooltipTrigger asChild>{triggerNode}</TooltipTrigger>
          </ContextMenu.Trigger>
          <TooltipContent>{tooltipText}</TooltipContent>
        </Tooltip>
        <ContextMenu.Portal>
          <ContextMenu.Content className={MENU_CONTENT} data-send-context-menu="">
            {running ? (
              <>
                <ContextMenu.Item
                  className={MENU_ITEM}
                  disabled={!canTap}
                  onSelect={() => cbRef.current.onQueue()}
                >
                  <CornerDownLeft className="size-4 shrink-0 text-fg-secondary" aria-hidden="true" />
                  <span className="flex-1">Queue</span>
                  {!isTouch && <span className="ml-4 font-mono text-[11px] text-fg-tertiary">{chords.send}</span>}
                </ContextMenu.Item>
                <ContextMenu.Item
                  className={MENU_ITEM}
                  disabled={!canInterrupt}
                  onSelect={() => cbRef.current.onInterrupt()}
                >
                  <Zap className="size-4 shrink-0 text-fg-secondary" aria-hidden="true" />
                  <span className="flex-1">Interrupt and send</span>
                  {!isTouch && <span className="ml-4 font-mono text-[11px] text-fg-tertiary">{chords.interject}</span>}
                </ContextMenu.Item>
                {showForkOption && (
                  <ContextMenu.Item
                    className={MENU_ITEM}
                    disabled={!canFork}
                    onSelect={() => cbRef.current.onFork()}
                  >
                    <GitFork className="size-4 shrink-0 text-fg-accent" aria-hidden="true" />
                    <span className="flex flex-1 flex-col">
                      <span>Send as new stream</span>
                      {streamRefusal && (
                        <span className="text-[11px] text-fg-tertiary">{streamRefusal}</span>
                      )}
                    </span>
                    {!isTouch && <span className="ml-4 font-mono text-[11px] text-fg-tertiary">{chords.fork}</span>}
                  </ContextMenu.Item>
                )}
              </>
            ) : (
              <>
                <ContextMenu.Item
                  className={MENU_ITEM}
                  disabled={!canTap}
                  onSelect={() => cbRef.current.onSend()}
                >
                  <CornerDownLeft className="size-4 shrink-0 text-fg-secondary" aria-hidden="true" />
                  <span className="flex-1">Send</span>
                  {!isTouch && <span className="ml-4 font-mono text-[11px] text-fg-tertiary">{chords.send}</span>}
                </ContextMenu.Item>
                {showForkOption && (
                  <ContextMenu.Item
                    className={MENU_ITEM}
                    disabled={!canFork}
                    onSelect={() => cbRef.current.onFork()}
                  >
                    <GitFork className="size-4 shrink-0 text-fg-accent" aria-hidden="true" />
                    <span className="flex flex-1 flex-col">
                      <span>Send as new stream</span>
                      {streamRefusal && (
                        <span className="text-[11px] text-fg-tertiary">{streamRefusal}</span>
                      )}
                    </span>
                    {!isTouch && <span className="ml-4 font-mono text-[11px] text-fg-tertiary">{chords.fork}</span>}
                  </ContextMenu.Item>
                )}
              </>
            )}
          </ContextMenu.Content>
        </ContextMenu.Portal>
      </ContextMenu.Root>
    </>
  )
}

export { DRAG_UP_PX, HOLD_MS }
