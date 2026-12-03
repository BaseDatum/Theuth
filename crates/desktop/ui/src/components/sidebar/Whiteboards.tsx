import { Link } from '@tanstack/react-router'
import { Plus } from 'lucide-react'
import { useCreateDrag, useViewDrag } from '@/components/chat/Panes'
import { ago } from '@/components/sidebar/AgentTree'
import { type DropPlacement } from '@/lib/panes'
import { cn } from '@/lib/utils'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import { POPOVER_CAP } from './Rail'

const ROW = 'flex h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 text-left text-sm outline-hidden hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent pointer-coarse:h-10'

function WhiteboardMenuItem({ w, active, onPick }: { w: DocSummary; active?: string; onPick(): void }) {
  const title = w.title || 'Untitled whiteboard'
  const drag = useViewDrag(`/whiteboards/${encodeURIComponent(w.id)}`, title)
  return (
    <li>
      <Link to="/whiteboards/$id" params={{ id: w.id }} {...drag} className={cn(ROW, w.id === active && 'bg-accent')} onClick={onPick} data-whiteboard={w.id}>
        <span className="min-w-0 flex-1 truncate">{title}</span>
        <span className="shrink-0 text-[11px] text-fg-tertiary">{ago(new Date(Number(w.updated_ms)).toISOString())}</span>
      </Link>
    </li>
  )
}

/** The popover's rows: New whiteboard, the newest `POPOVER_CAP` whiteboards, All whiteboards. Pure, for the test. */
export function WhiteboardsMenu({ rows, active, creating, onNew, onPick }: {
  rows: readonly DocSummary[]
  active?: string
  creating?: boolean
  onNew(placement?: DropPlacement): void
  onPick(): void
}) {
  const dragNew = useCreateDrag(
    'New whiteboard',
    (placement) => {
      onNew(placement)
    },
    { disabled: creating },
  )
  const dragAll = useViewDrag('/whiteboards', 'Whiteboards')
  return (
    <div className="flex flex-col gap-0.5" data-whiteboards-menu>
      <button type="button" className={ROW} disabled={creating} {...dragNew} onClick={() => onNew()}>
        <Plus className="size-4 shrink-0" /> <span className="truncate">New whiteboard</span>
      </button>
      {rows.length > 0 && <div className="my-1 h-px bg-border" />}
      <ul>
        {rows.slice(0, POPOVER_CAP).map((w) => (
          <WhiteboardMenuItem key={w.id} w={w} active={active} onPick={onPick} />
        ))}
      </ul>
      <div className="my-1 h-px bg-border" />
      <Link to="/whiteboards" {...dragAll} className={cn(ROW, 'text-xs text-fg-secondary')} onClick={onPick}>
        All whiteboards{rows.length > POPOVER_CAP ? ` (${rows.length})` : ''} →
      </Link>
    </div>
  )
}
