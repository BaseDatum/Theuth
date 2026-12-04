import { Link } from '@tanstack/react-router'
import { Check, Clock, ExternalLink, Layers, Power, X } from 'lucide-react'
import { useMemo } from 'react'
import { ToolSpinner } from '@/components/chat/Indicators'
import { usePickedMachine } from '@/components/settings/machine-target'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import type { Entry } from '@/store/sessions'
import { useEnvironmentsList, useSessionOwnerEngine } from './api'
import { ASK_ALL_BAND_CLASS, EnvColorDot, EnvFenceBadge, EnvRulesBadge, EnvSandboxedBadge } from './Badges'
import {
  formatEnvRequestAllowLabel,
  parseEnvRequestArgs,
  parseEnvRequestResult,
  summarizePrimitiveCounts,
} from './helpers'
import type { EnvironmentSummary } from './types'

type Tool = Extract<Entry, { kind: 'tool' }>

/**
 * 232 §8 & mock §4: Human-only approval card for `env_request` (and `env.activate`) calls.
 * One-press `'Turn on <env> · <auto_off>'` / `'Not now'` replaces the generic JSON dump.
 */
export function EnvRequestApproval({
  args,
  session,
  busy,
  decide,
}: {
  args: unknown
  session?: string | null
  busy: boolean
  decide: (d: 'allow' | 'deny') => void
}) {
  const ownerEngine = useSessionOwnerEngine(session ?? null)
  const parsed = useMemo(() => parseEnvRequestArgs(args), [args])
  const list = useEnvironmentsList(parsed.names.length > 0, ownerEngine)
  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  const rows = useMemo(() => {
    const byName = new Map((list.data ?? []).map((e) => [e.name, e]))
    return parsed.names.map((name): { name: string; summary: EnvironmentSummary | null } => ({
      name,
      summary: byName.get(name) ?? null,
    }))
  }, [list.data, parsed.names])

  const matchedSummaries = useMemo(
    () => rows.map((r) => r.summary).filter((s): s is EnvironmentSummary => s !== null),
    [rows],
  )
  const anyAskAll = matchedSummaries.some((s) => s.rules === 'ask_all')
  const allowLabel = useMemo(
    () => formatEnvRequestAllowLabel(parsed.names, matchedSummaries),
    [parsed.names, matchedSummaries],
  )
  const primaryTitle =
    rows.length === 1
      ? rows[0]?.summary?.title ?? rows[0]?.name ?? 'environment'
      : rows.length > 1
        ? `${rows.length} environments`
        : 'environment'

  return (
    <div
      data-env-request-approval={parsed.names.join(',') || undefined}
      className={cn(
        'my-2 overflow-hidden rounded-xl border bg-layer-1 text-sm',
        anyAskAll
          ? 'border-orange-600/70 dark:border-orange-500/70'
          : 'border-border-strong',
      )}
    >
      <div
        className={cn(
          'flex flex-wrap items-center gap-2 border-b px-4 py-2 text-xs font-semibold',
          anyAskAll
            ? ASK_ALL_BAND_CLASS
            : 'border-border-subtle bg-layer-2/50 text-foreground',
        )}
      >
        <Layers className="size-3.5 shrink-0" />
        <span>Request to turn on {primaryTitle}</span>
        <Badge
          variant="outline"
          className={cn(
            'ml-auto text-[10px] font-medium',
            anyAskAll
              ? 'border-orange-600/50 text-orange-900 dark:text-orange-200'
              : 'border-border-strong text-fg-secondary',
          )}
        >
          human only
        </Badge>
      </div>

      <div className="flex flex-col gap-2.5 px-4 py-3">
        {parsed.reason && (
          <p className="text-xs leading-relaxed text-fg-secondary">{parsed.reason}</p>
        )}

        {rows.length > 0 && (
          <ul className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1/60">
            {rows.map(({ name, summary }) => (
              <li key={name} className="flex flex-wrap items-center gap-2 px-3 py-2 text-xs">
                <EnvColorDot color={summary?.color ?? 'neutral'} className="size-2.5" />
                <Link
                  to="/vault/environments/$name"
                  params={{ name }}
                  onClick={selectOwnerMachine}
                  className="font-medium text-foreground hover:underline"
                >
                  {summary?.title ?? name}
                </Link>
                {summary && summary.title !== name && (
                  <span className="font-mono text-[10px] text-fg-tertiary">{name}</span>
                )}
                {summary && (
                  <>
                    <EnvSandboxedBadge guard={summary.guard} />
                    <EnvRulesBadge rules={summary.rules} />
                    <EnvFenceBadge fence={summary.fence} />
                  </>
                )}
                {summary?.auto_off && (
                  <span className="inline-flex items-center gap-1 text-[11px] text-fg-secondary">
                    <Clock className="size-3" />
                    auto-off {summary.auto_off}
                  </span>
                )}
                {summary && (
                  <span className="ml-auto text-[11px] text-fg-tertiary">
                    {summarizePrimitiveCounts(summary.primitive_counts)}
                  </span>
                )}
              </li>
            ))}
          </ul>
        )}

        <p className="text-[11px] text-fg-tertiary">
          Only you can turn an environment on — not the agent or your double.
        </p>

        <div className="flex flex-wrap items-center gap-2 pt-0.5">
          <Button
            size="sm"
            className={cn(
              'pointer-coarse:h-11 pointer-coarse:flex-1',
              anyAskAll && 'bg-orange-600 text-white hover:bg-orange-700',
            )}
            disabled={busy}
            onClick={() => decide('allow')}
          >
            <Power className="size-3.5" />
            {allowLabel}
          </Button>
          <Button
            size="sm"
            variant="outline"
            className="pointer-coarse:h-11 pointer-coarse:flex-1"
            disabled={busy}
            onClick={() => decide('deny')}
          >
            Not now
          </Button>
        </div>
      </div>
    </div>
  )
}

