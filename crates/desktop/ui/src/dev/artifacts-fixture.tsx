// Artifacts card visual check, dev only: `bunx vite` then open `/src/dev/artifacts-fixture.html` (`/src/dev/artifacts-phone.html`
// frames it at 360 px) (dark; `&light` for light; `?type=weekly` types into the card's filter; `?n=` sets the artifact count,
// default 2,000). The real tray bar and Artifacts card (`BackgroundArea`) on a 2,000-artifact session, opened; no engine
// (discovery `legacy`).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { BackgroundArea } from '@/components/chat/BackgroundArea'
import { TooltipProvider } from '@/components/ui/tooltip'
import { makeArtifacts } from '@/dev/artifacts-data'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
const api = new Proxy({} as Api, { get: (_t, name: string) => (name === 'then' ? undefined : async () => []) })
active().connection.setState({ api, client: {} as RpcClient, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })

const SESSION = 'fixture'
const st = useSessions.getState()
st.ensure(SESSION)
st.setArtifacts(SESSION, makeArtifacts(Number(query.get('n') ?? 2000), Date.now(), SESSION))
st.setTodosShown(SESSION, true)
st.setBackgroundExpanded(SESSION, 'artifacts', true)

function Chat() {
  const typed = query.get('type')
  useEffect(() => {
    if (!typed) return
    const t = setTimeout(() => {
      const input = document.querySelector<HTMLInputElement>('input[aria-label="Filter artifacts"]')
      if (!input) return
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, typed)
      input.dispatchEvent(new Event('input', { bubbles: true }))
    }, 300)
    return () => clearTimeout(t)
  }, [typed])
  return (
    <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background text-sm">
      <div className="min-h-0 flex-1 overflow-hidden px-6 py-4 text-fg-tertiary">The transcript sits here; the cards float over it.</div>
      <BackgroundArea session={SESSION} />
      <div className="mx-auto mb-3 h-20 w-full max-w-[736px] shrink-0 rounded-2xl border px-4 py-3 text-fg-tertiary">Composer</div>
    </div>
  )
}

const root = createRootRoute({ component: () => <TooltipProvider><Outlet /></TooltipProvider> })
const index = createRoute({ getParentRoute: () => root, path: '/', component: Chat })
const router = createRouter({ routeTree: root.addChildren([index]), history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
