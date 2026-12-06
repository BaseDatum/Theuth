// Shared floating bottom-right glass composer dock for canvas views (Whiteboard, Task Graph, Terminals, Notes).
// Owns the `--wb-dock` ResizeObserver measurement, floating ApprovalCard, floating ReplyBubble,
// SessionChip + live status pill strip, optional controlled collapse pill, and wraps the single `Composer` component.

import './glass.css'
import { ChevronDown, ChevronUp, MessageSquare } from 'lucide-react'
import { type ReactNode, type Ref, type RefObject, useCallback, useEffect, useLayoutEffect, useRef } from 'react'
import { ApprovalCard } from '@/components/chat/ApprovalCard'
import { ApprovalGroupCard } from '@/components/chat/ApprovalGroupCard'
import { BatchApprovalCard } from '@/components/chat/BatchApprovalCard'
import { Composer } from '@/components/chat/Composer'
import { useTileHost } from '@/components/tiles/host'
import type { AttachRef } from '@/lib/attach'
import { activePaneOf } from '@/lib/composer-focus'
import { usePanes } from '@/lib/panes'
import { cn } from '@/lib/utils'
import { useApprovalGroups } from '@/store/approval-groups'
import { useApprovals } from '@/store/approvals'
import { useSecretApprovalBatches } from '@/store/secret-batch'
import { statusLine, useSessionField } from '@/store/sessions'
import { ReplyBubble, type ReplyBubbleProps } from './ReplyBubble'
import { SessionChip, type SessionChipProps, shortName, useSessionTitle } from './SessionChip'

export type FloatingComposerCollapsible = {
  collapsed: boolean
  onCollapsedChange(collapsed: boolean): void
  /** Text on the collapsed pill (defaults to the bound session title or `'New session'`). */
  collapsedLabel?: string
  /** Optional `data-*` attribute name placed on the collapsed pill wrapper (e.g. `'data-terminal-composer-collapsed'`). */
  collapsedMarker?: string
  /** Optional class for a clearance spacer rendered while collapsed (e.g. below a terminal's xterm viewport). */
  clearanceClassName?: string
}

export type FloatingComposerDockProps = {
  /** Target session (`null` = New session). */
  session: string | null
  /** Isolated draft key prefix for `Composer` (e.g. `wb:<doc>:` or `tg:<project>:`). */
  draftScope: string
  /** Session picker configuration. */
  sessionChip: Omit<SessionChipProps, 'session' | 'busy'>
  /** Optional status text that overrides waiting/working (e.g. full-window notices). */
  statusOverride?: string | null
  /** Optional extra tray rendered between the session/status row and the Composer box. */
  tray?: ReactNode
  /** Optional leading button in the Composer toolbar (e.g. Whiteboard ToolsMenu). */
  lead?: ReactNode
  /** Allows submitting an empty text box when the host carries non-text payload (e.g. whiteboard marks). */
  carries?: boolean
  /** Custom idle textarea placeholder when `Composer` would otherwise show its bare `'…'` placeholder. */
  placeholder?: string
  /** Host delivery callback. */
  deliver(m: { text: string; files: string[]; clientId: string }): Promise<string>
  /** Called once delivery succeeds with the target session id. */
  onSent(session: string): void
  /** Floating reply bubble to show above the dock (pass `null` when anchored elsewhere or dismissed). */
  reply?: Omit<ReplyBubbleProps, 'floating' | 'beside'> | null
  /** Shift floating overlays left of a raised right-edge control cluster. */
  beside?: boolean
  /** Hide floating overlays (ReplyBubble and ApprovalCard), e.g. in presentation mode. */
  hideOverlays?: boolean
  /** Positioning container on which `--wb-dock` is updated (defaults to the dock's parent element). */
  containerRef?: RefObject<HTMLElement | null>
  /** Ref forwarded to the dock wrapper element. */
  dockRef?: Ref<HTMLDivElement>
  /** Optional DOM marker attribute for callers/tests. */
  marker?: 'whiteboard' | 'task-graph' | 'terminal' | 'note'
  /** Bind `⌘↵` / `Ctrl+↵` (when no input or dialog is focused) to focus the composer textarea. */
  focusShortcut?: boolean
  /** Optional extra controls rendered beside `SessionChip` on the top strip row (e.g. harness picker). */
  stripExtra?: ReactNode
  /** Optional control rendered at the right end of the top strip row (e.g. collapse button). */
  stripEnd?: ReactNode
  /** Forwarded to `Composer`: when `false`, never claim focus on mount/send (e.g. over a terminal). */
  autoFocus?: boolean
  /** Forwarded to `Composer`: explicit target engine for draft model listing (`session === null`). */
  targetEngine?: string | null
  /** Forwarded to `Composer`: document pinned onto every sent message (e.g. a note or charter). */
  pinned?: AttachRef
  /** Optional class merged onto the dock / collapsed pill positioning wrapper (e.g. a bottom offset above a footer). */
  dockClassName?: string
  /**
   * Lay the expanded dock out in its parent's flex column (full width, its own height, after the content it serves)
   * instead of floating bottom-right over it: the content shrinks by the dock's height and nothing is covered. The
   * parent must be a flex column. The collapsed pill still floats (with its `clearanceClassName` spacer).
   */
  inFlow?: boolean
  /** Controlled collapse/expand toggle: renders a compact glass pill when collapsed and appends a collapse chevron when expanded. */
  collapsible?: FloatingComposerCollapsible
}

