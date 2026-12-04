import { QueryClientContext } from '@tanstack/react-query'
import { useContext, useEffect, useMemo, useState } from 'react'
import type { EnvironmentSummary } from '@/components/environments/types'
import { projectsKey } from '@/components/projects/list'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { archiveSpace, MAIN_ID, soleProjectsOfSpace, useSpaces } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { queryKeys } from '@/lib/rpc'
import type { RpcCaller, WorkspaceEnvironments } from '@/lib/workspaces-api'
import { useConnection } from '@/store/connection'
import type { Project } from '@/rpc/bindings/method.agent.output'

export type SoleEnvironmentOffer = {
  name: string
  title: string
  activeSessions: number
}

/**
 * Compute non-archived environments attached ONLY to `targetSpaceEnvs` and not to any other active space.
 */
export function soleEnvironmentsOfSpace(
  targetSpaceEnvs: readonly string[],
  otherActiveSpaceEnvs: readonly (readonly string[])[],
  allEnvs: readonly EnvironmentSummary[],
): SoleEnvironmentOffer[] {
  const shared = new Set<string>()
  for (const list of otherActiveSpaceEnvs) {
    for (const name of list) shared.add(name)
  }
  const byName = new Map(allEnvs.map((e) => [e.name, e]))
  const out: SoleEnvironmentOffer[] = []
  const seen = new Set<string>()
  for (const name of targetSpaceEnvs) {
    if (seen.has(name) || shared.has(name)) continue
    seen.add(name)
    const meta = byName.get(name)
    if (!meta || meta.archived || meta.status === 'archived') continue
    out.push({
      name,
      title: meta.title || name,
      activeSessions: meta.active_sessions.length,
    })
  }
  return out
}

/**
 * Confirmation dialog for archiving a Space: offers checkboxes for projects belonging ONLY to this space
 * (`projects_only_here`, checked by default) and environments attached ONLY to this space (opt-in,
 * since archiving an environment pauses live sessions fail-closed per 232 §21.3 / 233 §6.1).
 */
