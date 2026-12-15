// Dev visual fixture for human-readable task & item keys (`LETTERS-NUMBER`) and composer `@`-mention.
// Views (`?view=`): `board`, `detail`, `graph`, `chat`, `note`, `composer` (add `&light` for light mode).
import '@/styles.css'
import { BlockNoteEditor } from '@blocknote/core'
import { blocksToYXmlFragment } from '@blocknote/core/yjs'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { Outlet, RouterProvider, createMemoryHistory, createRootRoute, createRoute, createRouter } from '@tanstack/react-router'
import { FRAGMENT, schema } from '@theuth/documents/schema'
import { StrictMode, useEffect, useRef } from 'react'
import { createRoot } from 'react-dom/client'
import { Awareness } from 'y-protocols/awareness'
import * as Y from 'yjs'
import { Composer } from '@/components/chat/Composer'
import { WakeCard } from '@/components/chat/HarnessCards'
import { MessageAssistant } from '@/components/chat/MessageAssistant'
import { MessageUser } from '@/components/chat/MessageUser'
import { Editor } from '@/components/editor/Editor'
import { Board } from '@/components/tasks/Board'
import { TaskDetail } from '@/components/tasks/TaskDetail'
import { parseBoardSearch } from '@/components/tasks/boardMemory'
import { ItemGraph } from '@/components/tasks/graph/ItemGraph'
import { AGENTS, MESH } from '@/components/tasks/mock'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { EngineProvider } from '@/lib/doc/provider'
import { useDrafts } from '@/lib/drafts'
import type { Api } from '@/rpc/bindings/client'
import type { DocSummary, ModelInfo, Project } from '@/rpc/bindings/method.agent.output'
import type { Task, TaskEvent } from '@/rpc/bindings/method.roster.output'
import type { Item, ResolvedKey } from '@/rpc/bindings/method.tasks.output'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', !query.has('light'))
const VIEW = query.get('view') ?? 'board'
const now = Date.now()
const H = 3_600_000

const ITEM_AUTH_ID = '019a2071-0000-7000-8000-000000000004'
const ITEM_KEYS_ID = '019a2071-0000-7000-8000-000000000007'

const mkTask = (over: Partial<Task> & Pick<Task, 'id' | 'key' | 'title' | 'state'>): Task =>
  receiveComponent('method.roster.output.Task', {
    brief: '',
    done_when: null,
    attachments: [],
    owner: { type: 'agent', name: 'builder' },
    reviewer: { type: 'user' },
    blockers: [],
    blocks: [],
    parent: null,
    project: 'Theuth',
    where: null,
    home: null,
    harness: null,
    thread: null,
    checkout: null,
    schedule: null,
    created_by: 'user',
    created_ms: now - 6 * H,
    updated_ms: now - H,
    no_progress_count: 0,
    next_wake_after_ms: null,
    priority: 'high',
    resolved_blockers: [],
    item: ITEM_KEYS_ID,
    external: [],
    ...over,
  })

const FIXTURE_TASKS: Task[] = [
  mkTask({
    id: '019a2071-0000-7000-8000-000000000012',
    key: 'T-12',
    title: 'Backfill task and item keys in creation order',
    state: 'done',
    priority: 'high',
    updated_ms: now - 4 * H,
    brief: 'Single per-project counter shared by tasks and items.',
  }),
  mkTask({
    id: '019a2071-0000-7000-8000-000000000041',
    key: 'T-41',
    title: 'Add @-mention task picker to chat composer',
    state: 'doing',
    priority: 'urgent',
    updated_ms: now - 0.5 * H,
    checkout: { engine: 'local', session: 'sess-1', progress_at_ms: now - 0.5 * H, epoch: 1, orphaned: false, taken: false },
    blockers: ['019a2071-0000-7000-8000-000000000012'],
    brief: 'Typing `@T-4` or `@login` filters tasks and items and inserts `T-412`.',
  }),
  mkTask({
    id: '019a2071-0000-7000-8000-000000000412',
    key: 'T-412',
    title: 'Linkify resolved task keys in chat, notes, and comments',
    state: 'review',
    priority: 'high',
    updated_ms: now - 0.2 * H,
    blockers: ['019a2071-0000-7000-8000-000000000012'],
    brief:
      'Turns known keys like T-12 and T-7 into links across chat messages, notes, and task comments.\n\nUnknown keys like NOPE-999 stay plain text, and inline code `T-12` is skipped.',
  }),
  mkTask({
    id: '019a2071-0000-7000-8000-000000000099',
    key: 'T-99',
    title: 'Fix login redirect loop on mobile Safari',
    state: 'todo',
    priority: 'medium',
    item: ITEM_AUTH_ID,
    updated_ms: now - 2 * H,
  }),
]

