import { CreateTaskForm } from '@/components/tasks/TaskModal'
import { popOutTile } from '@/components/tiles/open'
import { TileFrame } from '@/components/tiles/TileFrame'
import type { TileKind, TileRender } from '@/components/tiles/types'

export type NewTaskProps = { project?: string | null }

function NewTaskTile({ tile, first, close }: TileRender) {
  const props = (tile.props ?? {}) as NewTaskProps
  return (
    <TileFrame
      title="New task"
      first={first}
      onClose={close}
      popOut={popOutTile(tile.session ? tile : { ...tile, session: 'draft:new-task' })}
      className="bg-background"
    >
      <CreateTaskForm variant="pane" project={props.project ?? null} onClose={close} />
    </TileFrame>
  )
}

export const newTaskTile: TileKind = {
  title: () => 'New task',
  render: (p) => <NewTaskTile {...p} />,
}