function assignRef<T>(ref: Ref<T> | undefined, value: T | null) {
  if (!ref) return
  if (typeof ref === 'function') ref(value)
  else (ref as { current: T | null }).current = value
}

export function FloatingComposerDock({
  session,
  draftScope,
  sessionChip,
  statusOverride,
  tray,
  lead,
  carries = false,
  placeholder,
  deliver,
  onSent,
  reply,
  beside = false,
  hideOverlays = false,
  containerRef,
  dockRef,
  marker,
  focusShortcut = false,
  stripExtra,
  stripEnd,
  autoFocus = true,
  targetEngine,
  pinned,
  dockClassName,
  inFlow = false,
  collapsible,
}: FloatingComposerDockProps) {
  const tileHost = useTileHost()
  const internalDock = useRef<HTMLDivElement | null>(null)
  const setDockRef = useCallback(
    (el: HTMLDivElement | null) => {
      internalDock.current = el
      assignRef(dockRef, el)
    },
    [dockRef],
  )

  const isCollapsed = Boolean(collapsible?.collapsed)
  const fallbackTitle = useSessionTitle(session, sessionChip.bound)
  const running = (useSessionField(session ?? '', 'running') ?? false) as boolean
  const activity = useSessionField(session ?? '', 'activity')
  const statusText = useSessionField(session ?? '', 'statusText')
  const children = useSessionField(session ?? '', 'children')
  const { batches, now: batchNow, sealBatch, settings: secretUx } = useSecretApprovalBatches(session ?? undefined, children)
  const { groups, now: groupNow, settings: approvalUx } = useApprovalGroups(session ?? undefined, children)
  const waitingBatch = session ? batches[0] : undefined
  const waitingGroup = session ? groups[0] : undefined
  const waiting = useApprovals((s) => (session ? s.pending.find((p) => p.session === session) : undefined))
  const working = running
    ? (statusLine(activity ?? 'thinking', statusText) ??
      (activity === 'tool' ? 'working…' : activity === 'idle' || !activity ? 'thinking…' : `${activity}…`))
    : null
  const status =
    statusOverride ??
    (waitingBatch
      ? `waiting for you: ${waitingBatch.approvals.length} secret reads`
      : waitingGroup
        ? `waiting for you: ${waitingGroup.members.filter((m) => m.outcome === 'pending').length} ${waitingGroup.tool} calls`
        : waiting
          ? `waiting for you: ${waiting.tool}`
          : working)

  // Measure the dock's top edge from its host container's bottom so floating overlays (ReplyBubble,
  // ApprovalCard, and Whiteboard Cluster) always sit cleanly above the dock as it grows.
  useLayoutEffect(() => {
    if (isCollapsed) return
    const d = internalDock.current
    const host = containerRef?.current ?? (d?.offsetParent as HTMLElement | null) ?? d?.parentElement ?? null
    if (!host || !d || typeof ResizeObserver === 'undefined') return
    const measure = () => host.style.setProperty('--wb-dock', `${Math.round(host.getBoundingClientRect().bottom - d.getBoundingClientRect().top + 12)}px`)
    const ro = new ResizeObserver(measure)
    ro.observe(host)
    ro.observe(d)
    measure()
    return () => ro.disconnect()
  }, [containerRef, isCollapsed])

  // Apply an optional idle placeholder to Composer's textarea without duplicating Composer.tsx.
  useLayoutEffect(() => {
    if (isCollapsed || !placeholder) return
    const ta = internalDock.current?.querySelector('textarea')
    if (!ta) return
    if (!running && (ta.placeholder === '…' || ta.dataset.floatingPlaceholder === 'true')) {
      ta.placeholder = placeholder
      ta.dataset.floatingPlaceholder = 'true'
    }
  }, [placeholder, running, session, isCollapsed])

  // Optional ⌘↵ / Ctrl+↵ shortcut to focus the composer textarea when no input or dialog is active.
  useEffect(() => {
    if (!focusShortcut) return
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.key !== 'Enter') return
      if (tileHost !== null && activePaneOf(usePanes.getState()) !== tileHost) return
      const t = e.target as HTMLElement | null
      if (t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.closest('[role="dialog"]'))) return
      const ta = internalDock.current?.querySelector('textarea')
      if (!ta) return
      e.preventDefault()
      ta.focus()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [focusShortcut, tileHost])

  if (isCollapsed && collapsible) {
    const collapsedAttr = collapsible.collapsedMarker
      ? { [collapsible.collapsedMarker.startsWith('data-') ? collapsible.collapsedMarker : `data-${collapsible.collapsedMarker}-composer-collapsed`]: '' }
      : marker
        ? { [`data-${marker}-composer-collapsed`]: '' }
        : {}
    const clearanceAttr = marker ? { [`data-${marker}-composer-clearance`]: '' } : {}
    const resolvedTitle = sessionChip.title !== undefined ? sessionChip.title : fallbackTitle
    const pillLabel = collapsible.collapsedLabel ?? (session ? shortName(resolvedTitle, 20) : 'New session')
    return (
      <>
        {collapsible.clearanceClassName && (
          <div {...clearanceAttr} aria-hidden className={collapsible.clearanceClassName} />
        )}
        <div
          {...collapsedAttr}
          className={cn(
            'absolute right-[calc(12px+var(--safe-right,0px))] bottom-[calc(12px+var(--safe-bottom,0px))] z-30',
            dockClassName,
          )}
          onPointerDown={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            aria-label="Expand composer"
            onClick={() => collapsible.onCollapsedChange(false)}
            className="wb-glass wb-press flex h-8 items-center gap-1.5 rounded-full px-3 text-[12px] font-semibold"
          >
            <MessageSquare className="size-3.5 shrink-0" aria-hidden />
            <span className="max-w-[10rem] truncate">{pillLabel}</span>
            <ChevronUp className="size-3.5 shrink-0 opacity-60" aria-hidden />
          </button>
        </div>
      </>
    )
  }

  const collapseButton = collapsible ? (
    <button
      type="button"
      aria-label="Collapse composer"
      title="Collapse composer"
      onClick={() => collapsible.onCollapsedChange(true)}
      className={cn(
        'wb-glass wb-press flex size-8 shrink-0 items-center justify-center rounded-full',
        !stripEnd && 'ml-auto',
      )}
    >
      <ChevronDown className="size-4" aria-hidden />
    </button>
  ) : null

  const strip = (
    <div className="mb-1.5 flex flex-col gap-1.5">
      <div className="flex min-w-0 items-center gap-1.5">
        <SessionChip {...sessionChip} session={session} busy={running} />
        {stripExtra}
        {status && (
          <p className="wb-glass min-w-0 flex-1 truncate rounded-full px-2.5 py-1.5 text-[12px]" aria-live="polite" title={status}>
            {status}
          </p>
        )}
        {stripEnd}
        {collapseButton}
      </div>
      {tray}
    </div>
  )

  return (
    <>
      {reply && !hideOverlays && <ReplyBubble {...reply} floating beside={beside} />}
      {(waitingBatch || waitingGroup || waiting) && !hideOverlays && (
        <div
          className={`wb-rise absolute z-20 bottom-[var(--wb-dock,calc(80px+var(--safe-bottom,0px)))] ${waitingBatch || waitingGroup ? 'max-h-[65vh] w-[min(560px,calc(100vw-48px))] overflow-y-auto' : 'w-[min(360px,calc(100vw-48px))]'} rounded-xl shadow-lg [&>*]:my-0 ${beside ? 'right-[calc(94px+var(--safe-right,0px))]' : 'right-[calc(24px+var(--safe-right,0px))]'}`}
          onPointerDown={(e) => e.stopPropagation()}
        >
          {waitingBatch ? (
            <BatchApprovalCard
              batch={waitingBatch}
              now={batchNow}
              agents={children}
              allowSessionRemember={secretUx.allow_session_remember}
              onSeal={sealBatch}
            />
          ) : waitingGroup ? (
            <ApprovalGroupCard
              group={waitingGroup}
              now={groupNow}
              agents={children}
              collapseAfter={approvalUx.collapse_after}
            />
          ) : (
            waiting && <ApprovalCard approval={waiting} />
          )}
        </div>
      )}
      <div
        ref={setDockRef}
        role="group"
        aria-label="Composer"
        data-whiteboard-composer={marker === 'whiteboard' ? '' : undefined}
        data-task-graph-composer={marker === 'task-graph' ? '' : undefined}
        data-terminal-composer={marker === 'terminal' ? '' : undefined}
        data-note-composer={marker === 'note' ? '' : undefined}
        className={cn(inFlow ? 'relative z-30 w-full min-w-0 shrink-0' : 'wb-dock absolute z-30', '[&_[data-composer]]:shadow-lg', dockClassName)}
        onPointerDown={(e) => e.stopPropagation()}
      >
        <Composer
          key={session ?? 'new'}
          session={session}
          draftScope={draftScope}
          pinned={pinned}
          compact
          ownModel
          autoFocus={autoFocus}
          targetEngine={targetEngine}
          lead={lead}
          strip={strip}
          carries={carries}
          deliver={deliver}
          onSent={onSent}
        />
      </div>
    </>
  )
}