const FIXTURE_ITEMS: Item[] = [
  {
    id: ITEM_AUTH_ID,
    key: 'T-4',
    name: 'Authentication & login overhaul',
    outcome: 'Seamless sign-in across desktop and iOS',
    owner: { type: 'user' },
    project: 'Theuth',
    status: 'moving',
    is_upkeep: false,
    created_ms: now - 10 * H,
    closed_ms: null,
    counts: { backlog: 0, todo: 1, doing: 0, review: 0, blocked: 0, done: 1, cancelled: 0 },
    waiting_on_you: [],
    cross_item_edges: [],
    depends_on: [],
    blocks: [],
    tasks: FIXTURE_TASKS.filter((t) => t.item === ITEM_AUTH_ID),
    events: [],
  },
  {
    id: ITEM_KEYS_ID,
    key: 'T-7',
    name: 'Human-readable task keys everywhere',
    outcome: 'One LETTERS-NUMBER sequence per project shared by tasks and items',
    owner: { type: 'user' },
    project: 'Theuth',
    status: 'in_review',
    is_upkeep: false,
    created_ms: now - 8 * H,
    closed_ms: null,
    counts: { backlog: 0, todo: 0, doing: 1, review: 1, blocked: 0, done: 1, cancelled: 0 },
    waiting_on_you: [
      {
        key: 'review:019a2071-0000-7000-8000-000000000412',
        task: '019a2071-0000-7000-8000-000000000412',
        task_key: 'T-412',
        title: 'Linkify resolved task keys in chat, notes, and comments',
        head: 'Ready for review',
        kind: 'review',
        since_ms: now - 0.2 * H,
      },
    ],
    cross_item_edges: [],
    depends_on: [],
    blocks: [],
    tasks: FIXTURE_TASKS.filter((t) => t.item === ITEM_KEYS_ID),
    events: [],
  },
]

const RESOLVED: Record<string, ResolvedKey> = {
  'T-4': { kind: 'item', id: ITEM_AUTH_ID, key: 'T-4', title: 'Authentication & login overhaul' },
  'T-7': { kind: 'item', id: ITEM_KEYS_ID, key: 'T-7', title: 'Human-readable task keys everywhere' },
  'T-12': { kind: 'task', id: '019a2071-0000-7000-8000-000000000012', key: 'T-12', title: 'Backfill task and item keys in creation order' },
  'T-41': { kind: 'task', id: '019a2071-0000-7000-8000-000000000041', key: 'T-41', title: 'Add @-mention task picker to chat composer' },
  'T-412': { kind: 'task', id: '019a2071-0000-7000-8000-000000000412', key: 'T-412', title: 'Linkify resolved task keys in chat, notes, and comments' },
}

const FIXTURE_EVENTS: TaskEvent[] = [
  {
    at_ms: now - 2 * H,
    actor: 'agent:builder',
    field: 'comment',
    before: null,
    after: 'Built on top of T-12 for item T-7; verified unknown NOPE-999 stays plain text.',
    session: 'sess-1',
  },
  {
    at_ms: now - 0.5 * H,
    actor: 'agent:builder',
    field: 'state',
    before: 'doing',
    after: 'review',
    session: 'sess-1',
  },
]

const PROJECTS: Project[] = [
  {
    name: 'Theuth',
    key: 'T',
    description: 'Core workspace',
    status: 'active',
    icon: 'Rocket',
    color: 'lapis',
    created_ms: now - 30 * 24 * H,
    metadata: {},
    implicit: false,
  },
]

const NOTES: DocSummary[] = [
  {
    id: 'note-release-1',
    title: 'Task keys rollout checklist',
    project: 'Theuth',
    kind: 'note',
    updated_ms: now - H,
    created_ms: now - 5 * H,
    bytes: 420,
    pinned: false,
    archived: false,
  } as unknown as DocSummary,
]

const OPUS: ModelInfo = {
  id: 'anthropic/claude-opus-4-8',
  name: 'Claude Opus 4.8',
  provider: 'anthropic',
  context: 200_000,
  reasoning: true,
  image: true,
  efforts: ['low', 'medium', 'high'],
  budget_min: null,
  budget_max: null,
  local: false,
}

