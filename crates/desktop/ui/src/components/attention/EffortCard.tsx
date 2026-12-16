// Design 248 §4.2: EffortCard, RequestRow, StackedApprovalRow, CompactRow (Lane 2), and DigestCard (Lane 3).
// Replaces the old flat Card / StackCard frame (Design 248 §7). Theme tokens only — zero hex literals.
import { useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Check, ChevronDown, Clock, ExternalLink, EyeOff, Forward, Link2, Minus, MoreHorizontal } from 'lucide-react'
import { type MouseEvent, type ReactNode, memo, useState } from 'react'
import { DoubleChip } from '@/components/chat/DoubleChip'
import { SecretRequestCard, eventFields } from '@/components/chat/SecretRequestCard'
import { AccessRequestInboxItem } from '@/components/environments/AccessRequestCard'
import { snoozeUntil } from '@/components/hud/model'
import { ATTENTION_KEY, SECRET_REQUESTS_KEY, useSecretRequestRows } from '@/components/hud/queries'
import { useSandboxes } from '@/components/settings/sandbox-queries'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { attentionDeepLink } from '@/lib/deep-links'
import { copyDeepLink } from '@/lib/open-deep-link'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { useSecretRequests } from '@/store/approvals'
import { KindActions, SnoozeMenu } from './actions'
import { effortBgClass, effortColorVar, effortGlyph } from './effort-style'
import { ItemError } from './ItemError'
import { chipLabel, dismissHint, dismissLabel, doubleIds } from './labels'
import {
  type DigestSummary,
  type EffortGroup,
  type Entry,
  askLineOf,
  askerOf,
  deadlineText,
  effortOf,
  entrySelection,
  formatWaitCompact,
  formatWaitSpan,
  laneOf,
  outcomesOf,
  stackRisk,
  urlHost,
  waitSinceMs,
  waitingBehindOf,
} from './model'
import { setItemError, useAttentionBulk, useAttentionPending, useBulkPending, useInboxActions, useReply } from './queries'
import { Reply } from './Reply'
import { useCardSwipe } from './swipe'

const OWN_CLICK = 'a,button,input,textarea,select,form,label,[role="menu"],[role="menuitem"]'

export type SelectHandler = (mode: 'toggle' | 'range', key: string) => void

/** Inline secret input card for `secret` items (reused in RequestRow & PeekPane). */
export function SecretInline({ item }: { item: AttentionItem }) {
  const qc = useQueryClient()
  const sandboxes = useSandboxes()
  const id = item.id.replace(/^secret:/, '')
  const rows = useSecretRequestRows()
  const row = rows.data?.find((r) => r.id === id)
  const local = useSecretRequests((s) => s.pending.find((p) => p.id === id))
  const origin = row ? (sandboxes.data?.find((s) => s.engine === row.engine)?.name ?? item.detail) : item.detail
  const one = row?.fields.length === 1 ? row.fields[0] : undefined
  const failed = (e: string) => setItemError([item.id], e)
  const answered = () => {
    setItemError([item.id], null)
    void qc.invalidateQueries({ queryKey: SECRET_REQUESTS_KEY })
    void qc.invalidateQueries({ queryKey: ATTENTION_KEY })
  }
  if (row) {
    return (
      <SecretRequestCard
        id={row.id}
        title={row.title}
        note={one && one.label !== one.name ? one.label : undefined}
        fields={row.fields}
        expires={row.expires}
        origin={origin}
        destination={row.destination}
        onAnswered={answered}
        onError={failed}
      />
    )
  }
  if (local) {
    return (
      <SecretRequestCard
        id={local.id}
        title={local.title}
        note={local.title ? undefined : local.note}
        fields={eventFields(local)}
        expires={local.expires}
        origin={origin}
        destination={local.destination}
        onAnswered={answered}
        onError={failed}
      />
    )
  }
  return <p className="text-xs text-fg-tertiary">{rows.isPending ? 'Loading the request…' : `Answer it in the session${item.detail ? ` on ${item.detail}` : ''}.`}</p>
}

/** Small keyboard hint inside desktop action buttons (`A`, `D`, `R`, `1`, `2`). */
function Kbd({ children, inverted = false }: { children: string; inverted?: boolean }) {
  return (
    <kbd
      className={cn(
        'ml-0.5 hidden rounded border border-b-2 px-1 font-mono text-[10px] leading-[15px] font-medium md:inline-block',
        inverted ? 'border-primary-foreground/35 text-primary-foreground/90' : 'border-border-subtle text-fg-tertiary',
      )}
    >
      {children}
    </kbd>
  )
}

/** Risk / nature tag after the ask line (Destructive, Public, Secret · screen only). */
function RiskTag({ item }: { item: AttentionItem }) {
  if (item.risk === 'destructive') {
    return (
      <span className="ml-1.5 inline-flex h-[18px] items-center rounded-[5px] bg-danger-bg px-1.5 text-[10px] font-semibold tracking-wide text-danger uppercase">
        Destructive
      </span>
    )
  }
  if (item.kind === 'approval' && item.detail && /\b(git\s+push|publish|deploy|send)\b/i.test(item.detail)) {
    return (
      <span className="ml-1.5 inline-flex h-[18px] items-center rounded-[5px] bg-warning-bg px-1.5 text-[10px] font-semibold tracking-wide text-warning uppercase">
        Public
      </span>
    )
  }
  if (item.kind === 'secret') {
    return (
      <span className="ml-1.5 inline-flex h-[18px] items-center rounded-[5px] bg-layer-2 px-1.5 text-[10px] font-semibold tracking-wide text-fg-secondary uppercase">
        Secret · screen only
      </span>
    )
  }
  if (item.kind === 'handoff') {
    return (
      <span className="ml-1.5 inline-flex h-[18px] items-center rounded-[5px] bg-warning-bg px-1.5 text-[10px] font-semibold tracking-wide text-warning uppercase">
        Screen only
      </span>
    )
  }
  return null
}