export function ArchiveSpaceDialog({
  spaceId,
  open,
  onOpenChange,
  onArchived,
  caller,
  archiveProject,
  archiveEnvironment,
}: {
  spaceId: string | null
  open: boolean
  onOpenChange(open: boolean): void
  onArchived?(wasActive: boolean): void
  caller?: RpcCaller | null
  /** Optional override for unit tests; defaults to `api.project_update(name, null, 'archived', null, null, null)`. */
  archiveProject?(projectName: string): Promise<unknown>
  /** Optional override for unit tests; defaults to `client.call('archive_environment', [envName])`. */
  archiveEnvironment?(envName: string): Promise<unknown>
}) {
  const qc = useContext(QueryClientContext)
  const { spaces, activeId } = useSpaces()
  const space = spaceId ? spaces.find((s) => s.id === spaceId) ?? null : null

  const soleProjects = useMemo(() => {
    if (!space || space.id === MAIN_ID) return []
    const cachedProjects = qc?.getQueryData<Project[]>(projectsKey)
    const archivedSet = new Set((cachedProjects ?? []).filter((p) => p.status === 'archived').map((p) => p.name))
    return soleProjectsOfSpace(spaces, space.id).filter((p) => !archivedSet.has(p))
  }, [spaces, space, qc])

  const [soleEnvs, setSoleEnvs] = useState<SoleEnvironmentOffer[]>([])
  const [checked, setChecked] = useState<Record<string, boolean>>({})
  const [checkedEnvs, setCheckedEnvs] = useState<Record<string, boolean>>({})
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!open) return
    // Default ON for every sole project.
    const next: Record<string, boolean> = {}
    for (const p of soleProjects) next[p] = true
    setChecked(next)
  }, [open, soleProjects])

  useEffect(() => {
    if (!open || !space || space.id === MAIN_ID) {
      setSoleEnvs([])
      setCheckedEnvs({})
      return
    }
    const rpc: RpcCaller | null = caller ?? useConnection.getState().client
    if (!rpc || typeof rpc.call !== 'function') {
      setSoleEnvs([])
      setCheckedEnvs({})
      return
    }
    let cancelled = false
    const otherActive = spaces.filter((s) => s.id !== MAIN_ID && s.id !== space.id && s.status !== 'archived')
    void (async () => {
      try {
        const [allEnvs, targetWs, ...otherWs] = await Promise.all([
          rpc.call<EnvironmentSummary[]>('list_environments', []),
          rpc.call<WorkspaceEnvironments>('get_workspace_environments', [space.id]),
          ...otherActive.map((s) =>
            rpc.call<WorkspaceEnvironments>('get_workspace_environments', [s.id]).catch(() => null),
          ),
        ])
        if (cancelled) return
        if (!Array.isArray(allEnvs) || !Array.isArray(targetWs?.environments)) {
          setSoleEnvs([])
          setCheckedEnvs({})
          return
        }
        const targetNames = targetWs.environments.map((e) => e.env)
        const otherNames = otherWs.map((w) => (Array.isArray(w?.environments) ? w.environments.map((e) => e.env) : []))
        const offers = soleEnvironmentsOfSpace(targetNames, otherNames, allEnvs)
        setSoleEnvs(offers)
        const nextEnvs: Record<string, boolean> = {}
        for (const e of offers) nextEnvs[e.name] = false
        setCheckedEnvs(nextEnvs)
      } catch {
        if (!cancelled) {
          setSoleEnvs([])
          setCheckedEnvs({})
        }
      }
    })()
    return () => {
      cancelled = true
    }
  }, [open, space, spaces, caller])

  if (!space || space.id === MAIN_ID) return null

  const confirm = async () => {
    setBusy(true)
    const wasActive = activeId === space.id
    try {
      const res = await archiveSpace(space.id, caller)
      const toArchive = res.projects_only_here.filter((p) => checked[p] === true)
      const api = useConnection.getState().api
      const rpc: RpcCaller | null = caller ?? useConnection.getState().client
      for (const proj of toArchive) {
        try {
          if (archiveProject) {
            await archiveProject(proj)
          } else if (api && typeof api.project_update === 'function') {
            await api.project_update(proj, null, 'archived', null, null, null)
          }
        } catch (err) {
          notify.error(err instanceof Error ? err.message : String(err))
        }
      }
      const envsToArchive = soleEnvs.filter((e) => checkedEnvs[e.name] === true).map((e) => e.name)
      for (const envName of envsToArchive) {
        try {
          if (archiveEnvironment) {
            await archiveEnvironment(envName)
          } else if (rpc && typeof rpc.call === 'function') {
            await rpc.call('archive_environment', [envName])
          }
        } catch (err) {
          notify.error(err instanceof Error ? err.message : String(err))
        }
      }
      if (toArchive.length > 0 && qc) {
        void qc.invalidateQueries({ queryKey: projectsKey })
        void qc.invalidateQueries({ queryKey: queryKeys.projectStyles })
      }
      if (envsToArchive.length > 0 && qc) {
        void qc.invalidateQueries({ queryKey: queryKeys.environments })
      }
      onOpenChange(false)
      onArchived?.(wasActive)
    } catch (err) {
      notify.error(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent data-archive-space-dialog="" className="max-w-sm rounded-xl p-5">
        <DialogHeader>
          <DialogTitle className="text-sm font-semibold">Archive “{space.name}”?</DialogTitle>
          <DialogDescription className="text-xs text-fg-secondary">
            Archive “{space.name}”? The space leaves ⌘1–9 and moves to Archived. Nothing is deleted and nothing stops running.
          </DialogDescription>
        </DialogHeader>

        {soleProjects.length > 0 && (
          <div className="flex flex-col gap-1.5 rounded-lg border border-border bg-surface-muted/50 p-2.5">
            <div className="text-xs font-medium text-fg-secondary">
              Also archive projects used only by {space.name}:
            </div>
            <ul className="flex flex-col gap-1">
              {soleProjects.map((proj) => (
                <li key={proj}>
                  <label className="flex cursor-pointer items-center gap-2 text-xs text-fg-primary">
                    <input
                      type="checkbox"
                      checked={checked[proj] ?? true}
                      disabled={busy}
                      onChange={(e) => setChecked((prev) => ({ ...prev, [proj]: e.target.checked }))}
                      className="size-3.5 rounded border-border accent-primary"
                    />
                    <span className="truncate">{proj}</span>
                  </label>
                </li>
              ))}
            </ul>
          </div>
        )}

        {soleEnvs.length > 0 && (
          <div
            data-archive-space-envs=""
            className="flex flex-col gap-1.5 rounded-lg border border-border bg-surface-muted/50 p-2.5"
          >
            <div className="text-xs font-medium text-fg-secondary">
              Also archive environments used only by {space.name}:
            </div>
            <ul className="flex flex-col gap-1">
              {soleEnvs.map((env) => (
                <li key={env.name}>
                  <label className="flex cursor-pointer items-center gap-2 text-xs text-fg-primary">
                    <input
                      type="checkbox"
                      data-archive-env={env.name}
                      checked={checkedEnvs[env.name] ?? false}
                      disabled={busy}
                      onChange={(e) => setCheckedEnvs((prev) => ({ ...prev, [env.name]: e.target.checked }))}
                      className="size-3.5 rounded border-border accent-primary"
                    />
                    <span className="truncate">{env.title}</span>
                    {env.activeSessions > 0 && (
                      <span className="ml-auto shrink-0 text-[10px] text-fg-tertiary">
                        pauses {env.activeSessions} active
                      </span>
                    )}
                  </label>
                </li>
              ))}
            </ul>
          </div>
        )}

        <DialogFooter className="pt-1">
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button type="button" size="sm" disabled={busy} onClick={() => void confirm()}>
            Archive
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
