// Design 248 §4.1 & §4.4: Right PeekPane (desktop 372 px) and phone bottom sheet (SafeChrome).
// Opens with the asker (effort glyph, role, effort · harness · age), Mission, The request
// (command/detail + outcomes + full detail screen link/content), Progress, Where it sits
// (owner-rooted tree), and Open session footer. Theme tokens only — zero hex literals.
import { Link } from '@tanstack/react-router'
import { ExternalLink, Link2, X } from 'lucide-react'
import { useState } from 'react'
import { Button } from '@/components/ui/button'
import { SafeChrome } from '@/components/ui/safe-chrome'
import { attentionDeepLink } from '@/lib/deep-links'
import { copyDeepLink } from '@/lib/open-deep-link'
import { cn } from '@/lib/utils'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { effortBgClass, effortGlyph } from './effort-style'
import {
  askLineOf,
  askerOf,
  effortChain,
  effortOf,
  formatWaitSpan,
  laneOf,
  outcomesOf,
  waitSinceMs,
  waitingBehindOf,
} from './model'
import { Screen } from './Screen'

function SectionLabel({ children }: { children: string }) {
  return <h4 className="mb-1.5 text-[10.5px] font-semibold tracking-[0.06em] text-fg-tertiary uppercase">{children}</h4>
}

/** Owner-rooted hierarchy tree (`you → effort chain → asker [ASKS YOU] + waiting_behind`). */
function WhereItSits({ item }: { item: AttentionItem }) {
  const effort = effortOf(item)
  const asker = askerOf(item)
  const chain = effortChain([item], effort)
  const waiting = waitingBehindOf(item)
  const isStopped = laneOf(item) === 'stopped'

  // Avoid duplicating asker at the end of chain if chain already ends with asker.role.
  const ancestors =
    chain.length > 1 && chain.at(-1)?.toLowerCase() === asker.role.toLowerCase() ? chain.slice(0, -1) : chain

  return (
    <div className="font-sans text-xs leading-[1.85]">
      {ancestors.map((seg, depth) => (
        <div key={`${seg}-${depth}`} className="flex items-center">
          {depth > 0 && (
            <span aria-hidden className="inline-block text-border-strong" style={{ paddingLeft: `${(depth - 1) * 14}px`, width: `${depth * 14}px` }}>
              └
            </span>
          )}
          <span className="text-foreground">{seg}</span>
          {depth === 1 && effort.kind === 'desk' && <span className="ml-1.5 text-fg-tertiary">desk</span>}
          {depth > 0 && depth === ancestors.length - 1 && effort.kind !== 'desk' && (
            <span className="ml-1.5 text-fg-tertiary">effort</span>
          )}
        </div>
      ))}
      <div className="flex items-center gap-1.5">
        <span
          aria-hidden
          className="inline-block text-border-strong"
          style={{ paddingLeft: `${Math.max(0, ancestors.length - 1) * 14}px`, width: `${ancestors.length * 14}px` }}
        >
          {waiting.length > 0 ? '├' : '└'}
        </span>
        <strong className="font-semibold text-foreground">{asker.role}</strong>
        {isStopped && (
          <span className="inline-flex h-[17px] items-center rounded-[5px] bg-danger-bg px-1.5 text-[9.5px] font-semibold tracking-wide text-danger uppercase">
            asks you
          </span>
        )}
      </div>
      {waiting.map((w, idx) => (
        <div key={w.session} className="flex items-center gap-1.5">
          <span
            aria-hidden
            className="inline-block text-border-strong"
            style={{ paddingLeft: `${Math.max(0, ancestors.length - 1) * 14}px`, width: `${ancestors.length * 14}px` }}
          >
            {idx === waiting.length - 1 ? '└' : '├'}
          </span>
          <span className="text-foreground">{w.role}</span>
          <span className="text-fg-tertiary">waiting on {asker.role}</span>
        </div>
      ))}
    </div>
  )
}

/**
 * Design 248 §4.1: Desktop peek pane (372 px right sidebar) for the selected request.
 * Shows asker identity, Mission, The request (with optional toggle to the full legacy Screen for
 * complex kinds like decisions/reviews/artifacts/multi-question asks), Progress, Where it sits,
 * and Open session footer.
 */