const LIVE_SESSION = '00000000-0000-4000-8000-00000000a001'

const apiImpl: Record<string, (...args: never[]) => Promise<unknown>> = {
  info: async () => ({ default_model: OPUS.id, default_effort: 'high', favorite_models: [OPUS.id] }),
  list_models: async () => [OPUS],
  list_skills: async () => [],
  vision_model: async () => null,
  list_sessions: async () => [],
  list_mcp: async () => [],
  voice_status: async () => ({ model: { state: 'ready' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: [] }),
  tasks_list: async () => FIXTURE_TASKS,
  task_get: async (id: string) => {
    const found = FIXTURE_TASKS.find((t) => t.id === id || t.key?.toUpperCase() === id.toUpperCase())
    if (!found) throw new Error(`no such task: ${id}`)
    return found
  },
  task_events: async () => FIXTURE_EVENTS,
  item_list: async () => FIXTURE_ITEMS,
  item_get: async (id: string) => {
    const found = FIXTURE_ITEMS.find((i) => i.id === id || i.key?.toUpperCase() === id.toUpperCase())
    if (!found) throw new Error(`no such item: ${id}`)
    return found
  },
  resolve_task_keys: async (keys: string[]) => {
    const out: Record<string, ResolvedKey> = {}
    for (const k of keys) {
      if (k in RESOLVED) out[k] = RESOLVED[k]!
    }
    return out
  },
  project_list: async () => PROJECTS,
  agents_list: async () => AGENTS,
  engine_agents_list: async () => [],
  mesh_status: async () => MESH,
  doc_list: async () => NOTES,
  knowledge_list: async () => [],
  list_artifacts: async () => [],
  meeting_list: async () => [],
  search: async () => ({ groups: [] }),
  cell_state: async () => ({ cells: [], kernels: [] }),
  cell_latest: async () => [],
  cell_runs: async () => [],
  cell_interpreters: async () => [],
}

const api = new Proxy(apiImpl as unknown as Api, {
  get: (t, name: string) =>
    name === 'then'
      ? undefined
      : (t as unknown as typeof apiImpl)[name] ?? (async () => []),
})

const advertisedMethods = Object.keys(apiImpl).concat(['subscribe_topics', 'unsubscribe_topics'])
const discovery = {
  methods: advertisedMethods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': {
    subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }],
    events: [{ topic: 'agent.events', version: 1 }],
  },
} as never

active().connection.setState({
  api,
  client: {} as RpcClient,
  info: { default_model: OPUS.id, default_effort: 'high', favorite_models: [OPUS.id] } as never,
  state: 'open',
  discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() },
})

useSessions.getState().ensure(LIVE_SESSION)
useSessions.setState((s) => ({
  sessions: { ...s.sessions, [LIVE_SESSION]: { ...s.sessions[LIVE_SESSION]!, model: OPUS.id, effort: 'high' } },
}))

function NoteView() {
  const providerRef = useRef<EngineProvider | null>(null)
  if (!providerRef.current) {
    const doc = new Y.Doc()
    const headless = BlockNoteEditor.create({ schema })
    headless.replaceBlocks(headless.document, [
      { type: 'heading', props: { level: 2 }, content: 'Task keys rollout notes' },
      {
        type: 'paragraph',
        content: 'We completed T-12 for item T-7 and are reviewing T-412 next. Unknown keys like NOPE-999 stay plain text.',
      },
      {
        type: 'paragraph',
        content: [
          { type: 'text', text: 'Inline code like ', styles: {} },
          { type: 'text', text: 'T-12', styles: { code: true } },
          { type: 'text', text: ' is never rewritten, while bare T-41 becomes a link.', styles: {} },
        ],
      },
    ] as never)
    blocksToYXmlFragment(headless, headless.document, doc.getXmlFragment(FRAGMENT))
    const off = () => () => undefined
    providerRef.current = {
      id: 'note-task-keys-fixture',
      doc,
      awareness: new Awareness(doc),
      meta: { title: 'Task keys rollout notes', kind: 'note', home: null, members: [], links: [], agent: { color: '#7c3aed' } },
      server: null,
      dual: null,
      status: { kind: 'live' },
      viewer: false,
      onEvent: off,
      onAuthored: off,
      onStatus: off,
      agentPresence: () => null,
    } as unknown as EngineProvider
  }
  return (
    <div className="mx-auto flex h-full w-full max-w-3xl flex-col gap-3 p-6">
      <div className="text-xs font-medium uppercase tracking-wide text-fg-tertiary">Note editor · live task-key linkification</div>
      <div className="min-h-[340px] flex-1 rounded-xl border border-border-subtle bg-layer-1 p-4">
        <Editor provider={providerRef.current} status={{ kind: 'live' }} />
      </div>
    </div>
  )
}

