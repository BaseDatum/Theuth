// Side effects behind `store/desktop-viewing`: seeds active desktop viewers from `desktop_status`,
// subscribes to `computer.desktop-viewing@1`, keeps the desktop tray's "Stop desktop viewing"
// item in sync, and handles tray Stop clicks. Mounted once in `-MainShell.tsx`.

import { useEffect } from 'react'
import {
  DESKTOP_VIEWING_TOPIC,
  type DesktopViewingChangedEvent,
  windowRpc,
} from '@/components/window/wire'
import { isDesktop } from '@/lib/platform'
import { desktopViewingTray, onDesktopViewingStop } from '@/lib/tauri'
import { useConnection } from '@/store/connection'
import { useDesktopViewing } from '@/store/desktop-viewing'
import { onTopic } from '@/store/sessions'

export async function stopDesktopViewing(): Promise<number> {
  const client = useConnection.getState().client
  if (!client) return 0
  const stopped = await windowRpc(client).desktopStopViewing()
  useDesktopViewing.getState().setViewing(0, [])
  return stopped
}

export function DesktopViewingHost() {
  const client = useConnection((s) => s.client)
  const open = useConnection((s) => s.state === 'open')

  useEffect(() => {
    if (!client || !open) return
    useDesktopViewing.getState().reset()
    let cancelled = false

    const off = (
      onTopic as unknown as (
        topic: string,
        cb: (ev: DesktopViewingChangedEvent) => void,
      ) => () => void
    )(DESKTOP_VIEWING_TOPIC, (ev) => {
      if (ev && ev.type === 'DesktopViewingChanged') {
        useDesktopViewing
          .getState()
          .setViewing(ev.active_viewers, ev.displays ?? [])
      }
    })

    void windowRpc(client)
      .desktopStatus(null, false)
      .then((status) => {
        if (cancelled) return
        if (status.viewing_count > 0) {
          const cur = useDesktopViewing.getState()
          if (cur.activeViewers === 0) {
            cur.setViewing(
              status.viewing_count,
              status.displays.slice(0, 1).map((d) => d.id),
            )
          }
        }
      })
      .catch(() => undefined)

    return () => {
      cancelled = true
      off()
    }
  }, [client, open])

  useEffect(() => {
    let last = -1
    const offStore = useDesktopViewing.subscribe((next) => {
      if (isDesktop() && next.activeViewers !== last) {
        last = next.activeViewers
        void desktopViewingTray(next.activeViewers).catch(() => undefined)
      }
    })
    const offTray = onDesktopViewingStop(() => {
      void stopDesktopViewing().catch(() => undefined)
    })
    return () => {
      offStore()
      void offTray.then((f) => f())
      if (isDesktop() && last > 0) {
        void desktopViewingTray(0).catch(() => undefined)
      }
    }
  }, [])

  return null
}
