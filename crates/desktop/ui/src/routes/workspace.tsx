import { createFileRoute } from '@tanstack/react-router'
import { useEffect } from 'react'
import { Panes } from '@/components/chat/Panes'
import { paneIcons, paneKinds, renderPaneLeaf } from '@/components/chat/pane-leaf'
import { usePanes } from '@/lib/panes'

export const Route = createFileRoute('/workspace')({
  component: WorkspaceRoute,
})

/** Active named workspace without forcing a chat pane into it (supports empty and view-only workspaces). */
function WorkspaceRoute() {
  const activeName = usePanes(
    (s) => s.workspaces.find((w) => w.id === s.activeWorkspaceId)?.name ?? 'Space',
  )
  useEffect(() => {
    document.title = activeName
  }, [activeName])
  return <Panes session={null} kinds={paneKinds()} icons={paneIcons()} render={renderPaneLeaf} />
}
