import { useState } from 'react'
import { windowRequirements } from '@/components/chat/requirements'
import { useTileHost } from '@/components/tiles/host'
import { popOutTile, type WindowProps } from '@/components/tiles/open'
import { TileFrame } from '@/components/tiles/TileFrame'
import type { TileKind, TileRender } from '@/components/tiles/types'
import { WindowViewer } from '@/components/window/WindowViewer'
import { isDesktopWindowId } from '@/components/window/wire'
import { activePaneOf } from '@/lib/composer-focus'
import { usePanes } from '@/lib/panes'
import { Capability } from '@/rpc/capabilities'

/**
 * A live native desktop window beside its chat (240 §4.1–§4.2): streams via WebCodecs or JPEG
 * over loopback WS / Link Mode 4 / mesh `ALPN_WINDOW`. Open in new window pops the tile out
 * into its own window over the same props.
 */
function WindowTile({ tile, first, close }: TileRender) {
  const props = tile.props as WindowProps
  const desktop = isDesktopWindowId(props.windowId)
  const [liveTitle, setLiveTitle] = useState(props.title)
  const title = liveTitle || props.title || (desktop ? 'Desktop' : props.app || 'Window')
  // Pressing the pane selects it (`ViewBody`); the viewer asks the host to focus the window and park its pointer there.
  const host = useTileHost()
  const active = usePanes((s) => host === null || activePaneOf(s) === host)
  const kindLabel = desktop ? 'Desktop' : props.app || 'Window'
  const meta = props.engine ? `${kindLabel} · ${props.engine}` : desktop ? 'Desktop' : props.app || undefined

  return (
    <TileFrame title={title} meta={meta} first={first} onClose={close} popOut={popOutTile(tile)}>
      <Capability required={windowRequirements}>
        <WindowViewer
          key={props.engine ? `${props.engine}:${props.windowId}` : props.windowId}
          windowId={props.windowId}
          title={props.title}
          app={props.app}
          engine={props.engine}
          interactive={props.interactive}
          active={active}
          onTitleChange={setLiveTitle}
        />
      </Capability>
    </TileFrame>
  )
}

export const windowTile: TileKind = {
  title: (tile) => (tile.props as WindowProps).title || (tile.props as WindowProps).app || 'Window',
  render: (p) => <WindowTile {...p} />,
}
