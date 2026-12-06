// Tab × check, dev only: `bunx vite` then open `/src/dev/tab-close-fixture.html` (dark; `?light` for light).
// The real `Panes` workspace: chat `a` in one panel, two tiles (Jobs, Prompt) as tabs of another with the first tab inactive.
// Drive it with trusted mouse input (CDP `Input.dispatchMouseEvent`): `window.__events` lists what the page saw.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, createElement as h, useEffect, useRef } from 'react'
import { createRoot } from 'react-dom/client'
import { Panes } from '@/components/chat/Panes'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { tileLeaf, usePanes } from '@/lib/panes'
import { openTile, tileId } from '@/lib/tiles'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
Object.assign(window, { __TAURI_INTERNALS__: {} })
const api = new Proxy({} as Api, { get: (_t, name: string) => (name === 'then' ? undefined : async () => (name === 'list_sessions' ? [] : [])) })
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const events: string[] = []
Object.assign(window, { __events: events })
for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) {
  document.addEventListener(
    type,
    (e) => {
      const t = e.target as Element
      const part = t.closest('[data-trellis-part]')?.getAttribute('data-trellis-part')
      const view = t.closest('[data-view]')?.getAttribute('data-view')
      events.push(`${type} trusted=${e.isTrusted} target=${t.tagName.toLowerCase()}[${t.getAttribute('data-trellis-part') ?? ''}] part=${part} view=${view}`)
    },
    true,
  )
}

// A terminal's body takes the keyboard focus whenever its pane is the selected one (xterm's `term.focus()`), the way the real one does.
function Body({ id }: { id: string }) {
  const ref = useRef<HTMLTextAreaElement>(null)
  const selected = usePanes((s) => s.selected === id || s.focused === id)
  useEffect(() => {
    if (selected && query.has('steal')) ref.current?.focus()
  }, [selected])
  return h('div', { className: 'p-4 text-sm', 'data-body': id }, id, h('textarea', { ref, className: 'block border' }))
}
const Page = () => h(Panes, { session: 'a', kinds: ['jobs', 'prompt', 'view'], render: (id: string) => h(Body, { id }) })
const root = createRootRoute({
  component: () => h(TooltipProvider, null, h(SidebarProvider, null, h('div', { className: 'flex h-dvh min-w-0 flex-1 flex-col bg-background text-foreground' }, h(Outlet)))),
})
const index = createRoute({ getParentRoute: () => root, path: '/', component: Page })
const c = createRoute({ getParentRoute: () => root, path: '/c/$session', component: Page })
const router = createRouter({ routeTree: root.addChildren([index, c]), history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root') as HTMLElement).render(h(StrictMode, null, h(QueryClientProvider, { client: active().qc }, h(RouterProvider, { router }))))

const poll = setInterval(() => {
  const { ws } = usePanes.getState()
  if (!ws) return
  clearInterval(poll)
  openTile({ kind: 'jobs', host: 'a', props: {} })
  openTile({ kind: 'prompt', host: 'a', props: {} })
  const jobs = tileLeaf(tileId('jobs', 'a'))
  const prompt = tileLeaf(tileId('prompt', 'a'))
  setTimeout(() => {
    ws.dock(prompt, { into: ws.view(jobs)!.panelId })
    ws.dock(jobs, { into: ws.view(prompt)!.panelId })
    usePanes.getState().focus('a')
    Object.assign(window, { __ready: true, __ids: { jobs, prompt } })
  }, 300)
}, 100)
