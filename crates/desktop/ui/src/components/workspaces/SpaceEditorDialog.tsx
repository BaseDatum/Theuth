import { Archive, Trash2 } from 'lucide-react'
import { type FormEvent, useEffect, useState } from 'react'
import { ProjectColorPicker } from '@/components/sidebar/ProjectStyle'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { MAIN_ID, setSpaceProjects, updateSpace } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { usePanes } from '@/lib/panes'
import type { RpcCaller } from '@/lib/workspaces-api'
import type { Project } from '@/rpc/bindings/method.agent.output'
import { ProjectMultiSelect } from './ProjectMultiSelect'
import { SpaceEnvironmentsSection } from './SpaceEnvironmentsSection'
import { SpaceIconPicker } from './SpaceIconPicker'

/** Full Space editor: rename, colour/icon (project palette), project multi-select with "also in" badges, and environments. */
export function SpaceEditorDialog({
  spaceId,
  open,
  onOpenChange,
  onRequestArchive,
  onRequestDelete,
  projects,
  caller,
}: {
  spaceId: string | null
  open: boolean
  onOpenChange(open: boolean): void
  onRequestArchive?(spaceId: string): void
  onRequestDelete?(spaceId: string): void
  projects?: readonly Project[]
  caller?: RpcCaller | null
}) {
  const space = usePanes((s) => (spaceId ? s.workspaces.find((w) => w.id === spaceId) ?? null : null))
  const [name, setName] = useState('')
  const [color, setColor] = useState<string | undefined>(undefined)
  const [icon, setIcon] = useState<string | undefined>(undefined)
  const [saving, setSaving] = useState(false)

  useEffect(() => {
    if (!open || !space) return
    setName(space.name)
    setColor(space.color)
    setIcon(space.icon)
  }, [open, space?.id]) // eslint-disable-line react-hooks/exhaustive-deps

  if (!space || space.id === MAIN_ID) return null

  const currentProjects = space.projects ?? []

  const handleSave = async (e: FormEvent) => {
    e.preventDefault()
    const trimmed = name.trim()
    if (!trimmed) return
    setSaving(true)
    try {
      await updateSpace(
        space.id,
        {
          name: trimmed,
          color: color ?? null,
          icon: icon ?? null,
        },
        caller,
      )
      onOpenChange(false)
    } catch (err) {
      notify.error(err instanceof Error ? err.message : String(err))
    } finally {
      setSaving(false)
    }
  }

  const handleToggleProject = (projectName: string, nextChecked: boolean) => {
    void setSpaceProjects(
      space.id,
      nextChecked ? { add: [projectName] } : { remove: [projectName] },
      caller,
    ).catch((err) => notify.error(err instanceof Error ? err.message : String(err)))
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        data-space-editor=""
        className="max-h-[85vh] max-w-md overflow-y-auto rounded-xl p-5"
      >
        <DialogHeader>
          <DialogTitle className="text-sm font-semibold">Edit space</DialogTitle>
          <DialogDescription className="text-xs text-fg-secondary">
            Choose which projects and default environments belong to {space.name}.
          </DialogDescription>
        </DialogHeader>

        <form onSubmit={(e) => void handleSave(e)} className="flex flex-col gap-4">
          <div className="flex flex-col gap-1.5">
            <label htmlFor="edit-space-name" className="text-xs font-medium text-fg-secondary">
              Name
            </label>
            <Input
              id="edit-space-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              disabled={saving}
            />
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-fg-secondary">Colour</span>
            <ProjectColorPicker value={color} allowNone size="md" disabled={saving} onChange={setColor} />
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-fg-secondary">Icon</span>
            <SpaceIconPicker value={icon} disabled={saving} onChange={setIcon} />
          </div>

          <div className="flex flex-col gap-1.5">
            <span className="text-xs font-medium text-fg-secondary">Projects</span>
            <p className="text-[11px] text-fg-tertiary">
              Checked projects belong to this space. Uncheck to remove one.
            </p>
            <ProjectMultiSelect
              selected={currentProjects}
              spaceId={space.id}
              projects={projects}
              onToggle={handleToggleProject}
            />
          </div>

          <SpaceEnvironmentsSection
            spaceId={space.id}
            initial={space.environments}
            caller={caller}
          />

          <DialogFooter className="flex-wrap items-center justify-between gap-2 pt-2 sm:justify-between">
            <div className="flex items-center gap-1.5">
              {space.status !== 'archived' && onRequestArchive && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={() => {
                    onOpenChange(false)
                    onRequestArchive(space.id)
                  }}
                >
                  <Archive className="size-3.5" /> Archive…
                </Button>
              )}
              {onRequestDelete && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="text-danger hover:text-danger"
                  onClick={() => {
                    onOpenChange(false)
                    onRequestDelete(space.id)
                  }}
                >
                  <Trash2 className="size-3.5" /> Delete…
                </Button>
              )}
            </div>
            <div className="flex items-center gap-1.5">
              <Button type="button" variant="outline" size="sm" onClick={() => onOpenChange(false)}>
                Cancel
              </Button>
              <Button type="submit" size="sm" disabled={saving || !name.trim()}>
                Save
              </Button>
            </div>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
