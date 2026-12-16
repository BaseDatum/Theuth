import { useEffect, useState } from 'react'
import { DoubleChip, preselect, useDoubleCard } from '@/components/chat/DoubleChip'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { describe } from '@/lib/describe'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Risk } from '@/rpc/bindings/method.agent.output'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { useApprovals } from '@/store/approvals'
import { SnoozeMenu, TONE_DANGER } from './actions'
import { dismissHint, dismissLabel } from './labels'
import { askLineOf, deadlineText, outcomesOf, waitingBehindOf } from './model'
import { useAttentionBulk, useInboxActions, useReply } from './queries'
import { ActionDock, AskHeader, Body, MoreActionsMenu, SectionTitle, useResolved } from './shared'

const RISK_LABEL: Record<Risk, string> = { read_only: 'Read-only', mutating: 'Mutating', destructive: 'Destructive' }
const INPUT_GUARD = 'input,textarea,select,[contenteditable="true"],[role="menu"],[role="dialog"],[role="listbox"],[role="combobox"]'

/**
 * T-815 Variant B unified Approval screen (no Overview/Full-details split):
 * AskHeader (risk + deadline tags, WhyPill, double + waiting behind lead) → Inline context (<1180 px)
 * → Command well → Arguments (if any) → What happens when you answer (2-col Allow/Deny outcomes)
 * → Sticky single-row ActionDock (Allow [A] · Deny [D] · Send back… [R] · Snooze ▾ · Leave to agent · ⋯).
 */
