import { Link } from '@tanstack/react-router'
import { Layers } from 'lucide-react'
import { useMemo, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { cn } from '@/lib/utils'
import {
  isEnvUnsupported,
  useEnvironmentsList,
  useEnvironmentsSupport,
  useInvalidateEnvironments,
  useOptionalEnvironmentsApi,
  useProjectEnvironments,
  useProjectEnvironmentsSupport,
} from './api'
import { EnvColorDot, EnvFenceBadge, EnvRulesBadge, EnvSandboxedBadge } from './Badges'
import type { ProjectEnvMode } from './types'

type PickerState = 'off' | ProjectEnvMode

/**
 * 232 §21.2, §22 & §23.2: Default environments picker for a project (`/projects/$name`).
 * Allows setting each approved environment to `off`, `available` (pinned one-tap chip), or `on`
 * (turned on automatically in every new chat in this project).
 */
export function ProjectEnvironmentsSection({ project }: { project: string }) {
  const envsSupported = useEnvironmentsSupport()
  const projEnvsSupported = useProjectEnvironmentsSupport()
  const api = useOptionalEnvironmentsApi()
  const invalidate = useInvalidateEnvironments()

  const enabled = envsSupported && projEnvsSupported && api !== null
  const list = useEnvironmentsList(enabled)
  const projEnvs = useProjectEnvironments(project, enabled)

  const [busyEnv, setBusyEnv] = useState<string | null>(null)

  const modeMap = useMemo(() => {
    const m = new Map<string, ProjectEnvMode>()
    for (const row of projEnvs.data?.environments ?? []) {
      m.set(row.env, row.mode)
    }
    return m
  }, [projEnvs.data])

  if (!enabled) return null
  if (projEnvs.isError && isEnvUnsupported(projEnvs.error)) return null
  if (list.isError && isEnvUnsupported(list.error)) return null

  const approved = (list.data ?? []).filter(
    (e) => e.status === 'approved' && !e.archived,
  )

  const setMode = async (envName: string, next: PickerState) => {
    setBusyEnv(envName)
    try {
      if (next === 'off') {
        await api.set_project_environments(project, envName, false)
      } else {
        await api.set_project_environments(project, envName, true, next)
      }
      invalidate(envName, undefined, project)
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setBusyEnv(null)
    }
  }

  const configuredCount = modeMap.size

  return (
    <section aria-label="Default environments" className="flex flex-col gap-2">
      <h2 className="flex items-center gap-2 text-sm font-semibold [&>svg]:size-4 [&>svg]:text-fg-tertiary">
        <Layers />
        Default environments
        <span className="font-normal text-fg-tertiary">{configuredCount}</span>
      </h2>
      <p className="text-xs text-fg-secondary">
        <strong>On</strong> activates automatically in every new chat in this project.{' '}
        <strong>Available</strong> pins the environment at the top of the + Environments sheet as a one-tap chip.
      </p>

      {(list.isPending || projEnvs.isPending) && (
        <p className="text-xs text-fg-tertiary">Loading environments…</p>
      )}

      {!list.isPending && !projEnvs.isPending && approved.length === 0 && (
        <p className="text-xs text-fg-tertiary">
          No approved environments yet. Create and approve one in{' '}
          <Link to="/vault/environments" className="text-fg-accent hover:underline">
            Vault › Environments
          </Link>
          .
        </p>
      )}

      {approved.length > 0 && (
        <ul className="divide-y divide-border-subtle overflow-hidden rounded-xl border border-border-subtle bg-layer-1/40">
          {approved.map((env) => {
            const current: PickerState = modeMap.get(env.name) ?? 'off'
            const isBusy = busyEnv === env.name
            return (
              <li key={env.name} className="flex flex-wrap items-center justify-between gap-3 px-3 py-2.5">
                <div className="flex min-w-0 flex-1 items-center gap-2">
                  <EnvColorDot color={env.color} className="size-2.5" />
                  <Link
                    to="/vault/environments/$name"
                    params={{ name: env.name }}
                    className="truncate text-sm font-medium text-foreground hover:underline"
                  >
                    {env.title}
                  </Link>
                  <EnvSandboxedBadge guard={env.guard} />
                  <EnvRulesBadge rules={env.rules} />
                  <EnvFenceBadge fence={env.fence} />
                </div>

                <div
                  role="group"
                  aria-label={`Default mode for ${env.title}`}
                  className="inline-flex overflow-hidden rounded-lg border border-border-subtle bg-layer-1"
                >
                  {(
                    [
                      { id: 'off', label: 'Off' },
                      { id: 'available', label: 'Available' },
                      { id: 'on', label: 'On' },
                    ] as const
                  ).map((opt) => {
                    const active = current === opt.id
                    return (
                      <button
                        key={opt.id}
                        type="button"
                        disabled={isBusy}
                        aria-pressed={active}
                        onClick={() => !active && void setMode(env.name, opt.id)}
                        className={cn(
                          'border-r border-border-subtle px-2.5 py-1 text-xs font-medium transition-colors last:border-r-0 disabled:opacity-50',
                          active
                            ? opt.id === 'on'
                              ? 'bg-foreground text-background'
                              : opt.id === 'available'
                                ? 'bg-info-bg text-info'
                                : 'bg-layer-2 text-foreground'
                            : 'text-fg-secondary hover:bg-layer-2/60 hover:text-foreground',
                        )}
                      >
                        {opt.label}
                      </button>
                    )
                  })}
                </div>
              </li>
            )
          })}
        </ul>
      )}
    </section>
  )
}
