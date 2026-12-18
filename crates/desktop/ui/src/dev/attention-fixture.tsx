// Design 248 visual check, dev only: `bunx vite` then open `/src/dev/attention-fixture.html`
// (`?theme=dark`, `?mock=248` [default] or `?mock=crowded`, `?id=<item id>`).
// Renders the real Design 248 Inbox (three lanes, effort cards, printed order rule, right peek pane,
// phone layout) inside a lightweight sidebar shell on desktop so headless Chrome screenshots can be
// compared directly against `docs/design/248-attention-inbox-redesign/png/`.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { Link, Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { Bird, Hourglass, MessageCircle, Orbit, StickyNote } from 'lucide-react'
import { StrictMode, useRef } from 'react'
import { createRoot } from 'react-dom/client'
import { effortBgClass, effortGlyph } from '@/components/attention/effort-style'
import { groupByEffort, lane1Count, laneOf } from '@/components/attention/model'
import { Page, useAttentionView } from '@/components/attention/Page'
import { PeekPane } from '@/components/attention/PeekPane'
import { ATTENTION_KEY, dropFromList, useAttention } from '@/components/hud/queries'
import { design248Fixture } from '@/components/settings/attention-fixtures'
import { ATTENTION_SIM, simFlag } from '@/components/settings/sandbox-queries'
import { SidebarInset, SidebarProvider } from '@/components/ui/sidebar'
import { safeChromeClass } from '@/components/ui/safe-chrome'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useIsMobile } from '@/hooks/use-mobile'
import { cn } from '@/lib/utils'
import type { Api } from '@/rpc/bindings/client'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')
const iosPreview = query.get('ios') === '1'
if (iosPreview) {
  const rootEl = document.documentElement
  rootEl.dataset.container = 'ios'
  rootEl.style.setProperty('--safe-top', `${Number(query.get('safeTop') ?? 47)}px`)
  rootEl.style.setProperty('--safe-bottom', `${Number(query.get('safeBottom') ?? 34)}px`)
  rootEl.style.setProperty('--safe-left', '0px')
  rootEl.style.setProperty('--safe-right', '0px')
}
if (!query.get('mock') && !query.get('sim')) {
  query.set('mock', '248')
  history.replaceState(null, '', `${location.pathname}?${query}`)
}

const qc = active().qc
if (simFlag()) {
  qc.setQueryData(ATTENTION_KEY, ATTENTION_SIM)
} else if (query.get('mock') === '248') {
  qc.setQueryData(ATTENTION_KEY, design248Fixture(Date.now()))
}

type Match = (i: AttentionItem, args: unknown[]) => boolean
const ANSWERS: Record<string, [Match, unknown]> = {
  resolve_approval: [(i, [a]) => i.approval === a, true],
  answer_ask: [(i, [a]) => i.ask?.id === a, true],
  task_decide: [(i, [a]) => i.decision === a, null],
  handoff_resolve: [(i, [a]) => i.id === `handoff:${a}`, null],
  agent_approve: [(i, [a]) => i.kind === 'hire' && i.agent === a, null],
  agent_remove: [(i, [a]) => i.kind === 'hire' && i.agent === a, null],
  agent_pause: [(i, [a]) => i.kind === 'budget' && i.agent === a, null],
  task_move: [(i, [a]) => i.task === a, null],
  resume_turn: [(i, [a]) => i.kind === 'resume' && i.session === a, true],
  contact_first_answer: [(i, [c, e]) => i.id === `contact_first:${c}:${e}`, null],
  attention_dismiss: [(i, [a]) => i.id === a, null],
  attention_snooze: [(i, [a]) => i.id === a, null],
  double_take_over: [(i, [a]) => i.id === `double:${a}`, true],
  send_input: [(i, [s]) => i.session === s, 'sent'],
}
const api = new Proxy({} as Api, {
  get: (_t, name: string) => {
    if (name === 'then') return undefined
    if (name === 'attention_list') return async () => qc.getQueryData<AttentionItem[]>(ATTENTION_KEY) ?? design248Fixture(Date.now())
    if (name === 'profile_offers_list') return async () => []
    if (name === 'workspaces_list') return async () => []
    if (name === 'sandboxes_list') return async () => []
    if (name === 'secret_requests_list') return async () => []
    if (name === 'list_sessions') return async () => []
    if (name === 'tasks_list') return async () => []
    if (name === 'task_get') return async () => null
    if (name === 'get_artifact') return async () => { throw new Error('artifact preview unavailable in fixture') }
    if (name === 'mesh_status') return async () => null
    return async (...args: unknown[]) => {
      const answer = ANSWERS[name]
      if (!answer) throw new Error(`fixture: ${name} not answered`)
      const [match, result] = answer
      const gone = (qc.getQueryData<AttentionItem[]>(ATTENTION_KEY) ?? []).filter((i) => match(i, args)).map((i) => i.id)
      dropFromList(qc, gone)
      return result
    }
  },
})
const discoveryState = { ...active().connection.getState().discovery, phase: 'legacy' as const }
const mockClient = {
  discovery: discoveryState,
  onState: (cb: (s: string) => void) => {
    cb('open')
    return () => {}
  },
  onDiscovery: (cb: (d: typeof discoveryState) => void) => {
    cb(discoveryState)
    return () => {}
  },
  onEvent: () => () => {},
  call: async () => {
    throw new Error('fixture: rpc call not mocked')
  },
  stream: async () => async () => {},
} as unknown as RpcClient
active().connection.setState({ api, client: mockClient, info: null, state: 'open', discovery: discoveryState })

