// Tab × check, dev only: `bunx vite` then open `/src/dev/tab-close-fixture.html` (dark; `?light` for light).
// The real app shell and router (`dev/webkit/real-app.tsx`) at `/c/qa`: chat `qa` in one panel, two terminal tiles (`/terminal/me/t1`,
// `/terminal/me/t2`: view tiles, the real xterm `Terminal` on a fake shell stream) as tabs of another, the first inactive and the second selected.
// `?ends` opens them as Open in CLI does (closing the tile ends the shell). `?blur` blurs the selected terminal's xterm once laid out.
// Drive it with trusted input (`dev/webkit/wk.swift`; or CDP `Input.dispatchMouseEvent`): `window.__events` lists what the page saw,
// `window.__shell` what the shell received, `window.__ready` once the tabs are laid out.
import { openViewTile } from '@/components/tiles/open'
import { tileLeaf, usePanes } from '@/lib/panes'
import { tileId } from '@/lib/tiles'
import { bootRealApp, query, sessionRow } from './webkit/real-app'

bootRealApp({ chat: 'qa', rows: [sessionRow('qa', { title: 'QA run' })] })

const ends = query.has('ends')
const poll = setInterval(() => {
  const { ws } = usePanes.getState()
  if (!ws) return
  clearInterval(poll)
  const open = (shell: string) => openViewTile({ path: `/terminal/me/${shell}`, title: shell, ...(ends ? { endsOnClose: true } : {}) })
  const t1 = open('t1')
  const t2 = open('t2')
  setTimeout(() => {
    const l1 = tileLeaf(tileId('view', '', '/terminal/me/t1'))
    const l2 = tileLeaf(tileId('view', '', '/terminal/me/t2'))
    ws.dock(l1, { into: ws.view(l2)!.panelId })
    ws.dock(l2, { into: ws.view(l1)!.panelId })
    usePanes.getState().focus('qa')
    setTimeout(() => {
      if (query.has('blur')) (document.activeElement as HTMLElement | null)?.blur()
      Object.assign(window, { __ready: true, __ids: { t1, t2, l1, l2 } })
    }, 800)
  }, 500)
}, 100)
