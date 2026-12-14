import { Globe, MessageSquare, SquarePen } from 'lucide-react'
import type { ReactNode } from 'react'
import { LiveSession } from '@/components/chat/LiveSession'
import { NewChatPane } from '@/components/chat/NewChatPane'
import { WebFrame } from '@/components/chat/WebFrame'
import { TILE_ICONS, TILE_KINDS, TileLeaf } from '@/components/tiles/registry'
import { CHAT, closeWeb, DRAFT_TYPE, isDraft, isTile, tileOf, tileType, WEB } from '@/lib/panes'
import { isPopout } from '@/lib/popout'
import { isWeb, webId } from '@/lib/web-views'
import { ScrollZoomNeedsModifier } from './surface/scroll-zoom'

/** Render any leaf of a workspace pane (`c.$session` and `/workspace`). */
export function renderPaneLeaf(id: string, first: boolean): ReactNode {
  return isWeb(id) ? (
    <WebFrame id={webId(id)} first={first} onClose={() => closeWeb(webId(id))} />
  ) : isTile(id) ? (
    <TileLeaf id={tileOf(id)} first={first} />
  ) : isDraft(id) ? (
    <NewChatPane id={id} first={first} />
  ) : (
    // The session view: a chat read here leaves a plain wheel over a diagram to the transcript, and only ⌘+scroll
    // (Ctrl+scroll off Apple, and the ctrl+wheel a trackpad pinch sends) zooms it. A popped-out chat window keeps
    // today's wheel-zooms, as do tiles beside the chat (owner, 2026-12-11).
    <ScrollZoomNeedsModifier.Provider value={!isPopout()}>
      <LiveSession session={id} first={first} />
    </ScrollZoomNeedsModifier.Provider>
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