/**
 * 232 §8 & mock §4: Transcript tool card for `env_request` calls (`MessageTool.tsx`).
 * Replaces the generic JSON `PlainTool` dump with a concise activation summary.
 */
export function EnvRequestCard({
  tool,
  session,
}: {
  tool: Tool
  session: string
  readOnly?: boolean
}) {
  const ownerEngine = useSessionOwnerEngine(session)
  const running = !tool.interrupted && (tool.pending || !tool.result)
  const failed = tool.result?.isError === true

  const receipt = useMemo(
    () => parseEnvRequestResult(tool.args, tool.result?.output),
    [tool.args, tool.result?.output],
  )
  const list = useEnvironmentsList(receipt.names.length > 0, ownerEngine)
  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  const rows = useMemo(() => {
    const byName = new Map((list.data ?? []).map((e) => [e.name, e]))
    return receipt.names.map((name) => ({
      name,
      summary: byName.get(name) ?? null,
    }))
  }, [list.data, receipt.names])

  const activatedSet = useMemo(() => new Set(receipt.activated), [receipt.activated])
  const deniedSet = useMemo(() => new Set(receipt.denied), [receipt.denied])
  const allActivated = !failed && !running && receipt.activated.length > 0 && receipt.denied.length === 0
  const declined =
    !running &&
    (failed || (receipt.denied.length > 0 && receipt.activated.length === 0))
  const firstName = rows[0]?.name

  const heading =
    rows.length === 1
      ? rows[0]?.summary?.title ?? rows[0]?.name ?? 'environment'
      : rows.length > 1
        ? `${rows.length} environments`
        : 'environment'

  return (
    <div
      data-env-request-card={receipt.names.join(',') || undefined}
      className="my-2 min-w-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1 text-sm"
    >
      <div className="flex flex-wrap items-center gap-2 border-b border-border-subtle px-3.5 py-2.5">
        <Layers className="size-4 shrink-0 text-fg-secondary" />
        <span className="font-medium text-foreground">
          {running
            ? `Requesting ${heading}`
            : allActivated
              ? `Turned on ${heading}`
              : declined
                ? `Not turned on: ${heading}`
                : `Environment request: ${heading}`}
        </span>
        {running && <ToolSpinner />}
        <div className="ml-auto flex items-center gap-1.5">
          {running ? (
            <Badge variant="outline" className="text-[11px] font-normal text-fg-secondary">
              awaiting approval
            </Badge>
          ) : allActivated ? (
            <Badge variant="outline" className="border-success-border bg-success-bg text-[11px] font-medium text-success">
              turned on
            </Badge>
          ) : declined ? (
            <Badge variant="outline" className="border-danger-border bg-danger-bg text-[11px] font-medium text-danger">
              {failed ? 'declined' : 'not turned on'}
            </Badge>
          ) : (
            <Badge variant="outline" className="text-[11px] font-normal text-fg-secondary">
              partial
            </Badge>
          )}
        </div>
      </div>

      {receipt.reason && (
        <p className="border-b border-border-subtle px-3.5 py-2 text-xs text-fg-secondary">
          {receipt.reason}
        </p>
      )}

      {rows.length > 0 && (
        <ul className="divide-y divide-border-subtle border-b border-border-subtle">
          {rows.map(({ name, summary }) => {
            const wasActivated = activatedSet.has(name)
            const wasDenied = deniedSet.has(name) || failed
            return (
              <li key={name} className="flex flex-wrap items-center gap-2 px-3.5 py-2 text-xs">
                <EnvColorDot color={summary?.color ?? 'neutral'} />
                <Link
                  to="/vault/environments/$name"
                  params={{ name }}
                  onClick={selectOwnerMachine}
                  className="font-medium text-foreground hover:underline"
                >
                  {summary?.title ?? name}
                </Link>
                {summary && (
                  <>
                    <EnvSandboxedBadge guard={summary.guard} />
                    <EnvRulesBadge rules={summary.rules} />
                    <EnvFenceBadge fence={summary.fence} />
                  </>
                )}
                {summary?.auto_off && (
                  <span className="inline-flex items-center gap-1 text-[11px] text-fg-secondary">
                    <Clock className="size-3" />
                    {summary.auto_off}
                  </span>
                )}
                <span className="ml-auto inline-flex items-center gap-1 text-[11px]">
                  {wasActivated ? (
                    <span className="inline-flex items-center gap-1 font-medium text-success">
                      <Check className="size-3" /> on
                    </span>
                  ) : wasDenied ? (
                    <span className="inline-flex items-center gap-1 font-medium text-danger">
                      <X className="size-3" /> not now
                    </span>
                  ) : null}
                </span>
              </li>
            )
          })}
        </ul>
      )}

      {failed && tool.result?.output && (
        <div className="border-b border-border-subtle px-3.5 py-2 font-mono text-xs text-danger wrap-anywhere whitespace-pre-wrap">
          {tool.result.output}
        </div>
      )}

      <div className="flex flex-wrap items-center gap-2 px-3.5 py-2">
        {firstName && (
          <Button size="sm" variant="outline" asChild>
            <Link to="/vault/environments/$name" params={{ name: firstName }} onClick={selectOwnerMachine}>
              <ExternalLink className="size-3" /> Inspect
            </Link>
          </Button>
        )}
        <span className="ml-auto text-[11px] text-fg-tertiary">agent: env_request</span>
      </div>
    </div>
  )
}
