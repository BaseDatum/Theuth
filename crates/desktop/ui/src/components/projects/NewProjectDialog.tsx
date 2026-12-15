import { useState } from 'react'
import { ProjectChipPreview, ProjectColorPicker, ProjectIconPicker } from '@/components/sidebar/ProjectStyle'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import type { ProjectColorKey } from '@/lib/project-style'
import type { Project } from '@/rpc/bindings/method.agent.output'
import { MetadataEditor, type Pair, toMetadata } from './MetadataEditor'
import { useCreateProject } from './queries'

/** 223: `New project` — a name (1–128 bytes, the engine normalises it), optional icon, colour, description and metadata. */
export function NewProjectDialog({ open, onOpenChange, onCreated }: { open: boolean; onOpenChange(open: boolean): void; onCreated?(p: Project): void }) {
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [icon, setIcon] = useState<string | undefined>(undefined)
  const [color, setColor] = useState<ProjectColorKey | undefined>(undefined)
  const [pairs, setPairs] = useState<Pair[]>([])
  const create = useCreateProject()
  const reset = () => {
    setName('')
    setDescription('')
    setIcon(undefined)
    setColor(undefined)
    setPairs([])
  }
  const trimmed = name.trim()
  const hasStyle = Boolean(icon || color)
  const submit = () => {
    if (!trimmed) return
    const metadata = toMetadata(pairs)
    create.mutate(
      {
        name: trimmed,
        description: description.trim() || null,
        icon: icon ?? null,
        color: color ?? null,
        metadata: Object.keys(metadata).length ? metadata : null,
      },
      {
        onSuccess: (p) => {
          reset()
          onOpenChange(false)
          onCreated?.(p)
        },
      },
    )
  }
  return (
    <Dialog
      open={open}
      onOpenChange={(o) => {
        if (!o) reset()
        onOpenChange(o)
      }}
    >
      <DialogContent className="p-5 sm:p-6">
        <DialogHeader>
          <DialogTitle>New project</DialogTitle>
          <DialogDescription>Chats, tasks, notes and notebooks join a project by carrying its name.</DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-3"
          onSubmit={(e) => {
            e.preventDefault()
            submit()
          }}
        >
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="new-project-name">Name</Label>
            <Input id="new-project-name" autoFocus dictate={false} maxLength={128} value={name} onChange={(e) => setName(e.target.value)} />
          </div>
          <div className="flex flex-col gap-2 rounded-lg border border-border-subtle bg-layer-1 p-3">
            <div className="flex min-w-0 items-center justify-between gap-2">
              <div className="flex min-w-0 items-center gap-2">
                <span className="shrink-0 text-xs font-medium text-fg-secondary">Preview</span>
                <ProjectChipPreview name={name} icon={icon} color={color} />
              </div>
              {hasStyle && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 shrink-0 px-2 text-xs text-fg-secondary"
                  disabled={create.isPending}
                  onClick={() => {
                    setIcon(undefined)
                    setColor(undefined)
                  }}
                >
                  Clear style
                </Button>
              )}
            </div>
            <div className="flex flex-col gap-1">
              <span className="text-xs font-medium text-fg-secondary">Icon</span>
              <ProjectIconPicker value={icon} color={color} size="md" disabled={create.isPending} onChange={setIcon} />
            </div>
            <div className="flex flex-col gap-1">
              <span className="text-xs font-medium text-fg-secondary">Colour</span>
              <ProjectColorPicker value={color} allowNone size="md" disabled={create.isPending} onChange={setColor} />
            </div>
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="new-project-description">Description</Label>
            <Textarea id="new-project-description" rows={2} value={description} onChange={(e) => setDescription(e.target.value)} />
          </div>
          <div className="flex flex-col gap-1.5">
            <span className="text-sm font-medium">Metadata</span>
            <MetadataEditor value={pairs} onChange={setPairs} disabled={create.isPending} />
          </div>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={!trimmed || create.isPending}>
              Create
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