function FixtureSidebar() {
  const mobile = useIsMobile()
  const items = useAttention().data ?? []
  if (mobile) return null
  const badge = lane1Count(items)
  const efforts = groupByEffort(items.filter((i) => laneOf(i) !== 'digest'), Date.now())
  return (
    <aside className="hidden w-[212px] shrink-0 flex-col gap-0.5 border-r border-border-subtle bg-layer-1 px-2.5 py-3.5 md:flex">
      <div className="px-2 pt-1 pb-3.5 text-sm font-bold text-foreground">theuth</div>
      <div className="flex h-[30px] items-center gap-2 rounded-[7px] px-2 text-[13px] font-medium text-fg-tertiary">
        <MessageCircle className="size-4" /> Chats
      </div>
      <div className="flex h-[30px] items-center gap-2 rounded-[7px] bg-accent px-2 text-[13px] font-medium text-foreground">
        <Bird className="size-4" /> Inbox
        {badge > 0 && (
          <span className="ml-auto rounded-full bg-danger px-1.5 text-[10.5px] leading-[17px] font-bold text-primary-foreground tabular-nums">
            {badge}
          </span>
        )}
      </div>
      <div className="flex h-[30px] items-center gap-2 rounded-[7px] px-2 text-[13px] font-medium text-fg-tertiary">
        <Hourglass className="size-4" /> Tasks
      </div>
      <div className="flex h-[30px] items-center gap-2 rounded-[7px] px-2 text-[13px] font-medium text-fg-tertiary">
        <Orbit className="size-4" /> Activity
      </div>
      <div className="flex h-[30px] items-center gap-2 rounded-[7px] px-2 text-[13px] font-medium text-fg-tertiary">
        <StickyNote className="size-4" /> Notes
      </div>
      <div className="px-2 pt-4 pb-1.5 text-[10.5px] font-semibold tracking-[0.06em] text-fg-tertiary uppercase">Efforts</div>
      {efforts.map((g) => (
        <div key={g.key} className="flex items-center gap-2 px-2 py-1 text-[12.5px] text-foreground">
          <span
            aria-hidden
            className={cn(
              'inline-flex size-4 shrink-0 items-center justify-center rounded-[4px] text-[9px] font-bold text-primary-foreground',
              effortBgClass(g.effort.hue),
            )}
          >
            {effortGlyph(g.effort.hue)}
          </span>
          <span className="truncate">{g.effort.name}</span>
        </div>
      ))}
    </aside>
  )
}

function Index() {
  return null
}

function Selected() {
  const { id } = detail.useParams()
  const view = useAttentionView()
  const held = useRef<AttentionItem | null>(null)
  const live = useAttention().data?.find((i) => i.id === id)
  if (live) held.current = live
  const item = live ?? (held.current?.id === id ? held.current : undefined)
  if (item) return <PeekPane key={item.id} item={item} now={view?.now ?? Date.now()} />
  return (
    <div className="m-auto flex flex-col items-center gap-2 p-6 text-center text-sm text-fg-tertiary">
      <p>This item is no longer in the inbox.</p>
      <Link to="/attention" className="underline underline-offset-2">
        Back to attention
      </Link>
    </div>
  )
}

const phonePreview = query.get('phone') === '1'
const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider className={cn('min-h-0 overflow-x-hidden', phonePreview ? 'w-[390px] max-w-[390px]' : 'w-full max-w-full')}>
        <div className={cn('flex h-dvh min-w-0 flex-1 overflow-x-hidden bg-background', phonePreview ? 'w-[390px] max-w-[390px]' : 'w-full max-w-full')}>
          <FixtureSidebar />
          <SidebarInset className={`min-h-0 overflow-hidden ${safeChromeClass(['top', 'right', 'left'])}`}>
            <div className="relative flex min-h-0 flex-1 flex-col">
              <Outlet />
            </div>
          </SidebarInset>
        </div>
      </SidebarProvider>
      {iosPreview && (
        <div
          aria-hidden
          className="pointer-events-none fixed inset-x-0 top-0 z-50 flex h-[var(--safe-top)] items-end justify-between border-b border-dashed border-border-default/60 px-6 pb-2 text-[12px] font-semibold text-fg-tertiary"
        >
          <span>9:41</span>
          <span className="text-[10px] tracking-wide uppercase">safe-area-inset-top: 47px</span>
          <span>100%</span>
        </div>
      )}
    </TooltipProvider>
  ),
})
const attention = createRoute({ getParentRoute: () => root, path: '/attention', component: Page })
const index = createRoute({ getParentRoute: () => attention, path: '/', component: Index })
const detail = createRoute({ getParentRoute: () => attention, path: '$id', component: Selected })
const start = query.get('id')
const router = createRouter({
  routeTree: root.addChildren([attention.addChildren([index, detail])]),
  history: createMemoryHistory({ initialEntries: [start ? `/attention/${encodeURIComponent(start)}` : '/attention'] }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