export function ApprovalScreen({ item }: { item: AttentionItem }) {
  const act = useInboxActions()
  const bulk = useAttentionBulk()
  const reply = useReply()
  const leaves = useQuerySupport(['attention_dismiss_many'])
  const onResolved = useResolved(item)
  const request = useApprovals((s) => s.pending.find((p) => p.id === item.approval))
  const tool = request?.tool ?? item.tool ?? item.title.replace(/^.* wants to run /, '')
  const args = typeof request?.args === 'object' && request.args !== null && !Array.isArray(request.args) ? (request.args as Record<string, unknown>) : null
  const command = typeof args?.command === 'string' ? args.command : item.detail
  const cwd = typeof args?.cwd === 'string' ? args.cwd : typeof args?.workdir === 'string' ? args.workdir : null
  const rest = args
    ? describe(
        tool,
        Object.fromEntries(Object.entries(args).filter(([k]) => k !== 'command' && k !== 'cwd' && k !== 'workdir')),
      )
    : []
  const risk = (request?.risk ?? item.risk) as Risk | null
  const outcomes = outcomesOf(item)
  const waitingBehind = waitingBehindOf(item)
  const deadline = deadlineText(item, Date.now())
  const busy = act.approve.isPending || bulk.pending
  const [sendingBack, setSendingBack] = useState(false)
  const [replyText, setReplyText] = useState('')

  // 126 §10: the double's chip under the heading; at L1 its pick is the filled button.
  const double = useDoubleCard([item.approval])
  const pick = preselect(double.prediction, ['Allow', 'Deny'])

  const decide = (allow: boolean) => {
    if (!item.approval || busy) return
    void act.approve.mutateAsync({ id: item.approval, allow }).then(onResolved, () => undefined)
  }
  const doneBulk = (p: Promise<{ resolution: string }[]>) => void p.then((outs) => outs.some((o) => o.resolution !== 'failed') && onResolved())
  const sendBack = () => {
    const trimmed = replyText.trim()
    if (!item.session || !trimmed || reply.pending) return
    void reply.send(item.session, trimmed).then(
      () => {
        setReplyText('')
        setSendingBack(false)
        onResolved()
      },
      () => undefined,
    )
  }

  // Keyboard shortcuts: A allow, D deny, R send back.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey) return
      const target = e.target instanceof Element ? e.target : null
      if (target?.closest(INPUT_GUARD)) return
      const k = e.key.toLowerCase()
      if (k === 'a' && item.approval) {
        e.preventDefault()
        decide(true)
      } else if (k === 'd' && item.approval) {
        e.preventDefault()
        decide(false)
      } else if (k === 'r' && item.session) {
        e.preventDefault()
        setSendingBack(true)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [item.approval, item.session, busy])

  const heading = askLineOf(item)
  const isShell = tool === 'shell' || tool === 'bash' || tool === 'run_command'
  const dismissText = dismissLabel(item, leaves)

  return (
    <>
      <Body>
        <AskHeader
          item={item}
          tags={
            <>
              {risk && (
                <span
                  className={cn(
                    'inline-flex h-[21px] items-center rounded-[5px] px-1.5 text-[10.5px] font-semibold tracking-[0.04em] uppercase',
                    risk === 'destructive' ? 'bg-danger-bg text-danger' : risk === 'mutating' ? 'bg-warning-bg text-warning' : 'bg-layer-2 text-fg-secondary',
                  )}
                >
                  {RISK_LABEL[risk]}
                </span>
              )}
              {deadline && (
                <span className="inline-flex h-[21px] items-center rounded-[5px] bg-warning-bg px-1.5 text-[10.5px] font-semibold tracking-[0.04em] text-warning uppercase tabular-nums">
                  {deadline}
                </span>
              )}
            </>
          }
          title={heading}
          lead={
            (double.prediction || waitingBehind.length > 0) && (
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                <DoubleChip ids={[item.approval]} className="w-fit" />
                {waitingBehind.length > 0 && (
                  <span>
                    {double.prediction && '· '}
                    waiting behind it:{' '}
                    {waitingBehind.map((w, i) => (
                      <span key={w.session}>
                        {i > 0 && ', '}
                        <strong className="font-semibold text-foreground">{w.role}</strong>
                        {w.status && <> “{w.status}”</>}
                      </span>
                    ))}
                  </span>
                )}
              </div>
            )
          }
        />

        {command && (
          <section className="flex flex-col gap-2">
            <SectionTitle>{tool ? `Command · ${tool}` : 'Command'}</SectionTitle>
            <div className="flex items-start gap-2.5 overflow-x-auto rounded-[9px] border border-border-default bg-layer-1 px-4 py-3.5 font-mono text-[13.5px] leading-relaxed text-foreground">
              {isShell && (
                <span aria-hidden className="shrink-0 text-fg-tertiary select-none">
                  $
                </span>
              )}
              <code className="min-w-0 flex-1 break-words whitespace-pre-wrap">{command}</code>
              {cwd && <span className="ml-auto shrink-0 text-[11.5px] text-fg-tertiary">{cwd}</span>}
            </div>
          </section>
        )}

        {rest.length > 0 && (
          <section className="flex flex-col gap-2">
            <SectionTitle>Arguments</SectionTitle>
            <pre className="overflow-x-auto rounded-[9px] border border-border-default bg-layer-1 px-4 py-3 font-mono text-xs leading-5 whitespace-pre-wrap text-foreground">
              {rest.join('\n')}
            </pre>
          </section>
        )}

        {outcomes.length > 0 && (
          <section className="flex flex-col gap-2.5">
            <SectionTitle>What happens when you answer</SectionTitle>
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              {outcomes.map((o) => {
                const isDeny = o.action === 'deny' || o.label.toLowerCase() === 'deny'
                return (
                  <div
                    key={o.action}
                    className={cn(
                      'rounded-[9px] border border-border-default border-l-[3px] bg-layer-1 px-3.5 py-3',
                      isDeny ? 'border-l-danger' : 'border-l-success',
                    )}
                  >
                    <div className={cn('mb-1 text-[12.5px] font-semibold', isDeny ? 'text-danger' : 'text-success')}>
                      {o.label} →
                    </div>
                    <p className="text-[13px] leading-[1.5] text-fg-secondary">{o.consequence}</p>
                  </div>
                )
              })}
            </div>
          </section>
        )}

        {!request && !command && (
          <p className="text-xs text-fg-tertiary">The arguments are in the session.</p>
        )}
      </Body>

      <ActionDock
        drawer={
          sendingBack && item.session ? (
            <form
              className="flex min-w-0 items-center gap-2"
              onSubmit={(e) => {
                e.preventDefault()
                sendBack()
              }}
            >
              <Input
                autoFocus
                value={replyText}
                onChange={(e) => setReplyText(e.target.value)}
                placeholder="Tell the agent what to do instead…"
                aria-label="Send back to agent"
                className="h-9 min-w-0 flex-1 bg-background text-base sm:text-sm"
              />
              <Button type="submit" size="sm" disabled={reply.pending || !replyText.trim()}>
                Send
              </Button>
              <Button type="button" size="sm" variant="ghost" onClick={() => setSendingBack(false)}>
                Cancel
              </Button>
            </form>
          ) : null
        }
        primary={
          <>
            <Button
              size="default"
              variant={pick === 1 ? 'outline' : 'default'}
              className={cn(
                'h-10 min-w-0 flex-[1.4] rounded-[8px] font-semibold sm:h-9 sm:flex-initial',
                pick === 1 && 'border-success-border bg-success-bg text-success hover:bg-success-bg/80',
              )}
              disabled={busy || !item.approval}
              onClick={() => decide(true)}
            >
              <span>Allow</span>
              <kbd className="ml-0.5 hidden h-[19px] min-w-[19px] items-center justify-center rounded border border-b-2 border-primary-foreground/35 px-1 font-mono text-[10px] text-primary-foreground/90 sm:inline-flex">
                A
              </kbd>
            </Button>
            <Button
              size="default"
              variant={pick === 1 ? 'default' : 'outline'}
              className={cn(
                'h-10 shrink-0 rounded-[8px] font-semibold sm:h-9',
                pick !== 1 && TONE_DANGER,
              )}
              disabled={busy || !item.approval}
              onClick={() => decide(false)}
            >
              <span>Deny</span>
              <kbd className="ml-0.5 hidden h-[19px] min-w-[19px] items-center justify-center rounded border border-b-2 border-danger/35 px-1 font-mono text-[10px] text-danger/85 sm:inline-flex">
                D
              </kbd>
            </Button>
            {item.session && !sendingBack && (
              <Button
                type="button"
                size="default"
                variant="outline"
                className="hidden h-9 shrink-0 rounded-[8px] border-border-default bg-background text-foreground hover:bg-layer-2 sm:inline-flex"
                disabled={busy}
                onClick={() => setSendingBack(true)}
              >
                Send back…
                <kbd className="ml-0.5 inline-flex h-[19px] min-w-[19px] items-center justify-center rounded border border-b-2 border-border-default px-1 font-mono text-[10px] text-fg-tertiary">
                  R
                </kbd>
              </Button>
            )}
          </>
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
            <MoreActionsMenu
              item={item}
              onResolved={onResolved}
              onSendBack={item.session ? () => setSendingBack(true) : undefined}
            />
          </>
        }
      />
    </>
  )
}
