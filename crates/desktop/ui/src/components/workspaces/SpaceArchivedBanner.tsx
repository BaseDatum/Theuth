import { Archive, RotateCcw } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { MAIN_ID, restoreSpace, switchSpace, useSpacesUi } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { usePanes } from '@/lib/panes'

/**
 * Shown when the currently active space was archived remotely on another device: keeps the user in place until
 * they switch away or restore it (233 §9.3).
 */
export function SpaceArchivedBanner({
  onSwitchToMain,
}: {
  onSwitchToMain?(): void
}) {
  const remoteArchived = useSpacesUi((s) => s.remoteArchivedSpace)
  const activeId = usePanes((s) => s.activeWorkspaceId)
  const activeRec = usePanes((s) => s.workspaces.find((w) => w.id === s.activeWorkspaceId))

  const visible =
    (remoteArchived && remoteArchived.id === activeId) ||
    (activeId !== MAIN_ID && activeRec?.status === 'archived')

  if (!visible || !activeRec) return null

  return (
    <div
      role="status"
      data-space-archived-banner=""
      className="fixed top-2 left-1/2 z-50 flex max-w-[calc(100%-2rem)] -translate-x-1/2 items-center gap-2 rounded-lg border border-border bg-popover/95 px-3 py-1.5 text-xs text-popover-foreground shadow-md backdrop-blur-sm"
    >
      <Archive className="size-3.5 shrink-0 text-fg-tertiary" aria-hidden />
      <span className="truncate">
        <strong className="font-medium">{activeRec.name}</strong> is archived
      </span>
      <div className="ml-1 flex shrink-0 items-center gap-1">
        <Button
          type="button"
          variant="outline"
          size="sm"
          className="h-6 px-2 text-[11px]"
          onClick={() => {
            switchSpace(MAIN_ID)
            onSwitchToMain?.()
          }}
        >
          Switch to Main
        </Button>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="h-6 px-2 text-[11px]"
          onClick={() =>
            void restoreSpace(activeRec.id).catch((err) =>
              notify.error(err instanceof Error ? err.message : String(err)),
            )
          }
        >
          <RotateCcw className="size-3" /> Restore
        </Button>
      </div>
    </div>
  )
}
