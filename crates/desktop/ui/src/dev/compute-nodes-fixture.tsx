// Settings › Compute › Nodes and Updates, dev only: `bunx vite` then open `/src/dev/compute-nodes-fixture.html` with
// `?view=nodes|updates&theme=light|dark`. The REAL NodesTab and UpdatesTab against a MOCKED engine (a Proxy Api answers
// `mesh_status`, `sessions_sync`, `node_update_status_all`, `desktop_status`, `engine_logs`); no socket is ever opened.
// The mesh: 333 (this machine, hub, open), P50 (Windows over LAN), sky-cloud (a container whose history copy stopped),
// a long-named build server with many harnesses, and xeus (offline 40 days). Size the window to see the narrow layout.
import '@/openui-devtools-off' // first: OpenUI's dev Inspect bubble is not part of the app
import '@/styles.css'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { QueryClientProvider } from '@tanstack/react-query'
import { StrictMode, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { TabBand } from '@/components/nav/SectionBand'
import { compute } from '@/components/settings/categories/compute'
import { NodesTab } from '@/components/settings/ComputeNodes'
import { UpdatesTab } from '@/components/settings/NodeUpdates'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { type Api, METHODS, SUBSCRIPTIONS } from '@/rpc/bindings/client'
import type { EngineStats, MeshStatus, Peer } from '@/rpc/bindings/method.nodes.output'
import type { PeerSync } from '@/rpc/bindings/method.sessionsync.receiver'
import type { NodeUpdateStatus } from '@/rpc/bindings/method.update.output'
import type { RpcClient } from '@/rpc/client'
import { StoresProvider, active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
const initial = query.get('view') === 'updates' ? 'updates' : 'nodes'
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const now = Date.now()
const H = 3_600_000
const stat = (id: string, os: string, os_name: string, cls: EngineStats['class'], extra: Partial<EngineStats> = {}): EngineStats => ({
  id,
  uptime_since_ms: now - 30 * H,
  class: cls,
  class_pinned: false,
  hub_pref: 'eligible',
  availability_30d: 1,
  harnesses: ['native'],
  repos: [],
  display: false,
  gpu: false,
  os,
  os_name,
  arch: 'x86_64',
  host: id,
  ...extra,
}) as EngineStats
const peer = (id: string, name: string, extra: Partial<Peer> = {}): Peer => ({ id, name, addrs: [], hub_pref: 'eligible', last_seen_ms: now, path: 'lan', reachable: true, rtt_ms: 7, ...extra }) as Peer

const LONG = 'build-server-with-an-extremely-long-hostname-in-the-rack-01'
const MESH = {
  self_id: '333',
  self_name: '333',
  mesh_name: 'sky',
  self_hub_pref: 'prefer',
  self_class_override: 'laptop',
  lease: { holder: '333', reason: 'preferred', since_ms: now - 50 * H },
  messaging_off: ['xeus'],
  quarantined: [],
  nearby: false,
  relay: null,
  replica: null,
  docs_homes_on: false,
  traffic: [],
  peers: [
    peer('p50', 'P50'),
    peer('sky', 'sky-cloud', { path: 'relay', rtt_ms: 41 }),
    peer('long', LONG, { rtt_ms: 2 }),
    peer('xeus', 'xeus', { reachable: false, last_seen_ms: now - 40 * 24 * H, hub_pref: 'never' }),
  ],
  stats: [
    stat('333', 'macos', 'macOS', 'laptop', {
      class_pinned: true,
      hub_pref: 'prefer',
      arch: 'aarch64',
      gpu: true,
      accelerator: 'metal',
      display: true,
      harnesses: ['native', 'agy', 'antigravity-acp', 'claude-acp', 'codex', 'omp', 'opencode'],
    } as Partial<EngineStats>),
    stat('p50', 'windows', 'Windows', 'laptop', { display: true, harnesses: ['native', 'codex'] }),
    stat('sky', 'linux', 'Ubuntu', 'container', { class_pinned: true }),
    stat('long', 'linux', 'Debian GNU/Linux 13 (trixie)', 'server', {
      gpu: true,
      accelerator: 'cuda',
      harnesses: ['native', 'agy', 'antigravity-acp', 'claude-acp', 'codex', 'omp', 'opencode', 'gemini-cli', 'aider', 'goose', 'qwen-code', 'cursor-agent'],
    } as Partial<EngineStats>),
    stat('xeus', 'linux', 'Arch Linux', 'laptop', { gpu: true, hub_pref: 'never' }),
  ],
} as unknown as MeshStatus

const SYNC: PeerSync[] = [
  {
    peer: 'sky',
    head: 124_449,
    acked: 0,
    held: false,
    held_by_peer: false,
    snapshot: {
      state: 'failed',
      rows_acked: 12_633,
      rows_total_est: 124_449,
      chunks_acked: 41,
      started: new Date(new Date(now - 24 * H).setHours(23, 45, 0, 0)).toISOString(),
      last_ack: new Date(now - 18 * H).toISOString(),
      rows_per_sec: null,
    },
  } as unknown as PeerSync,
]

const status = (o: Partial<NodeUpdateStatus>): NodeUpdateStatus => ({ peer: '', state: 'up_to_date', current_version: '2.48.0', latest_version: null, applied: false, can_update: true, ...o }) as NodeUpdateStatus
const UPDATES: NodeUpdateStatus[] = [
  status({ peer: '333', name: '333', install_kind: 'macos_app', latest_version: '2.49.1', state: 'available', can_update: false, reason: 'update_apply is disabled in the desktop app bundle (Tauri owns updates)' }),
  status({ peer: 'p50', name: 'P50', install_kind: 'windows', can_update: false, reason: 'update_apply is disabled in the desktop app bundle (Tauri owns updates)' }),
  status({ peer: 'sky', name: 'sky-cloud', install_kind: 'container', can_update: false, reason: 'managed by its image: redeploy the container' }),
  status({ peer: 'long', name: LONG, install_kind: 'linux_headless', current_version: '2.47.3' }),
  status({ peer: 'xeus', name: 'xeus', state: 'unreachable', current_version: undefined, can_update: false, reason: 'unreachable: peer is offline' }),
]

const ok = <T,>(v: T) => Promise.resolve(v)
const answers: Record<string, (...a: never[]) => Promise<unknown>> = {
  mesh_status: () => ok(MESH),
  sessions_sync: () => ok(SYNC),
  node_update_status_all: () => ok(UPDATES),
  node_update_status: () => ok(UPDATES[0]),
  desktop_status: () => ok({ available: true, has_display: true, capture_permission: true, interactive: true, reason: null, displays: [{ id: 'display-1', main: true }] }),
  engine_logs: () => ok({ lines: ['INFO engine: ready'], path: '~/.theuth/logs/theuth.log' }),
  cloud_list: () => ok({ nodes: [], errors: [] }),
  sandboxes_list: () => ok([]),
}
const api = new Proxy(answers as unknown as Api, {
  get: (t, name: string) => (t as unknown as typeof answers)[name] ?? (() => Promise.reject(new Error(`fixture: ${name} not answered`))),
})
const doc = {
  methods: [...METHODS, 'subscribe_topics'].map((name) => ({ name, params: [] })),
  'x-theuth': { subscriptions: Object.entries(SUBSCRIPTIONS).map(([subscribe, s]) => ({ subscribe, notification: s.notification, unsubscribe: s.unsubscribe })), events: [] },
}
const st = active()
st.connection.setState({
  api,
  client: {} as RpcClient,
  state: 'open',
  info: { name: '333', version: '2.48.0', data_dir: '/Users/sky/.theuth' } as never,
  discovery: { phase: 'ready', capabilities: null, document: doc as never, unavailable: new Set() },
} as never)

function Page() {
  const [tab, setTab] = useState(initial)
  return (
    <StoresProvider stores={st}>
      <div className="@container/settings flex h-dvh min-w-0 flex-1 flex-col bg-background text-foreground">
        <TabBand tabs={compute.tabs.map((t) => ({ id: t.id, label: t.label, icon: t.icon }))} value={tab} onValueChange={setTab} inset={false} />
        <div className="min-h-0 min-w-0 flex-1 overflow-y-auto">
          <div className="mx-auto w-full max-w-[720px] px-4 pt-4 pb-8 md:px-6">{tab === 'updates' ? <UpdatesTab desktopApp /> : <NodesTab focus={null} defaultOpen={['333', 'sky']} />}</div>
        </div>
      </div>
    </StoresProvider>
  )
}

/**
 * `?measure=1`: after the first paint, every row's descendants are checked against the row's own box and the page against
 * the window; the result is written to `#overflow` as JSON (read it with `chrome --headless --dump-dom`). Truncated text is
 * not overflow (its box stays inside the row); a box that sticks out of its row, or a page wider than the window, is.
 */
if (query.get('measure') === '1') {
  setTimeout(() => {
    const offenders: string[] = []
    const rows = [...document.querySelectorAll<HTMLElement>('[data-mesh-node], [data-node-update]')]
    for (const row of rows) {
      const box = row.getBoundingClientRect()
      for (const el of row.querySelectorAll<HTMLElement>('*')) {
        const r = el.getBoundingClientRect()
        if (r.width === 0 || el.closest('.sr-only')) continue
        if (r.right > box.right + 0.5 || r.left < box.left - 0.5) offenders.push(`${row.dataset.meshNode ?? row.dataset.nodeUpdate}: <${el.tagName.toLowerCase()} class="${el.className}"> ${Math.round(r.left)}..${Math.round(r.right)} outside ${Math.round(box.left)}..${Math.round(box.right)}`)
      }
    }
    const summaries = [...document.querySelectorAll<HTMLElement>('[data-node-summary]')].map((el) => [el.dataset.nodeSummary, Math.round(el.getBoundingClientRect().height)])
    const out = document.createElement('pre')
    out.id = 'overflow'
    out.textContent = JSON.stringify({ width: innerWidth, pageScrollWidth: document.documentElement.scrollWidth, rows: rows.length, summaries, offenders })
    document.body.append(out)
  }, 2500)
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <Page />
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const router = createRouter({ routeTree: root, history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={st.qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
