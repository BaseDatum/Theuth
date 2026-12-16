import { CONTEXT_VIEW_NOTE, ContextViewBody } from '@/components/context-view'
import { popOutTile } from '@/components/tiles/open'
import { TileFrame } from '@/components/tiles/TileFrame'
import type { TileKind } from '@/components/tiles/types'

/** The session's model's-eye Context View beside its chat (`ContextSheet`'s body). One per chat. */
export const contextTile: TileKind = {
  title: () => 'Context',
  render: ({ tile, first, close }) => (
    <TileFrame title="Context" chat={tile.session} meta={CONTEXT_VIEW_NOTE} first={first} onClose={close} popOut={popOutTile(tile)}>
      <ContextViewBody session={tile.session} className="mt-3" />
    </TileFrame>
  ),
}
