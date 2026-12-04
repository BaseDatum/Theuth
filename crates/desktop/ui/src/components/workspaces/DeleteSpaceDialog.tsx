import { useState } from 'react'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { deleteSpace, MAIN_ID, useSpaces } from '@/lib/lens'
import { notify } from '@/lib/notify'
import type { RpcCaller } from '@/lib/workspaces-api'

/** Confirmation dialog for deleting a Space (removes the space only; nothing inside it is deleted). */
export function DeleteSpaceDialog({
  spaceId,
  open,
  onOpenChange,
  onDeleted,
  caller,
}: {
  spaceId: string | null
  open: boolean
  onOpenChange(open: boolean): void
  onDeleted?(wasActive: boolean): void
  caller?: RpcCaller | null
}) {
  const { spaces, activeId } = useSpaces()
  const space = spaceId ? spaces.find((s) => s.id === spaceId) ?? null : null
  const [busy, setBusy] = useState(false)

  if (!space || space.id === MAIN_ID) return null

  const confirm = async () => {
    setBusy(true)
    const wasActive = activeId === space.id
    try {
      const ok = await deleteSpace(space.id, caller)
      onOpenChange(false)
      if (ok) onDeleted?.(wasActive)
    } catch (err) {
      notify.error(err instanceof Error ? err.message : String(err))
    } finally {
      setBusy(false)
    }
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent data-delete-space-dialog="" className="max-w-sm rounded-xl p-5">
        <DialogHeader>
          <DialogTitle className="text-sm font-semibold">Delete “{space.name}”?</DialogTitle>
          <DialogDescription className="text-xs text-fg-secondary">
            This removes the space only; nothing in it is deleted.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter className="pt-1">
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button type="button" variant="destructive" size="sm" disabled={busy} onClick={() => void confirm()}>
            Delete space
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