function ChatView() {
  return (
    <div className="mx-auto flex w-full max-w-3xl flex-col gap-4 p-6">
      <div className="text-xs font-medium uppercase tracking-wide text-fg-tertiary">Chat · Wake card & linkified task keys</div>
      <WakeCard
        id="wake-412"
        kind="wake"
        task="019a2071-0000-7000-8000-000000000412"
        taskKey="T-412"
        title="Linkify resolved task keys in chat, notes, and comments"
        reason="review"
        state="review"
        owner="agent:builder"
        reviewer="user"
        body="Finished T-12 and updated T-41 for item T-7. Left unknown NOPE-999 unlinked."
      />
      <MessageUser
        id="msg-u-1"
        session={LIVE_SESSION}
        text="Can you double-check T-12 and T-7 before we merge? Also ignore NOPE-999."
      />
      <MessageAssistant
        id="msg-a-1"
        session={LIVE_SESSION}
        open={false}
        text={
          'Checked **T-12** (backfill) and **T-7** (item) — both resolve cleanly and `T-12` inside inline code stays plain.\n\n- T-41 adds `@`-mentions to the composer\n- T-412 linkifies resolved keys only (NOPE-999 is untouched)'
        }
      />
    </div>
  )
}

function ComposerMentionView() {
  const hostRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    // Type "Check @T-4" into the real composer textarea so the @ picker opens live.
    const t = window.setTimeout(() => {
      const ta = hostRef.current?.querySelector<HTMLTextAreaElement>('textarea')
      if (!ta) return
      ta.focus()
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set
      setter?.call(ta, 'Check @T-4')
      ta.selectionStart = ta.selectionEnd = 'Check @T-4'.length
      ta.dispatchEvent(new Event('input', { bubbles: true }))
    }, 350)
    return () => window.clearTimeout(t)
  }, [])
  useDrafts.getState().setText(LIVE_SESSION, '')
  return (
    <div ref={hostRef} className="flex h-dvh flex-col justify-end bg-background p-4 pb-6">
      <div className="mx-auto w-full max-w-2xl">
        <Composer session={LIVE_SESSION} />
      </div>
    </div>
  )
}

function GraphView() {
  return (
    <div className="mx-auto flex h-dvh w-full max-w-5xl flex-col gap-4 p-6">
      <div className="text-xs font-medium uppercase tracking-wide text-fg-tertiary">Graph · Item & Task keys</div>
      <div className="min-h-0 flex-1 overflow-auto rounded-xl border border-border-subtle bg-layer-1 p-4">
        <ItemGraph items={FIXTURE_ITEMS} onOpen={() => {}} />
      </div>
    </div>
  )
}

function FixturePage() {
  switch (VIEW) {
    case 'detail':
      return <TaskDetail id="T-412" />
    case 'graph':
      return <GraphView />
    case 'chat':
      return <ChatView />
    case 'note':
      return <NoteView />
    case 'composer':
      return <ComposerMentionView />
    case 'board':
    default:
      return <Board />
  }
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex h-dvh min-w-0 flex-1 flex-col bg-background text-foreground">
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const tasksRoute = createRoute({ getParentRoute: () => root, path: '/tasks' })
const tasksIndex = createRoute({
  getParentRoute: () => tasksRoute,
  path: '/',
  component: FixturePage,
  validateSearch: parseBoardSearch,
})
const taskDetailRoute = createRoute({
  getParentRoute: () => tasksRoute,
  path: '/$id',
  component: () => <TaskDetail id="T-412" />,
})
const chatRoute = createRoute({ getParentRoute: () => root, path: '/c/$session', component: ChatView })
const router = createRouter({
  routeTree: root.addChildren([tasksRoute.addChildren([tasksIndex, taskDetailRoute]), chatRoute]),
  history: createMemoryHistory({
    initialEntries: [VIEW === 'board' ? '/tasks?view=board' : '/tasks'],
  }),
})

const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
