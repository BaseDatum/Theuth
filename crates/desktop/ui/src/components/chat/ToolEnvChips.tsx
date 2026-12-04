import { QueryClientContext } from '@tanstack/react-query'
import { useContext } from 'react'
import { useEnvironmentsList, useSessionOwnerEngine } from '@/components/environments/api'
import { ASK_ALL_CHIP_CLASS, EnvColorDot } from '@/components/environments/Badges'
import type { EnvironmentSummary } from '@/components/environments/types'
import { cn } from '@/lib/utils'

/**
 * Extract per-call environment names from a tool call's `args.env` (232 §26.1).
 * Accepts a string (`"acme-prod"`) or string array (`["acme-prod", "k8s-eu"]`).
 * Ignores legacy `{ KEY: "value" }` environment variable maps.
 */
export function extractToolCallEnvs(args: unknown): string[] {
  if (!args || typeof args !== 'object' || Array.isArray(args)) return []
  const raw = (args as Record<string, unknown>).env
  if (typeof raw === 'string') {
    const trimmed = raw.trim()
    return trimmed ? [trimmed] : []
  }
  if (Array.isArray(raw)) {
    const seen = new Set<string>()
    const out: string[] = []
    for (const item of raw) {
      if (typeof item !== 'string') continue
      const trimmed = item.trim()
      if (!trimmed || seen.has(trimmed)) continue
      seen.add(trimmed)
      out.push(trimmed)
    }
    return out
  }
  return []
}

function ToolEnvChipsList({
  envs,
  summaries,
}: {
  envs: readonly string[]
  summaries: readonly EnvironmentSummary[] | undefined
}) {
  const byName = summaries ? new Map(summaries.map((s) => [s.name, s])) : undefined
  return (
    <>
      {envs.map((name) => {
        const summary = byName?.get(name)
        const askAll = summary?.rules === 'ask_all'
        const color = summary?.color ?? 'neutral'
        return (
          <span
            key={name}
            data-tool-env-chip={name}
            data-tool-env-ask-all={askAll ? 'true' : undefined}
            title={summary?.title && summary.title !== name ? `${summary.title} (${name})` : name}
            className={cn(
              'inline-flex shrink-0 items-center gap-1 rounded-full border px-1.5 py-0.5 text-[11px] leading-none font-medium',
              askAll
                ? ASK_ALL_CHIP_CLASS
                : 'border-border-subtle bg-layer-1 text-fg-secondary',
            )}
          >
            <EnvColorDot color={color} className="size-1.5" />
            <span className="max-w-[140px] truncate">{name}</span>
          </span>
        )
      })}
    </>
  )
}

function ToolEnvChipsWithLookup({
  envs,
  session,
}: {
  envs: readonly string[]
  session?: string
}) {
  const ownerEngine = useSessionOwnerEngine(session)
  const list = useEnvironmentsList(true, ownerEngine)
  return <ToolEnvChipsList envs={envs} summaries={list.data} />
}

/**
 * Compact chips on a tool-call header showing which environment(s) the call uses (232 §26).
 * Renders nothing when `envs` is empty. Falls back gracefully when rendered outside a QueryClientProvider.
 */
export function ToolEnvChips({
  envs,
  session,
}: {
  envs: readonly string[]
  session?: string
}) {
  const hasQueryClient = Boolean(useContext(QueryClientContext))
  if (envs.length === 0) return null
  if (!hasQueryClient) return <ToolEnvChipsList envs={envs} summaries={undefined} />
  return <ToolEnvChipsWithLookup envs={envs} session={session} />
}