/** Inline Send back… reply box for any session-backed request (Design 248 §4.3 `R`). */
function SendBackInline({ item, onClose }: { item: AttentionItem; onClose: () => void }) {
  const reply = useReply()
  const [text, setText] = useState('')
  if (!item.session) return null
  const session = item.session
  const submit = () => {
    const trimmed = text.trim()
    if (!trimmed) return
    void reply.send(session, trimmed).then(
      () => {
        setText('')
        onClose()
      },
      () => undefined,
    )
  }
  return (
    <form
      className="mt-2 flex min-w-0 items-center gap-1.5"
      onSubmit={(e) => {
        e.preventDefault()
        submit()
      }}
    >
      <Input
        autoFocus
        value={text}
        onChange={(e) => setText(e.target.value)}
        placeholder="Tell the agent what to do instead…"
        aria-label="Send back to agent"
        className="h-8 min-w-0 flex-1 text-base md:h-7 md:text-xs"
      />
      <Button size="xs" type="submit" disabled={reply.pending || !text.trim()}>
        Send
      </Button>
      <Button size="xs" type="button" variant="ghost" onClick={onClose}>
        Cancel
      </Button>
    </form>
  )
}

/** Overflow menu (`⋯`): Open in peek, Open session, Copy link, Leave to agent / Dismiss. */
function OverflowMenu({
  item,
  ids = [item.id],
  onOpen,
  onSendBack,
  mobile = false,
}: {
  item: AttentionItem
  ids?: readonly string[]
  onOpen?: () => void
  onSendBack?: () => void
  mobile?: boolean
}) {
  const bulk = useAttentionBulk()
  const leaves = useQuerySupport(['attention_dismiss_many'])
  const label = dismissLabel(item, leaves)
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          type="button"
          size={mobile ? 'default' : 'xs'}
          variant={mobile ? 'outline' : 'ghost'}
          aria-label="More actions"
          title="More actions"
          className={cn(
            mobile ? 'h-10 w-11 rounded-[10px] px-0 pointer-coarse:h-11' : 'h-7 px-2 text-fg-tertiary hover:text-foreground',
          )}
        >
          <MoreHorizontal className="size-4" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {onOpen && (
          <DropdownMenuItem onSelect={onOpen}>
            Open details
          </DropdownMenuItem>
        )}
        {mobile && onSendBack && item.session && (
          <DropdownMenuItem onSelect={onSendBack}>
            Send back…
          </DropdownMenuItem>
        )}
        {mobile && (
          <DropdownMenuItem onSelect={() => void bulk.snooze(ids, snoozeUntil('hour'))}>
            <Clock className="size-3.5" />
            Later (1 hour)
          </DropdownMenuItem>
        )}
        {mobile && (
          <DropdownMenuItem onSelect={() => void bulk.snooze(ids, snoozeUntil('tomorrow'))}>
            <Clock className="size-3.5" />
            Later (tomorrow 09:00)
          </DropdownMenuItem>
        )}
        {item.session && (
          <DropdownMenuItem asChild>
            <Link to="/c/$session" params={{ session: item.session }}>
              <ExternalLink className="size-3.5" />
              Open session
            </Link>
          </DropdownMenuItem>
        )}
        <DropdownMenuItem onSelect={() => void copyDeepLink(attentionDeepLink(item.id), 'attention link')}>
          <Link2 className="size-3.5" />
          Copy link
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem
          title={dismissHint(item, leaves)}
          onSelect={() => void bulk.dismiss(ids)}
        >
          {label === 'Dismiss' ? <EyeOff className="size-3.5" /> : <Forward className="size-3.5" />}
          {label}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

export type RequestRowProps = {
  item: AttentionItem
  now: number
  entryKey?: string
  active?: boolean
  focused?: boolean
  selected?: boolean | 'some'
  selecting?: boolean
  mobile?: boolean
  /** Start with inline secret form open (tests / deep links). */
  openSecret?: boolean
  /** Start with Send back reply input open (keyboard `R`). */
  replyOpen?: boolean
  onReplyOpenChange?: (open: boolean) => void
  onSelect?: SelectHandler
  onOpen?: (key: string) => void
}

/**
 * Design 248 §4.2: One request row inside an effort card.
 * Opens with the ASKER (effort dot · bold role · harness · italic status · todo),
 * then the plain-language ask line + risk tag, outcomes (`Allow → …` / `Deny → …`),
 * assist row (double + deadline), inline actions, and `waiting behind it:`.
 */
export const RequestRow = memo(function RequestRow({
  item,
  now,
  entryKey = item.id,
  active = false,
  focused = false,
  selected = false,
  selecting = false,
  mobile = false,
  openSecret = false,
  replyOpen: controlledReply,
  onReplyOpenChange,
  onSelect,
  onOpen,
}: RequestRowProps) {
  const effort = effortOf(item)
  const asker = askerOf(item)
  const askLine = askLineOf(item)
  const outcomes = outcomesOf(item)
  const waitingBehind = waitingBehindOf(item)
  const deadline = deadlineText(item, now)
  const pending = useAttentionPending(item.id)
  const act = useInboxActions()
  const bulk = useAttentionBulk()
  const bulkPending = useBulkPending()
  const busy = bulkPending || Object.values(act).some((a) => a.isPending)
  const [secretOpen, setSecretOpen] = useState(openSecret)
  const [localReply, setLocalReply] = useState(false)
  const replyOpen = controlledReply ?? localReply
  const setReplyOpen = (next: boolean) => {
    setLocalReply(next)
    onReplyOpenChange?.(next)
  }
  const swipe = useCardSwipe(item, mobile)

  if (pending) {
    return (
      <div data-entry-key={entryKey} className="border-b border-border-subtle px-4 py-3 last:border-b-0">
        <div className="inbox-dismiss-line" role="status" aria-label="Updating" />
      </div>
    )
  }

  const click = (e: MouseEvent<HTMLDivElement>) => {
    if ((e.target as Element).closest(OWN_CLICK)) return
    if (e.shiftKey) onSelect?.('range', entryKey)
    else if (e.metaKey || e.ctrlKey) onSelect?.('toggle', entryKey)
    else onOpen?.(entryKey)
  }

  const singleAsk = item.kind === 'ask' && item.ask && item.ask.questions.length === 1 && (item.ask.questions[0]?.options.length ?? 0) > 0
  const showDetailCode =
    item.kind === 'approval' &&
    typeof item.detail === 'string' &&
    item.detail.trim() !== '' &&
    !askLine.includes(item.detail.trim()) &&
    !item.detail.trim().split(/\s+/).some((tok) => tok.length >= 4 && askLine.includes(tok))
  const showSubDetail =
    item.kind !== 'approval' &&
    item.kind !== 'double' &&
    item.kind !== 'secret' &&
    typeof item.detail === 'string' &&
    item.detail.trim() !== '' &&
    item.detail.trim() !== askLine &&
    !singleAsk

  const kbd = active || focused
  const primaryActions = (): ReactNode => {
    if (item.id.startsWith('env_access:')) {
      return (
        <div className="w-full">
          <AccessRequestInboxItem item={item} />
        </div>
      )
    }
    if (item.kind === 'approval' && item.approval) {
      const approvalId = item.approval
      return (
        <>
          <Button
            size={mobile ? 'default' : 'xs'}
            className={cn(mobile ? 'h-10 min-w-0 rounded-[10px] text-sm pointer-coarse:h-11' : 'rounded-[7px]')}
            disabled={busy}
            onClick={() => void act.approve.mutateAsync({ id: approvalId, allow: true }).catch(() => undefined)}
          >
            Allow{kbd && !mobile && <Kbd inverted>A</Kbd>}
          </Button>
          <Button
            size={mobile ? 'default' : 'xs'}
            variant="outline"
            className={cn(mobile ? 'h-10 min-w-0 rounded-[10px] text-sm pointer-coarse:h-11' : 'rounded-[7px]')}
            disabled={busy}
            onClick={() => void act.approve.mutateAsync({ id: approvalId, allow: false }).catch(() => undefined)}
          >
            Deny{kbd && !mobile && <Kbd>D</Kbd>}
          </Button>
        </>
      )
    }
    if (singleAsk && item.ask) {
      const ask = item.ask
      const q = ask.questions[0]!
      const opts = mobile ? q.options.slice(0, 2) : q.options
      return (
        <>
          {opts.map((opt, index) => {
            const isRec = (q.recommended ?? 0) === index
            return (
              <Button
                key={opt.label}
                size={mobile ? 'default' : 'xs'}
                variant={isRec ? 'default' : 'outline'}
                className={cn(mobile ? 'h-10 min-w-0 truncate rounded-[10px] px-2 text-[13px] pointer-coarse:h-11' : 'rounded-[7px]')}
                disabled={busy}
                title={opt.description ?? undefined}
                onClick={() => void act.ask.mutateAsync({ id: ask.id, answers: [{ kind: 'choice', index }] }).catch(() => undefined)}
              >
                <span className="truncate">{opt.label}</span>
                {kbd && !mobile && index < 4 && <Kbd inverted={isRec}>{String(index + 1)}</Kbd>}
              </Button>
            )
          })}
        </>
      )
    }
    if (item.kind === 'secret') {
      return (
        <>
          <Button
            size={mobile ? 'default' : 'xs'}
            variant={secretOpen ? 'secondary' : 'default'}
            aria-expanded={secretOpen}
            className={cn(mobile ? 'h-10 min-w-0 rounded-[10px] text-sm pointer-coarse:h-11' : 'rounded-[7px]')}
            onClick={() => setSecretOpen((x) => !x)}
          >
            Enter secret…
          </Button>
          <Button
            size={mobile ? 'default' : 'xs'}
            variant="outline"
            className={cn(mobile ? 'h-10 min-w-0 rounded-[10px] text-sm pointer-coarse:h-11' : 'rounded-[7px]')}
            disabled={busy}
            onClick={() => void bulk.dismiss([item.id])}
          >
            Decline
          </Button>
        </>
      )
    }
    if (item.kind === 'finished') {
      return <Reply item={item} />
    }
    if (item.kind === 'decision' || item.kind === 'review' || item.kind === 'show' || item.kind === 'web_view' || item.kind === 'plugin') {
      return (
        <>
          <Button
            size={mobile ? 'default' : 'xs'}
            variant="default"
            className={cn(mobile && 'h-10 rounded-[10px] text-sm pointer-coarse:h-11')}
            onClick={() => onOpen?.(entryKey)}
          >
            Open
          </Button>
          {item.kind === 'review' && item.task && (
            <Button
              size={mobile ? 'default' : 'xs'}
              variant="outline"
              className={cn(mobile && 'h-10 rounded-[10px] text-sm pointer-coarse:h-11')}
              disabled={busy}
              onClick={() => void act.move.mutateAsync({ id: item.task as string, state: 'done' }).catch(() => undefined)}
            >
              Move done
            </Button>
          )}
        </>
      )
    }
    return <KindActions item={item} size="xs" />
  }

  const isCustomActions =
    item.id.startsWith('env_access:') ||
    (item.kind !== 'approval' &&
      !singleAsk &&
      item.kind !== 'secret' &&
      item.kind !== 'finished' &&
      item.kind !== 'decision' &&
      item.kind !== 'review' &&
      item.kind !== 'show' &&
      item.kind !== 'web_view' &&
      item.kind !== 'plugin')

  const isTroubled = item.stop?.outcome === 'failed' || item.stop?.outcome === 'timed_out'

  return (
    <div
      data-entry-key={entryKey}
      data-focused={focused || undefined}
      aria-current={active || undefined}
      className="group relative border-b border-border-subtle last:border-b-0"
    >
      {swipe.dx !== 0 && (
        <div
          aria-hidden
          className={cn(
            'absolute inset-0 flex items-center px-4 text-xs font-semibold',
            swipe.dx > 0 ? 'justify-start bg-success-bg text-success' : 'justify-end bg-warning-bg text-warning',
          )}
        >
          {swipe.dx > 0 ? 'Allow / Done' : 'Later (1 h)'}
        </div>
      )}
      <div
        onClick={click}
        {...swipe.handlers}
        style={{
          transform: swipe.dx !== 0 ? `translateX(${swipe.dx}px)` : undefined,
          transition: swipe.dx === 0 ? 'transform 150ms ease-out' : undefined,
          touchAction: 'pan-y',
        }}
        className={cn(
          'relative bg-card px-3.5 py-3 transition-colors md:px-4',
          active && 'bg-accent shadow-[inset_2px_0_0_var(--primary)]',
          !active && focused && 'bg-layer-1 shadow-[inset_2px_0_0_var(--fg-accent)]',
          !active && !focused && 'hover:bg-layer-1/70',
          selected && 'bg-fg-accent/10',
        )}
      >
        {/* Row 1: ASKER FIRST (effort dot · bold role · harness · live status · todo progress) */}
        <div className="flex flex-wrap items-center gap-x-1.5 gap-y-1">
          {onSelect && !mobile && (
            <button
              type="button"
              role="checkbox"
              aria-checked={selected === 'some' ? 'mixed' : selected}
              aria-label={`Select ${asker.role}: ${askLine}`}
              onClick={(e) => onSelect(e.shiftKey ? 'range' : 'toggle', entryKey)}
              className={cn(
                'mr-0.5 flex size-4 shrink-0 items-center justify-center rounded-[4px] border transition-opacity',
                selected ? 'border-primary bg-primary text-primary-foreground' : 'border-border-strong bg-background',
                !selected && !selecting && 'opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100',
              )}
            >
              {selected === true && <Check className="size-3" />}
              {selected === 'some' && <Minus className="size-3" />}
            </button>
          )}
          <span aria-hidden className={cn('size-2 shrink-0 rounded-full', effortBgClass(effort.hue))} />
          <span className="text-[13px] font-semibold text-foreground">{asker.role}</span>
          {asker.harness && (
            <span className="rounded border border-border-subtle px-1 font-mono text-[10.5px] font-medium text-fg-tertiary">
              {asker.harness}
            </span>
          )}
          {!mobile && asker.status && (
            <span className="min-w-0 truncate text-xs italic text-fg-tertiary">“{asker.status}”</span>
          )}
          {asker.todo && asker.todo.length >= 2 && (
            <span className="rounded bg-layer-2 px-1.5 text-[11px] font-semibold tabular-nums text-fg-secondary">
              {asker.todo[0]}/{asker.todo[1]}
            </span>
          )}
          {item.task_key && (
            <span data-slot="task-key" className="rounded bg-layer-2 px-1.5 font-mono text-[10.5px] font-medium text-fg-secondary">
              {item.task_key}
            </span>
          )}
          {(item.kind === 'budget' || item.kind === 'finished') && (
            <span
              className={cn(
                'rounded-full px-1.5 py-px text-[10px] font-medium tracking-wide uppercase',
                isTroubled ? 'bg-danger-bg text-danger' : 'bg-layer-2 text-fg-secondary',
              )}
            >
              {chipLabel(item)}
            </span>
          )}
          <span className="ml-auto shrink-0 text-[11px] tabular-nums text-fg-tertiary">
            {formatWaitCompact(Math.max(0, now - waitSinceMs(item)))}
          </span>
        </div>

        {/* Mobile: status line wraps cleanly under asker row */}
        {mobile && asker.status && (
          <p className="mt-0.5 text-xs italic text-fg-tertiary">“{asker.status}”</p>
        )}

        {/* Row 2: THE ASK (plain language + risk tag) */}
        <p className={cn('mt-1.5 leading-snug font-medium text-foreground', mobile ? 'text-[14.5px]' : 'text-[14px]')}>
          {askLine}
          <RiskTag item={item} />
        </p>

        {/* Optional command snippet for approvals or sub-detail */}
        {showDetailCode && (
          <p className="mt-1 truncate rounded bg-layer-2 px-1.5 py-0.5 font-mono text-xs text-fg-secondary">
            {item.detail}
          </p>
        )}
        {showSubDetail && (
          <p className={cn('mt-1 line-clamp-2 text-xs', isTroubled ? 'text-danger' : 'text-fg-secondary')}>
            {item.kind === 'web_view' ? urlHost(item.detail!) : item.detail}
          </p>
        )}

        {/* Row 3: OUTCOMES (`Allow → …`, `Deny → …`) */}
        {outcomes.length > 0 && !mobile && (
          <div className="mt-1.5 mb-2 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs text-fg-tertiary">
            {outcomes.map((o) => (
              <div key={o.action} className="contents">
                <span className="font-semibold text-foreground">{o.label} →</span>
                <span>{o.consequence}</span>
              </div>
            ))}
          </div>
        )}

        {/* Row 4: ASSIST (double guess + deadline warning chip) */}
        {(doubleIds(item).some(Boolean) || deadline) && (
          <div className="mt-1.5 mb-2 flex flex-wrap items-center gap-2 text-[11.5px]">
            <DoubleChip ids={doubleIds(item)} />
            {deadline && (
              <span className="inline-flex h-[18px] items-center rounded-[5px] bg-warning-bg px-1.5 text-[10px] font-semibold tracking-wide text-warning uppercase tabular-nums">
                {deadline}
              </span>
            )}
          </div>
        )}

        {/* Row 5: ACTIONS */}
        {mobile && !isCustomActions ? (
          <div className="mt-2.5 grid min-w-0 grid-cols-[minmax(0,1fr)_minmax(0,1fr)_44px] items-center gap-2">
            {primaryActions()}
            <OverflowMenu item={item} onOpen={() => onOpen?.(entryKey)} onSendBack={() => setReplyOpen(true)} mobile />
          </div>
        ) : (
          <div className="mt-2 flex flex-wrap items-center gap-1.5">
            {primaryActions()}
            {!isCustomActions && item.session && item.kind !== 'finished' && (
              <Button
                type="button"
                size="xs"
                variant="outline"
                className="rounded-[7px]"
                disabled={busy}
                onClick={() => setReplyOpen(!replyOpen)}
              >
                {item.kind === 'ask' ? 'Reply…' : 'Send back…'}
                {kbd && item.kind === 'approval' && <Kbd>R</Kbd>}
              </Button>
            )}
            {!isCustomActions && (
              <SnoozeMenu size="xs" label="Later" disabled={busy} onPick={(until) => void bulk.snooze([item.id], until)} />
            )}
            {!isCustomActions && (
              <OverflowMenu item={item} onOpen={() => onOpen?.(entryKey)} />
            )}
          </div>
        )}

        {/* Inline secret entry */}
        {item.kind === 'secret' && secretOpen && (
          <div className="mt-2.5">
            <SecretInline item={item} />
          </div>
        )}

        {/* Inline send-back reply */}
        {replyOpen && <SendBackInline item={item} onClose={() => setReplyOpen(false)} />}

        {/* Inline action error */}
        <ItemError ids={[item.id]} className="mt-1.5" />

        {/* Row 6: WAITING BEHIND IT (agents idle behind this request) */}
        {waitingBehind.length > 0 && (
          <div className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1 text-[11.5px] text-fg-tertiary">
            <span
              aria-hidden
              className="ml-1 -mt-1.5 inline-block size-2.5 shrink-0 rounded-bl-[4px] border-b-[1.5px] border-l-[1.5px] border-border-strong"
            />
            <span>{mobile ? 'waiting:' : 'waiting behind it:'}</span>
            {waitingBehind.map((w) => (
              <span key={w.session} className="inline-flex items-center gap-1.5">
                <span aria-hidden className={cn('size-2 shrink-0 rounded-full', effortBgClass(effort.hue))} />
                <strong className="font-semibold text-foreground">{w.role}</strong>
                {!mobile && w.status && <span className="italic">“{w.status}”</span>}
              </span>
            ))}
          </div>
        )}
      </div>
    </div>
  )
})

/**
 * Design 248 §4.2: Same-tool approvals inside an effort fold into one row (`3 × fetch`)
 * with Allow all N, Deny all N, and an expandable member list.
 */
export const StackedApprovalRow = memo(function StackedApprovalRow({
  items,
  now,
  entryKey,
  expanded,
  onExpand,
  active = false,
  focused = false,
  selected = false,
  selecting = false,
  mobile = false,
  onSelect,
  onOpen,
}: {
  items: AttentionItem[]
  now: number
  entryKey: string
  expanded: boolean
  onExpand: (key: string, open: boolean) => void
  active?: boolean
  focused?: boolean
  selected?: boolean | 'some'
  selecting?: boolean
  mobile?: boolean
  onSelect?: SelectHandler
  onOpen?: (key: string) => void
}) {
  const head = items[0] as AttentionItem
  const effort = effortOf(head)
  const asker = askerOf(head)
  const risk = stackRisk(items)
  const ids = items.map((i) => i.id)
  const approvals = items.flatMap((i) => (i.approval ? [i.approval] : []))
  const bulk = useAttentionBulk()
  const act = useInboxActions()
  const busy = bulk.pending || act.approve.isPending
  const tool = head.tool ?? 'tool'

  const click = (e: MouseEvent<HTMLDivElement>) => {
    if ((e.target as Element).closest(OWN_CLICK)) return
    if (e.shiftKey) onSelect?.('range', entryKey)
    else if (e.metaKey || e.ctrlKey) onSelect?.('toggle', entryKey)
    else onOpen?.(entryKey)
  }

  return (
    <div
      data-entry-key={entryKey}
      data-focused={focused || undefined}
      aria-current={active || undefined}
      onClick={click}
      className={cn(
        'group border-b border-border-subtle bg-card px-3.5 py-3 transition-colors last:border-b-0 md:px-4',
        active && 'bg-accent shadow-[inset_2px_0_0_var(--primary)]',
        !active && focused && 'bg-layer-1 shadow-[inset_2px_0_0_var(--fg-accent)]',
        !active && !focused && 'hover:bg-layer-1/70',
        selected && 'bg-fg-accent/10',
      )}
    >
      <div className="flex flex-wrap items-center gap-x-1.5 gap-y-1">
        {onSelect && !mobile && (
          <button
            type="button"
            role="checkbox"
            aria-checked={selected === 'some' ? 'mixed' : selected}
            aria-label={`Select ${items.length} ${tool} approvals`}
            onClick={(e) => onSelect(e.shiftKey ? 'range' : 'toggle', entryKey)}
            className={cn(
              'mr-0.5 flex size-4 shrink-0 items-center justify-center rounded-[4px] border transition-opacity',
              selected ? 'border-primary bg-primary text-primary-foreground' : 'border-border-strong bg-background',
              !selected && !selecting && 'opacity-0 group-hover:opacity-100 focus-visible:opacity-100 pointer-coarse:opacity-100',
            )}
          >
            {selected === true && <Check className="size-3" />}
            {selected === 'some' && <Minus className="size-3" />}
          </button>
        )}
        <span aria-hidden className={cn('size-2 shrink-0 rounded-full', effortBgClass(effort.hue))} />
        <span className="text-[13px] font-semibold text-foreground">{asker.role}</span>
        {asker.harness && (
          <span className="rounded border border-border-subtle px-1 font-mono text-[10.5px] font-medium text-fg-tertiary">
            {asker.harness}
          </span>
        )}
        <span className="rounded bg-layer-2 px-1.5 text-[11px] font-semibold tabular-nums text-fg-secondary">
          ×{items.length}
        </span>
        <span className="ml-auto shrink-0 text-[11px] tabular-nums text-fg-tertiary">
          {formatWaitCompact(Math.max(0, now - Math.min(...items.map(waitSinceMs))))}
        </span>
      </div>

      <p className="mt-1.5 text-[14px] leading-snug font-medium text-foreground">
        {items.length} × <code className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[12.5px]">{tool}</code>
        {risk === 'destructive' && (
          <span className="ml-1.5 inline-flex h-[18px] items-center rounded-[5px] bg-danger-bg px-1.5 text-[10px] font-semibold tracking-wide text-danger uppercase">
            Destructive
          </span>
        )}
      </p>
      {head.detail && (
        <p className="mt-1 truncate font-mono text-xs text-fg-secondary">{head.detail}</p>
      )}

      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        <Button size="xs" disabled={busy} onClick={() => void bulk.resolve(approvals, 'allow')}>
          Allow all {items.length}
        </Button>
        <Button size="xs" variant="outline" disabled={busy} onClick={() => void bulk.resolve(approvals, 'deny')}>
          Deny all {items.length}
        </Button>
        <Button size="xs" variant="ghost" aria-expanded={expanded} onClick={() => onExpand(entryKey, !expanded)}>
          {expanded ? 'Hide' : `Show ${items.length}`}
          <ChevronDown className={cn('size-3.5 transition-transform', expanded && 'rotate-180')} />
        </Button>
        <SnoozeMenu size="xs" label="Later" disabled={busy} onPick={(until) => void bulk.snooze(ids, until)} />
        <OverflowMenu item={head} ids={ids} onOpen={() => onOpen?.(entryKey)} />
      </div>

      {expanded && (
        <ul className="mt-2 divide-y divide-border-subtle rounded-md border border-border-subtle bg-layer-1">
          {items.map((m) => (
            <li key={m.id} className="flex min-w-0 items-center gap-2 px-2.5 py-1.5">
              <span className="min-w-0 flex-1 truncate font-mono text-xs text-fg-secondary">{m.detail ?? askLineOf(m)}</span>
              {m.risk === 'destructive' && (
                <span className="shrink-0 text-[10px] font-semibold tracking-wide text-danger uppercase">destructive</span>
              )}
              {m.approval && (
                <>
                  <Button
                    size="xs"
                    disabled={busy}
                    onClick={() => void act.approve.mutateAsync({ id: m.approval as string, allow: true }).catch(() => undefined)}
                  >
                    Allow
                  </Button>
                  <Button
                    size="xs"
                    variant="outline"
                    disabled={busy}
                    onClick={() => void act.approve.mutateAsync({ id: m.approval as string, allow: false }).catch(() => undefined)}
                  >
                    Deny
                  </Button>
                </>
              )}
            </li>
          ))}
        </ul>
      )}
      <ItemError ids={ids} className="mt-1.5" />
    </div>
  )
})

/**
 * Design 248 §4.2: Effort card wrapping one or more requests with a 3px effort-colour left bar,
 * effort glyph, effort name, project + agent count + owner-rooted chain (`you ← …`), and right-aligned reason.
 */
export function EffortCard({
  group,
  now,
  activeId,
  focusedKey,
  selection,
  expandedStacks,
  replyKey,
  mobile = false,
  onSelect,
  onOpen,
  onExpandStack,
  onReplyOpenChange,
}: {
  group: EffortGroup
  now: number
  activeId: string | null
  focusedKey: string | null
  selection: ReadonlySet<string>
  expandedStacks: ReadonlySet<string>
  replyKey: string | null
  mobile?: boolean
  onSelect?: SelectHandler
  onOpen: (key: string) => void
  onExpandStack: (key: string, open: boolean) => void
  onReplyOpenChange: (key: string | null) => void
}) {
  const { effort, entries, chain, why, whyCompact, agentsCount } = group
  const isStopped = group.items.some((i) => laneOf(i) === 'stopped')
  const projectLabel = effort.project ? `project ${effort.project}` : 'no project'
  const agentWord = agentsCount === 1 ? '1 agent' : `${agentsCount} agents`

  return (
    <section
      data-effort-id={effort.id}
      className="relative mb-3 overflow-hidden rounded-[10px] border border-border-subtle bg-card"
    >
      <span
        aria-hidden
        className="pointer-events-none absolute inset-y-0 left-0 w-[3px]"
        style={{ backgroundColor: effortColorVar(effort.hue) }}
      />
      <header className="flex items-center gap-2.5 border-b border-border-subtle bg-layer-1 py-2.5 pr-3.5 pl-4">
        <span
          aria-hidden
          className={cn(
            'inline-flex size-[22px] shrink-0 items-center justify-center rounded-[6px] text-[11px] font-bold text-primary-foreground',
            effortBgClass(effort.hue),
          )}
        >
          {effortGlyph(effort.hue)}
        </span>
        <div className="flex min-w-0 flex-1 flex-col">
          <span className="truncate text-[13.5px] font-semibold text-foreground">{effort.name}</span>
          <span className="truncate text-[11.5px] text-fg-tertiary">
            {!mobile && (
              <>
                {projectLabel} · {agentWord} ·{' '}
              </>
            )}
            {chain.map((seg, i) => (
              <span key={`${seg}-${i}`}>
                {i > 0 && ' ← '}
                {i === 0 ? seg : <strong className="font-semibold text-foreground">{seg}</strong>}
              </span>
            ))}
          </span>
        </div>
        <span
          className={cn(
            'ml-auto shrink-0 text-[11.5px] font-semibold whitespace-nowrap tabular-nums',
            isStopped ? 'text-danger' : 'font-medium text-fg-tertiary',
          )}
        >
          {mobile ? whyCompact : why}
        </span>
      </header>
      <div>
        {entries.map((entry: Entry) => {
          const sel = entrySelection(entry, selection)
          const selProp = sel === 'all' ? true : sel === 'some' ? ('some' as const) : false
          if (entry.type === 'stack') {
            return (
              <StackedApprovalRow
                key={entry.key}
                items={entry.items}
                now={now}
                entryKey={entry.key}
                expanded={expandedStacks.has(entry.key)}
                onExpand={onExpandStack}
                active={entry.items.some((i) => i.id === activeId)}
                focused={entry.key === focusedKey}
                selected={selProp}
                selecting={selection.size > 0}
                mobile={mobile}
                onSelect={onSelect}
                onOpen={onOpen}
              />
            )
          }
          return (
            <RequestRow
              key={entry.key}
              item={entry.item}
              now={now}
              entryKey={entry.key}
              active={entry.item.id === activeId}
              focused={entry.key === focusedKey}
              selected={selProp}
              selecting={selection.size > 0}
              mobile={mobile}
              replyOpen={replyKey === entry.key}
              onReplyOpenChange={(open) => onReplyOpenChange(open ? entry.key : null)}
              onSelect={onSelect}
              onOpen={onOpen}
            />
          )
        })}
      </div>
    </section>
  )
}

/**
 * Design 248 §4.1: Lane 2 ("When you can") — compact one-line rows grouped cleanly in a card;
 * clicking a row selects it in the peek pane (or expands inline to act right there).
 */
export function WhenYouCanCard({
  items,
  now,
  activeId,
  focusedKey,
  mobile = false,
  onOpen,
}: {
  items: readonly AttentionItem[]
  now: number
  activeId: string | null
  focusedKey: string | null
  mobile?: boolean
  onOpen: (key: string) => void
}) {
  const [expandedId, setExpandedId] = useState<string | null>(null)
  if (items.length === 0) return null
  const firstEffort = effortOf(items[0]!)
  return (
    <section className="relative mb-3 overflow-hidden rounded-[10px] border border-border-subtle bg-card">
      <span
        aria-hidden
        className="pointer-events-none absolute inset-y-0 left-0 w-[3px]"
        style={{ backgroundColor: effortColorVar(firstEffort.hue) }}
      />
      {items.map((item) => {
        const effort = effortOf(item)
        const asker = askerOf(item)
        const expanded = expandedId === item.id
        const active = item.id === activeId
        const focused = item.id === focusedKey
        if (expanded) {
          return (
            <div key={item.id} className="border-b border-border-subtle last:border-b-0">
              <div className="flex items-center justify-between bg-layer-1 px-4 py-1.5 text-[11px] text-fg-tertiary">
                <span>{effort.name}</span>
                <button type="button" className="hover:text-foreground" onClick={() => setExpandedId(null)}>
                  Collapse
                </button>
              </div>
              <RequestRow item={item} now={now} active={active} focused={focused} mobile={mobile} onOpen={onOpen} />
            </div>
          )
        }
        return (
          <button
            key={item.id}
            type="button"
            data-entry-key={item.id}
            data-focused={focused || undefined}
            aria-current={active || undefined}
            onClick={() => {
              onOpen(item.id)
              if (!mobile) setExpandedId(item.id)
            }}
            className={cn(
              'flex w-full items-center gap-2 border-b border-border-subtle py-2.5 pr-3.5 pl-4 text-left text-[12.5px] transition-colors last:border-b-0 pointer-coarse:min-h-[44px]',
              active ? 'bg-accent' : focused ? 'bg-layer-1' : 'hover:bg-layer-1/70',
            )}
          >
            <span
              aria-hidden
              className={cn(
                'inline-flex size-[18px] shrink-0 items-center justify-center rounded-[5px] text-[9px] font-bold text-primary-foreground',
                effortBgClass(effort.hue),
              )}
            >
              {effortGlyph(effort.hue)}
            </span>
            <strong className="shrink-0 font-semibold text-foreground">{effort.name}</strong>
            <span className="shrink-0 text-fg-tertiary">{asker.role} ·</span>
            <span className="inline-flex h-[18px] shrink-0 items-center rounded-[5px] bg-layer-2 px-1.5 text-[10px] font-semibold tracking-wide text-fg-secondary uppercase">
              {chipLabel(item)}
            </span>
            <span className="min-w-0 flex-1 truncate text-foreground">{askLineOf(item)}</span>
            <span className="shrink-0 text-[11.5px] tabular-nums text-fg-tertiary">
              {formatWaitSpan(Math.max(0, now - waitSinceMs(item)))}
            </span>
          </button>
        )
      })}
    </section>
  )
}

/**
 * Design 248 §4.1: Lane 3 ("Since you looked") — one digest card with count chips by kind,
 * an expandable list of items, and **Mark seen** (bulk-dismisses all digest items).
 */
export function DigestCard({
  digest,
  now,
  onOpen,
  onMarkSeen,
  pending = false,
}: {
  digest: DigestSummary
  now: number
  onOpen: (id: string) => void
  onMarkSeen: () => void
  pending?: boolean
}) {
  const [open, setOpen] = useState(false)
  if (digest.items.length === 0) return null

  return (
    <section data-testid="inbox-digest" className="rounded-[10px] border border-border-subtle bg-card">
      <div className="flex flex-wrap items-center gap-2 px-3.5 py-2.5">
        {digest.finished.length > 0 && (
          <span className="inline-flex h-[22px] items-center gap-1 rounded-full bg-layer-2 px-2.5 text-[11.5px] font-medium text-fg-secondary tabular-nums">
            ✓ {digest.finished.length} finished
          </span>
        )}
        {digest.shown.length > 0 && (
          <span className="inline-flex h-[22px] items-center gap-1 rounded-full bg-layer-2 px-2.5 text-[11.5px] font-medium text-fg-secondary tabular-nums">
            ◫ {digest.shown.length} shown
          </span>
        )}
        {digest.doubled.length > 0 && (
          <span className="inline-flex h-[22px] items-center gap-1 rounded-full bg-layer-2 px-2.5 text-[11.5px] font-medium text-fg-secondary tabular-nums">
            double answered {digest.doubled.length}
          </span>
        )}
        {digest.notices.length === 1 ? (
          <span className="inline-flex h-[22px] max-w-56 items-center truncate rounded-full bg-layer-2 px-2.5 text-[11.5px] font-medium text-fg-secondary">
            {askLineOf(digest.notices[0]!)}
          </span>
        ) : digest.notices.length > 1 ? (
          <span className="inline-flex h-[22px] items-center rounded-full bg-layer-2 px-2.5 text-[11.5px] font-medium text-fg-secondary tabular-nums">
            {digest.notices.length} notices
          </span>
        ) : null}
        <span className="flex-1" />
        <Button type="button" size="xs" variant="ghost" aria-expanded={open} onClick={() => setOpen((x) => !x)}>
          {open ? 'Hide' : 'Show'}
        </Button>
        <Button type="button" size="xs" variant="outline" disabled={pending} onClick={onMarkSeen}>
          Mark seen
        </Button>
      </div>
      {open && (
        <ul className="divide-y divide-border-subtle border-t border-border-subtle">
          {digest.items.map((item) => {
            const effort = effortOf(item)
            return (
              <li key={item.id}>
                <button
                  type="button"
                  onClick={() => onOpen(item.id)}
                  className="flex w-full items-center gap-2 px-3.5 py-2 text-left text-xs transition-colors hover:bg-layer-1"
                >
                  <span aria-hidden className={cn('size-2 shrink-0 rounded-full', effortBgClass(effort.hue))} />
                  <span className="inline-flex h-[18px] shrink-0 items-center rounded-[5px] bg-layer-2 px-1.5 text-[10px] font-semibold tracking-wide text-fg-secondary uppercase">
                    {chipLabel(item)}
                  </span>
                  <span className="min-w-0 flex-1 truncate text-foreground">{askLineOf(item)}</span>
                  <span className="shrink-0 tabular-nums text-fg-tertiary">
                    {formatWaitSpan(Math.max(0, now - item.at_ms))}
                  </span>
                </button>
              </li>
            )
          })}
        </ul>
      )}
    </section>
  )
}
