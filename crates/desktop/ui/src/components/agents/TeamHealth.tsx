import { Link } from '@tanstack/react-router'
import { ChevronDown } from 'lucide-react'
import { useId, useState } from 'react'
import { shortId } from '@/components/tasks/helpers'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'
import { AgentAvatar } from './identity'
import {
  type AgentHealth,
  anomalyCount,
  anomalyText,
  compact,
  counters,
  hhmm,
  isUnsupported,
  quiet,
  useTeamHealth,
  useTeamHealthSupported,
} from './health'

const OPEN_KEY = 'theuth.agents-team-health'
const MAX_SESSIONS = 6
const QUIET = 'No activity in the last hour'

/**
 * `/agents` › Team health: one card per agent that reports to someone, with the last hour's counters and the rules
 * the engine flagged. Collapsible (the choice is remembered); an engine without `team_health` shows no panel.
 */
export function TeamHealth() {
  const supported = useTeamHealthSupported()
  const q = useTeamHealth()
  const [open, setOpen] = useState(() => localStorage.getItem(OPEN_KEY) !== '0')
  const id = useId()
  if (!supported || isUnsupported(q.error)) return null
  const stamp = q.data ? q.data.generated_ms || q.dataUpdatedAt : 0
  return (
    <section role="region" aria-labelledby={`${id}-h`} className="border-b border-border-subtle">
      <h2 id={`${id}-h`} className="m-0 text-sm font-semibold">
        <button
          type="button"
          aria-expanded={open}
          aria-controls={`${id}-body`}
          onClick={() => {
            setOpen(!open)
            localStorage.setItem(OPEN_KEY, open ? '0' : '1')
          }}
          className="flex w-full min-w-0 flex-wrap items-center gap-x-2 px-3 py-2 text-left outline-none hover:bg-layer-2 focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset"
        >
          <ChevronDown aria-hidden className={cn('size-4 shrink-0 text-fg-tertiary transition-transform', !open && '-rotate-90')} />
          <span>Team health</span>
          <span className="text-xs font-normal text-fg-tertiary tabular-nums">last hour{stamp > 0 && ` · refreshed ${hhmm(stamp)}`}</span>
        </button>
      </h2>
      <div id={`${id}-body`} hidden={!open} className="space-y-3 px-3 pb-3">
        {q.isPending && (
          <div className="space-y-2">
            <Skeleton className="h-8 w-2/3" />
            <Skeleton className="h-16 w-full" />
          </div>
        )}
        {q.isError && <p className="text-sm text-fg-tertiary">{q.error.message}</p>}
        {q.data && q.data.agents.length === 0 && <p className="text-[13px] text-fg-tertiary">{QUIET}</p>}
        {q.data && q.data.agents.length > 0 && (
          <ul className="m-0 list-none space-y-3 p-0">
            {q.data.agents.map((a) => (
              <li key={a.agent}>
                <Card a={a} />
              </li>
            ))}
          </ul>
        )}
      </div>
    </section>
  )
}

function Card({ a }: { a: AgentHealth }) {
  const flagged = a.anomalies.length > 0
  const idle = quiet(a)
  return (
    <article aria-label={`${a.agent} health`} className={cn('overflow-hidden rounded-md border', flagged ? 'border-warning-border' : 'border-border-subtle')}>
      <header className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 border-b border-border-subtle px-3 py-2">
        <AgentAvatar name={a.agent} title={a.agent} size={20} />
        <b className="min-w-0 truncate text-sm">{a.agent}</b>
        <span className="min-w-0 truncate text-xs text-fg-tertiary">→ {a.manager}</span>
        <span className="flex-1" />
        {flagged ? (
          <Badge variant="outline" className="border-warning-border bg-warning-bg text-warning">
            {anomalyCount(a.anomalies.length)}
          </Badge>
        ) : (
          <span className="text-xs text-fg-tertiary">no anomalies</span>
        )}
      </header>
      {idle ? (
        <p className="px-3 py-2 text-[13px] text-fg-tertiary">{QUIET}</p>
      ) : (
        <>
          <dl className="m-0 grid grid-cols-[repeat(auto-fill,minmax(7.5rem,1fr))] gap-2 p-3">
            {counters(a).map((c) => (
              <div
                key={c.rule}
                data-rule={c.rule}
                data-anomaly={c.anomaly ? '' : undefined}
                className={cn('flex min-w-0 flex-col-reverse justify-end rounded-md border px-2.5 py-2', c.anomaly ? 'border-warning-border bg-warning-bg' : 'border-border-subtle')}
              >
                <dt className="text-xs text-fg-tertiary">{c.label}</dt>
                <dd className="m-0 min-w-0">
                  <span className={cn('block text-xl font-semibold leading-tight tabular-nums', c.anomaly && 'text-warning')}>
                    {c.rule === 'tokens' ? compact(c.value) : c.value}
                  </span>
                  {c.anomaly && <span className="block text-xs font-medium text-warning tabular-nums">{anomalyText(c.anomaly)}</span>}
                  {c.rule === 'stale_doing' && a.stale_doing.length > 0 && (
                    <span className="mt-1 flex flex-wrap gap-x-2 gap-y-0.5 text-xs">
                      {a.stale_doing.map((t) => (
                        <Link key={t} to="/tasks/$id" params={{ id: t }} title={t} className="font-mono text-primary underline decoration-fg-tertiary/50 underline-offset-2 hover:decoration-current focus-visible:decoration-current">
                          {shortId(t)}
                        </Link>
                      ))}
                    </span>
                  )}
                </dd>
              </div>
            ))}
          </dl>
          {a.sessions.length > 0 && (
            <p className="m-0 flex flex-wrap items-center gap-x-2 gap-y-1 px-3 pb-3 text-xs text-fg-tertiary">
              <span>sessions:</span>
              {a.sessions.slice(0, MAX_SESSIONS).map((s) => (
                <Link key={s} to="/c/$session" params={{ session: s }} title={s} className="font-mono text-primary underline decoration-fg-tertiary/50 underline-offset-2 hover:decoration-current focus-visible:decoration-current">
                  {s.slice(0, 8)}…
                </Link>
              ))}
              {a.sessions.length > MAX_SESSIONS && <span>+{a.sessions.length - MAX_SESSIONS} more</span>}
            </p>
          )}
        </>
      )}
    </article>
  )
}
