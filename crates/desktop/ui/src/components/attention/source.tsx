// Design 248 §7: effort + asker identity header (replaces old `From ...` line and deletes `useContextLine` per-card fetch)
// plus the shared bottom action bar and snooze button for detail screens reused inside the peek pane.
import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Check, Link2 } from 'lucide-react'
import { type ReactNode, useState } from 'react'
import { snoozeUntil } from '@/components/hud/model'
import { age } from '@/components/tasks/helpers'
import { itemHome } from '@/components/tasks/home'
import { useMesh, useTask, useTasks } from '@/components/tasks/queries'
import { Button } from '@/components/ui/button'
import { attentionDeepLink } from '@/lib/deep-links'
import { copyDeepLink } from '@/lib/open-deep-link'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { effortBgClass, effortGlyph } from './effort-style'
import { askerOf, effortOf } from './model'
import { useInboxActions } from './queries'
import { Chip, READING_CONTAINER } from './shared'

/** `list_sessions` — shared with the sidebar. */
export function useSessionList() {
  const canQuery1 = useQuerySupport(['list_sessions'])
  const api = useApi()
  return useQuery({ enabled: canQuery1, queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
}

/**
 * Design 248 §7: Effort + asker identity header for detail screens (replaces the old `From ...` header and
 * `useContextLine` `load_session` fetch — mission and live status come directly from the engine's `asker` field).
 */
export function Source({ item }: { item: AttentionItem }) {
  const task = useTask(item.task ?? '', item.task !== null)
  const on = itemHome(item.task, useTasks().data, useMesh().data)
  const effort = effortOf(item)
  const asker = askerOf(item)
  const [copied, setCopied] = useState(false)
  const copyLink = () => {
    void copyDeepLink(attentionDeepLink(item.id), 'attention link').then((ok) => {
      if (!ok) return
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    })
  }
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-fg-tertiary">
        <span
          aria-hidden
          className={cn(
            'inline-flex size-5 shrink-0 items-center justify-center rounded-md text-[10px] font-bold text-primary-foreground',
            effortBgClass(effort.hue),
          )}
        >
          {effortGlyph(effort.hue)}
        </span>
        <span className="font-semibold text-foreground">{asker.role}</span>
        {asker.harness && (
          <span className="rounded border border-border-subtle px-1 font-mono text-[10.5px] font-medium text-fg-tertiary">
            {asker.harness}
          </span>
        )}
        <span className="text-fg-secondary">{effort.name}</span>
        {asker.todo && asker.todo.length >= 2 && (
          <span className="rounded bg-layer-2 px-1.5 font-semibold text-[11px] tabular-nums text-fg-secondary">
            {asker.todo[0]}/{asker.todo[1]}
          </span>
        )}
        <Chip kind={item.kind} id={item.id} stop={item.stop} />
        <span className="tabular-nums">{age(item.at_ms)}</span>
        {on && <span>· {on}</span>}
        {item.session && (
          <Button asChild variant="link" size="xs" className="h-auto px-0 text-xs">
            <Link to="/c/$session" params={{ session: item.session }}>
              Open session
            </Link>
          </Button>
        )}
        <Button
          type="button"
          size="icon-xs"
          variant="ghost"
          aria-label="Copy link"
          title="Copy link"
          className={item.task ? 'text-fg-tertiary hover:text-foreground' : 'ml-auto text-fg-tertiary hover:text-foreground'}
          onClick={copyLink}
        >
          {copied ? <Check className="size-3.5 text-success" /> : <Link2 className="size-3.5" />}
        </Button>
        {item.task && (
          <Link to="/tasks/$id" params={{ id: item.task_key ?? item.task }} className="ml-auto inline-flex min-w-0 items-center gap-1.5 truncate text-fg-secondary hover:underline">
            {(item.task_key ?? task.data?.key) && (
              <span data-slot="task-key" className="shrink-0 font-mono text-[11px] text-fg-tertiary">
                {item.task_key ?? task.data?.key}
              </span>
            )}
            <span className="truncate">{task.data?.title ?? 'Open task'}</span>
          </Link>
        )}
      </div>
      {asker.status && <p className="text-xs italic text-fg-tertiary">“{asker.status}”</p>}
      {asker.mission && (
        <p className="border-l-2 border-border-subtle pl-3 text-sm text-fg-secondary">{asker.mission}</p>
      )}
    </div>
  )
}

/** The bar fixed under the scroll area (the review screen's pattern): phones get Send / Allow where the thumb is. */
export function ActionBar({ children }: { children: ReactNode }) {
  return (
    <footer data-testid="attention-action-dock" className="shrink-0 border-t border-border-default bg-layer-1">
      <div
        data-testid="attention-action-bar"
        className={cn(
          READING_CONTAINER,
          'flex flex-wrap items-center gap-2 py-2.5 pb-[calc(0.625rem+var(--safe-bottom))] sm:py-3 sm:pb-[calc(0.75rem+var(--safe-bottom))]',
        )}
      >
        {children}
      </div>
    </footer>
  )
}

/** Snooze until 09:00 tomorrow; `onResolved` moves the pane on (101 D11). */
export function SnoozeButton({ item, onResolved, size = 'sm' }: { item: AttentionItem; onResolved: () => void; size?: 'sm' | 'default' }) {
  const act = useInboxActions()
  return (
    <Button
      variant="outline"
      size={size}
      className="border-warning-border bg-warning-bg text-warning hover:bg-warning-bg/80 hover:text-warning"
      disabled={act.snooze.isPending}
      title="Snooze until 09:00 tomorrow"
      onClick={() => void act.snooze.mutateAsync({ id: item.id, until: snoozeUntil('tomorrow') }).then(onResolved, () => undefined)}
    >
      Snooze
    </Button>
  )
}
