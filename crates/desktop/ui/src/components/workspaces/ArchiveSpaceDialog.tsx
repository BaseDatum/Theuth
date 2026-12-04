import { QueryClientContext } from '@tanstack/react-query'
import { useContext, useEffect, useMemo, useState } from 'react'
import { projectsKey } from '@/components/projects/list'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { archiveSpace, MAIN_ID, soleProjectsOfSpace, useSpaces } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { queryKeys } from '@/lib/rpc'
import type { RpcCaller } from '@/lib/workspaces-api'
import { useConnection } from '@/store/connection'
import type { Project } from '@/rpc/bindings/method.agent.output'

/**
 * Confirmation dialog for archiving a Space: offers checkboxes for projects belonging ONLY to this space
 * (`projects_only_here`, checked by default) and archives the checked projects via `project_update` after archiving.
 */
export function ArchiveSpaceDialog({
  spaceId,
  open,
  onOpenChange,
  onArchived,
  caller,
  archiveProject,
}: {
  spaceId: string | null
  open: boolean
  onOpenChange(open: boolean): void
  onArchived?(wasActive: boolean): void
  caller?: RpcCaller | null
  /** Optional override for unit tests; defaults to `api.project_update(name, null, 'archived', null, null, null)`. */
  archiveProject?(projectName: string): Promise<unknown>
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

  const [checked, setChecked] = useState<Record<string, boolean>>({})
  const [busy, setBusy] = useState(false)

  useEffect(() => {
    if (!open) return
    // Default ON for every sole project.
    const next: Record<string, boolean> = {}
    for (const p of soleProjects) next[p] = true
    setChecked(next)
  }, [open, soleProjects])

  if (!space || space.id === MAIN_ID) return null

  const confirm = async () => {
    setBusy(true)
    const wasActive = activeId === space.id
    try {
      const res = await archiveSpace(space.id, caller)
      const toArchive = res.projects_only_here.filter((p) => checked[p] === true)
      const api = useConnection.getState().api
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
      if (toArchive.length > 0 && qc) {
        void qc.invalidateQueries({ queryKey: projectsKey })
        void qc.invalidateQueries({ queryKey: queryKeys.projectStyles })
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
