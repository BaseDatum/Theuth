import { Globe, MessageSquare, SquarePen } from 'lucide-react'
import type { ReactNode } from 'react'
import { LiveSession } from '@/components/chat/LiveSession'
import { NewChatPane } from '@/components/chat/NewChatPane'
import { WebFrame } from '@/components/chat/WebFrame'
import { TILE_ICONS, TILE_KINDS, TileLeaf } from '@/components/tiles/registry'
import { CHAT, closeWeb, DRAFT_TYPE, isDraft, isTile, tileOf, tileType, WEB } from '@/lib/panes'
import { isWeb, webId } from '@/lib/web-views'

/** Render any leaf of a workspace pane (`c.$session` and `/workspace`). */
export function renderPaneLeaf(id: string, first: boolean): ReactNode {
  return isWeb(id) ? (
    <WebFrame id={webId(id)} first={first} onClose={() => closeWeb(webId(id))} />
  ) : isTile(id) ? (
    <TileLeaf id={tileOf(id)} first={first} />
  ) : isDraft(id) ? (
    <NewChatPane id={id} first={first} />
  ) : (
    <LiveSession session={id} first={first} />
  )
}

/** Every tile kind is one Trellis view type of the panes (`Panes`). Functions, not consts: computed at render, not at module init. */
export const paneKinds = () => Object.keys(TILE_KINDS)
/** Every view type's tab icon. */
export const paneIcons = (): Record<string, ReactNode> => ({
  [CHAT]: <MessageSquare />,
  [DRAFT_TYPE]: <SquarePen />,
  [WEB]: <Globe />,
  ...Object.fromEntries(Object.entries(TILE_ICONS).map(([kind, Icon]) => [tileType(kind), <Icon />])),
})
