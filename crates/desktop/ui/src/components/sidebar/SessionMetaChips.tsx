import { useEffect, useState } from 'react'
import { ProjectIcon } from './ProjectStyle'
import { shortModel } from './harnessGlyph'
import { isHarnessSession } from '@/lib/sessionCaps'
import { cn } from '@/lib/utils'
import { useConnection } from '@/store/connection'

const MINUTE = 60_000
const HOUR = 3_600_000
const DAY = 86_400_000
const WEEK = 7 * DAY

const META_CHIP =
  'inline-flex h-[18px] items-center gap-1 rounded-[4px] border border-border-subtle bg-background/50 px-1.5 text-[10px] leading-[14px] font-normal text-fg-tertiary'

/** Compact label for a session's context / memory mode (`SessionSummary.memory`). */
export function contextModeLabel(memory: string | null | undefined): string {
  if (memory === 'endless') return 'Fractal'
  if (memory === 'log') return 'Log'
  if (memory === 'epochs' || !memory) return 'Epochs'
  return memory
}

/**
 * Compact relative timestamp for sidebar metadata chips:
 * `< 1m` → `"now"`, `< 1h` → `"3m"`, `< 24h` → `"2h"`, `< 7d` → weekday (`"Mon"`),
 * older same year → `"Dec 1"`, older prior year → `"Dec 2025"`. Empty when unparseable.
 */
export function formatRelativeLastActive(iso: string | null | undefined, now = Date.now()): string {
  if (!iso) return ''
  const t = Date.parse(iso)
  if (!Number.isFinite(t)) return ''
  const diff = Math.max(0, now - t)
  if (diff < MINUTE) return 'now'
  if (diff < HOUR) return `${Math.floor(diff / MINUTE)}m`
  if (diff < DAY) return `${Math.floor(diff / HOUR)}h`
  const date = new Date(t)
  if (diff < WEEK) return new Intl.DateTimeFormat('en-US', { weekday: 'short' }).format(date)
  if (date.getFullYear() === new Date(now).getFullYear()) {
    return new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric' }).format(date)
  }
  return new Intl.DateTimeFormat('en-US', { month: 'short', year: 'numeric' }).format(date)
}

/** Pick the session's last-active ISO timestamp from `SessionSummary` fields. */
export function lastActiveIsoFor({
  finishedAt,
  updatedAt,
  created,
  running,
}: {
  finishedAt?: string | null
  updatedAt?: string | null
  created?: string | null
  running?: boolean
}): string | null {
  if (running) return updatedAt || finishedAt || created || null
  return finishedAt || updatedAt || created || null
}

/**
 * Agent or model chip label when a session differs from the default runtime:
 * external ACP harness sessions show their harness name; native sessions show their
 * shortened model only when the engine's `default_model` is known and differs.
 */
export function nonDefaultRuntimeChip({
  agent,
  model,
  harnessModel,
  defaultModel,
}: {
  agent?: string | null
  model?: string | null
  harnessModel?: string | null
  defaultModel?: string | null
}): { label: string; title: string } | null {
  if (isHarnessSession(agent)) {
    const harness = agent.trim()
    const hm = harnessModel?.trim()
    return { label: harness, title: hm ? `${harness} · ${hm}` : harness }
  }
  const m = model?.trim()
  const def = defaultModel?.trim()
  if (!m || !def || m === def) return null
  return { label: shortModel(m) || m, title: m }
}

/** Second row of a pinned or active sidebar session: single-line muted metadata chips. */
export function SessionMetaChips({
  project,
  memory,
  lastActive,
  agent,
  model,
  harnessModel,
}: {
  project: string | null
  memory: string | null | undefined
  lastActive: string | null
  agent?: string | null
  model?: string | null
  harnessModel?: string | null
}) {
  const defaultModel = useConnection((s) => s.info?.default_model)
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), MINUTE)
    return () => clearInterval(id)
  }, [])

  const contextLabel = contextModeLabel(memory)
  const relTime = formatRelativeLastActive(lastActive, now)
  const runtime = nonDefaultRuntimeChip({ agent, model, harnessModel, defaultModel })
  const lastActiveTitle = lastActive && Number.isFinite(Date.parse(lastActive)) ? new Date(Date.parse(lastActive)).toLocaleString() : undefined

  return (
    <div data-session-chips="" className="flex min-w-0 flex-nowrap items-center gap-1 overflow-hidden">
      {project && (
        <span data-chip="project" title={project} className={cn(META_CHIP, 'min-w-0 shrink')}>
          <ProjectIcon project={project} className="size-2.5 shrink-0" />
          <span className="min-w-0 truncate">{project}</span>
        </span>
      )}
      <span data-chip="context" title={`Context mode: ${contextLabel}`} className={cn(META_CHIP, 'shrink-0')}>
        {contextLabel}
      </span>
      {relTime && (
        <span data-chip="last-active" title={lastActiveTitle} className={cn(META_CHIP, 'shrink-0 tabular-nums')}>
          {relTime}
        </span>
      )}
      {runtime && (
        <span data-chip="runtime" title={runtime.title} className={cn(META_CHIP, 'min-w-0 shrink')}>
          <span className="min-w-0 truncate">{runtime.label}</span>
        </span>
      )}
    </div>
  )
}
