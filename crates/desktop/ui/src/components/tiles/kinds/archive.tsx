import { TileFrame } from '@/components/tiles/TileFrame'
import { popOutTile, type ArchiveProps } from '@/components/tiles/open'
import type { TileKind } from '@/components/tiles/types'
import { WebArchiveViewer } from '@/components/webarchive/WebArchiveViewer'

/** Pane tile renderer for a saved web archive (`kind: 'archive'`, design doc 252 §8.2). */
export const archiveTile: TileKind = {
  title: (tile) => (tile.props as ArchiveProps).title || 'Web archive',
  render: ({ tile, first, close }) => {
    const props = tile.props as ArchiveProps
    return (
      <TileFrame
        title={props.title || 'Web archive'}
        first={first}
        onClose={close}
        popOut={popOutTile(tile)}
      >
        <WebArchiveViewer
          archiveId={props.archiveId}
          initialSnapshotId={props.snapshotId}
          onDeleted={close}
        />
      </TileFrame>
    )
  },
}