export function PeekPane({ item, now }: { item: AttentionItem; now: number }) {
  const effort = effortOf(item)
  const asker = askerOf(item)
  const askLine = askLineOf(item)
  const outcomes = outcomesOf(item)
  const wait = formatWaitSpan(Math.max(0, now - waitSinceMs(item)))
  const [fullScreen, setFullScreen] = useState(
    item.kind === 'decision' || item.kind === 'review' || item.kind === 'show' || item.kind === 'web_view' || item.kind === 'plugin' || (item.kind === 'ask' && (item.ask?.questions.length ?? 0) > 1),
  )

  if (fullScreen) {
    return (
      <div className="flex min-h-0 flex-1 flex-col bg-layer-1">
        <div className="flex h-9 shrink-0 items-center justify-between border-b border-border-subtle px-3 text-xs">
          <span className="font-semibold text-foreground">{asker.role}</span>
          <Button size="xs" variant="ghost" onClick={() => setFullScreen(false)}>
            Overview
          </Button>
        </div>
        <div className="flex min-h-0 flex-1 flex-col">
          <Screen item={item} />
        </div>
      </div>
    )
  }

  return (
    <div data-testid="attention-peek" className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-layer-1 px-4.5 py-4.5">
      {/* Asker identity header */}
      <div className="flex items-center gap-2.5">
        <span
          aria-hidden
          className={cn(
            'inline-flex size-[22px] shrink-0 items-center justify-center rounded-[6px] text-[11px] font-bold text-primary-foreground',
            effortBgClass(effort.hue),
          )}
        >
          {effortGlyph(effort.hue)}
        </span>
        <div className="flex min-w-0 flex-col">
          <h3 className="truncate text-[15px] font-semibold text-foreground">{asker.role}</h3>
          <span className="truncate text-xs text-fg-tertiary">
            {[effort.name, asker.harness, `waiting ${wait}`].filter(Boolean).join(' · ')}
          </span>
        </div>
      </div>

      {/* Mission */}
      {asker.mission && (
        <section className="mt-4">
          <SectionLabel>Mission</SectionLabel>
          <p className="text-[13px] leading-relaxed text-foreground">{asker.mission}</p>
        </section>
      )}

      {/* The request */}
      <section className="mt-4">
        <SectionLabel>The request</SectionLabel>
        {item.detail ? (
          <div className="rounded-lg border border-border-subtle bg-card px-2.5 py-2 font-mono text-xs leading-relaxed break-words text-foreground">
            {item.kind === 'approval' ? `$ ${item.detail}` : item.detail}
          </div>
        ) : null}
        <p className="mt-1.5 text-xs leading-relaxed text-fg-secondary">{askLine}</p>
        {outcomes.length > 0 && (
          <div className="mt-2 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs text-fg-tertiary">
            {outcomes.map((o) => (
              <div key={o.action} className="contents">
                <span className="font-semibold text-foreground">{o.label} →</span>
                <span>{o.consequence}</span>
              </div>
            ))}
          </div>
        )}
      </section>

      {/* Progress */}
      {asker.todo && asker.todo.length >= 2 && (
        <section className="mt-4">
          <SectionLabel>{`Progress · ${asker.todo[0]} of ${asker.todo[1]}`}</SectionLabel>
          <div className="h-1.5 w-full overflow-hidden rounded-full bg-layer-2">
            <div
              className="h-full rounded-full bg-success transition-all"
              style={{ width: `${Math.min(100, Math.round((asker.todo[0] / Math.max(1, asker.todo[1])) * 100))}%` }}
            />
          </div>
          {asker.status && <p className="mt-1.5 text-xs text-fg-secondary">Current: {asker.status}</p>}
        </section>
      )}

      {/* Where it sits */}
      <section className="mt-4">
        <SectionLabel>Where it sits</SectionLabel>
        <WhereItSits item={item} />
      </section>

      {/* Footer actions */}
      <div className="mt-5 flex flex-wrap items-center gap-2 pt-2">
        {item.session && (
          <Button asChild size="xs" variant="outline">
            <Link to="/c/$session" params={{ session: item.session }}>
              <ExternalLink className="size-3.5" />
              Open session
            </Link>
          </Button>
        )}
        <Button size="xs" variant="ghost" onClick={() => setFullScreen(true)}>
          Full details
        </Button>
        <Button
          size="xs"
          variant="ghost"
          aria-label="Copy link"
          onClick={() => void copyDeepLink(attentionDeepLink(item.id), 'attention link')}
        >
          <Link2 className="size-3.5" />
        </Button>
      </div>
    </div>
  )
}

/**
 * Design 248 §4.4: Phone peek sheet wrapped in `SafeChrome` (grab bar, asker header, Mission, Wants,
 * Waiting behind it, full screen detail, Open session).
 */
export function PhonePeekSheet({ item, now, onClose }: { item: AttentionItem; now: number; onClose: () => void }) {
  const effort = effortOf(item)
  const asker = askerOf(item)
  return (
    <div className="fixed inset-0 z-50 flex flex-col justify-end bg-foreground/35" role="dialog" aria-modal="true" aria-label={asker.role}>
      <button type="button" aria-label="Close details" className="min-h-14 flex-1 cursor-default" onClick={onClose} />
      <SafeChrome
        edges={['bottom', 'left', 'right']}
        className="flex max-h-[85dvh] flex-col overflow-hidden rounded-t-[18px] border-t border-border-subtle bg-card shadow-xl"
      >
        <div className="flex shrink-0 flex-col items-center border-b border-border-subtle px-4 pt-2 pb-3">
          <div aria-hidden className="mb-2.5 h-1.5 w-9 rounded-full bg-border-strong" />
          <div className="flex w-full items-center gap-2.5">
            <span
              aria-hidden
              className={cn(
                'inline-flex size-6 shrink-0 items-center justify-center rounded-[6px] text-xs font-bold text-primary-foreground',
                effortBgClass(effort.hue),
              )}
            >
              {effortGlyph(effort.hue)}
            </span>
            <div className="min-w-0 flex-1">
              <div className="truncate text-base font-semibold text-foreground">{asker.role}</div>
              <div className="truncate text-xs text-fg-tertiary">
                {[effort.name, asker.harness, asker.todo ? `${asker.todo[0]} of ${asker.todo[1]}` : null].filter(Boolean).join(' · ')}
              </div>
            </div>
            <Button type="button" size="icon-sm" variant="ghost" aria-label="Close" className="pointer-coarse:size-11" onClick={onClose}>
              <X className="size-4" />
            </Button>
          </div>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto">
          <PeekPane item={item} now={now} />
        </div>
      </SafeChrome>
    </div>
  )
}
