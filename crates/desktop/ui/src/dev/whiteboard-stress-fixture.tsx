// 218 whiteboard performance stress fixture, dev only:
// `cd crates/desktop/ui && bunx vite` then open `/src/dev/whiteboard-stress-fixture.html`
// Query flags:
//   ?live=1 (default) | ?live=0   — toggle simulated live agent updates (1 card source every 200 ms)
//   ?theme=dark                   — dark theme
//   ?seed=42                      — PRNG seed (default 42)
//   ?cards=520                    — total cards (default 520, >= 500)
//   ?strict=0                     — disable StrictMode (default 0 so Profiler counts reflect real prod commits)
import '@/styles.css'
import { BlockNoteEditor } from '@blocknote/core'
import { blocksToYXmlFragment } from '@blocknote/core/yjs'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { FRAGMENT, schema } from '@theuth/documents/schema'
import { Profiler, StrictMode, type ProfilerOnRenderCallback } from 'react'
import { createRoot } from 'react-dom/client'
import * as Y from 'yjs'
import { TooltipProvider } from '@/components/ui/tooltip'
import { WhiteboardShell } from '@/components/whiteboard/WhiteboardView'
import { requirements } from '@/components/whiteboard/requirements'
import { pack, bboxOf, type Pt } from '@/components/whiteboard/ink/pack'
import { strokeValue } from '@/components/whiteboard/ink/stroke'
import type { CardKind, FrameColour, Id, InkColour, InkTool, Source, Stroke } from '@/components/whiteboard/canvas/model'
import { IN_PLACE, STICKY_MAX } from '@/components/whiteboard/canvas/ops'
import { encode as toBase64 } from '@/lib/base64'
import type { Api } from '@/rpc/bindings/client'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions, type Entry } from '@/store/sessions'

const tBootStart = performance.now()

const q = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', q.get('theme') === 'dark')
const LIVE_DEFAULT = q.get('live') !== '0'
const USE_STRICT = q.get('strict') === '1'
const SEED = Number(q.get('seed') ?? '42') || 42
const CARD_COUNT = Math.max(500, Number(q.get('cards') ?? '520') || 520)
const FRAME_COUNT = 12
const FRAME0_MEMBERS = 30
const LINK_COUNT = 120
const INK_MARK_COUNT = 240

// Deterministic PRNG (Mulberry32)
function makeRng(seed: number) {
  let a = seed >>> 0
  return () => {
    a |= 0
    a = (a + 0x6d2b79f5) | 0
    let t = Math.imul(a ^ (a >>> 15), 1 | a)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}
const rng = makeRng(SEED)
const padId = (prefix: string, n: number): Id => `${prefix}_${String(n).padStart(6, '0')}`

// ── Synthetic media (PNGs for images & snapshots, HTML pages for mocks, Yjs docs for notes) ──
function makePngBase64(seedIdx: number, w: number, h: number): string {
  const cv = document.createElement('canvas')
  cv.width = w
  cv.height = h
  const ctx = cv.getContext('2d')!
  const hue = (seedIdx * 47) % 360
  const grad = ctx.createLinearGradient(0, 0, w, h)
  grad.addColorStop(0, `hsl(${hue}, 55%, 24%)`)
  grad.addColorStop(1, `hsl(${(hue + 60) % 360}, 60%, 14%)`)
  ctx.fillStyle = grad
  ctx.fillRect(0, 0, w, h)
  // Draw geometric shapes & chart-like bars so PNG decode has non-trivial entropy
  ctx.fillStyle = `hsla(${(hue + 140) % 360}, 70%, 65%, 0.75)`
  for (let i = 0; i < 16; i++) {
    const bh = 40 + ((seedIdx * 31 + i * 53) % (h - 120))
    ctx.fillRect(24 + i * ((w - 48) / 16), h - 36 - bh, Math.max(8, (w - 48) / 20), bh)
  }
  ctx.fillStyle = '#ffffff'
  ctx.font = 'bold 28px system-ui, sans-serif'
  ctx.fillText(`Stress Asset #${seedIdx}`, 28, 48)
  const dataUrl = cv.toDataURL('image/png')
  return dataUrl.slice(dataUrl.indexOf(',') + 1)
}

const IMAGE_BLOBS: string[] = Array.from({ length: 8 }, (_, i) => makePngBase64(i, 640, 420))
const SNAP_BLOBS: string[] = Array.from({ length: 6 }, (_, i) => makePngBase64(i + 20, 480, 320))

function makeHtmlMock(idx: number): string {
  const hue = (idx * 37) % 360
  return `<!doctype html><html><head><style>
    body{margin:0;font:13px/1.45 system-ui,sans-serif;background:#0f172a;color:#e2e8f0;padding:16px}
    .hdr{display:flex;justify-content:space-between;align-items:center;border-bottom:1px solid #1e293b;padding-bottom:10px;margin-bottom:12px}
    .pill{background:hsl(${hue},70%,45%);color:#fff;padding:2px 8px;border-radius:99px;font-size:11px;font-weight:600}
    .grid{display:grid;grid-template-columns:1fr 1fr;gap:8px}
    .box{background:#1e293b;border-radius:8px;padding:10px}
    .val{font-size:20px;font-weight:700;color:hsl(${hue},80%,72%)}
  </style></head><body>
    <div class="hdr"><strong>Mock Surface #${idx}</strong><span class="pill">v${(idx % 3) + 1}</span></div>
    <div class="grid">
      <div class="box"><div>Conversion</div><div class="val">${(12 + (idx % 40)).toFixed(1)}%</div></div>
      <div class="box"><div>Latency p95</div><div class="val">${18 + (idx % 30)} ms</div></div>
      <div class="box"><div>Active</div><div class="val">${120 + idx * 7}</div></div>
      <div class="box"><div>Errors</div><div class="val">0.0${idx % 9}%</div></div>
    </div>
  </body></html>`
}

// Pre-build one reusable Yjs BlockNote note payload (so any note card opens live & editable immediately)
function buildNoteUpdateB64(title: string, body: string): string {
  const ydoc = new Y.Doc()
  const editor = BlockNoteEditor.create({ schema })
  const blocks = [
    { type: 'heading' as const, props: { level: 2 as const }, content: title },
    { type: 'paragraph' as const, content: body },
    { type: 'paragraph' as const, content: 'Type here to test live editing latency while 520 cards and 200ms updates run.' },
  ]
  blocksToYXmlFragment(editor, blocks as never, ydoc.getXmlFragment(FRAGMENT))
  return toBase64(Y.encodeStateAsUpdate(ydoc))
}

const NOTE_STATE_PRIMARY = buildNoteUpdateB64(
  'Architecture Note — Sprint 14',
  'Whiteboard rendering pipeline keeps React Flow viewport transforms on the compositor and isolates per-card updates.',
)
const NOTE_STATE_GENERIC = buildNoteUpdateB64(
  'Design Scratchpad',
  'Key constraints: 60fps pan/zoom, zero layout thrash, <16ms typing latency, live budget capped at 8 heavy surfaces.',
)

const GRAPH_TEMPLATES = [
  {
    root: 'card',
    elements: {
      card: { type: 'Card', props: { title: 'Checkout flow' }, children: ['g'] },
      g: {
        type: 'Graph',
        props: {
          direction: 'LR',
          nodes: [
            { id: 'cart', label: 'Cart', kind: 'rounded' },
            { id: 'ship', label: 'Shipping' },
            { id: 'pay', label: 'Payment', state: 'active' },
            { id: 'done', label: 'Confirmation', kind: 'pill', state: 'done' },
          ],
          edges: [
            { from: 'cart', to: 'ship' },
            { from: 'ship', to: 'pay', label: 'ok' },
            { from: 'pay', to: 'done', label: 'charged' },
          ],
        },
      },
    },
  },
  {
    root: 'card',
    elements: {
      card: { type: 'Card', props: { title: 'Sync pipeline' }, children: ['g'] },
      g: {
        type: 'Graph',
        props: {
          direction: 'TB',
          nodes: [
            { id: 'y', label: 'Y.Doc', kind: 'rounded' },
            { id: 'b', label: 'BoardSource' },
            { id: 'l', label: 'CanvasLiveStore', state: 'active' },
            { id: 'n', label: 'CardNode', kind: 'pill', state: 'done' },
          ],
          edges: [
            { from: 'y', to: 'b' },
            { from: 'b', to: 'l' },
            { from: 'l', to: 'n' },
          ],
        },
      },
    },
  },
]

const MERMAID_TEMPLATES = [
  'flowchart TD\n  A[Visit] --> B{Signed in?}\n  B -- yes --> C[Cart]\n  B -- no --> D[Sign in]\n  D --> C',
  'flowchart LR\n  Input --> Parse --> Index --> Render\n  Index --> Cache',
]

const EXCERPT_SNIPPET = `export function assignLod(cards: readonly Card[], opts: LodOpts) {
  const lod: Record<Id, Lod> = {}
  const budgeted: Card[] = []
  for (const c of cards) {
    const n = naturalLod(c, opts.zoom, opts.view)
    if (n === 'live' && BUDGETED.includes(c.kind)) budgeted.push(c)
    else lod[c.id] = n
  }
  budgeted.sort((a, b) => rank(b) - rank(a))
  let used = 0
  for (const c of budgeted) {
    if (used >= opts.budget && c.id !== opts.entered) {
      lod[c.id] = c.snap ? 'snapshot' : 'chip'
      continue
    }
    used++
    lod[c.id] = 'live'
  }
  return lod
}`

// ── Stub session, artifacts, and RPC client ──
const STRESS_SESSION = 'sess-wb-stress-01'
const artifactsMap = new Map<string, Artifact>()
const artifactHtmlB64 = new Map<string, string>()

for (let i = 0; i < 80; i++) {
  const callId = `page_call_${i}`
  const path = `/stress/pages/page_${i}.html`
  artifactsMap.set(callId, {
    call_id: callId,
    session: STRESS_SESSION,
    name: `page_${i}.html`,
    title: `Mock Page ${i}`,
    path,
    mime: 'text/html',
    bytes: 512,
    created_at: 1795570000000 + i * 1000,
  } as unknown as Artifact)
  artifactHtmlB64.set(path, toBase64(new TextEncoder().encode(makeHtmlMock(i))))
}

useSessions.getState().ensure(STRESS_SESSION)
const sampleEntries: Entry[] = [
  { id: 'e1', kind: 'user', text: 'Audit the whiteboard rendering loop for 500+ cards.', files: [], at: 1795570000000 } as unknown as Entry,
  { id: 'e2', kind: 'assistant', text: 'Profiling pan/zoom frame pacing, store fan-out, SVG ink tessellation, and CSS compositing layers.', at: 1795570010000 } as unknown as Entry,
  { id: 'e3', kind: 'user', text: 'Keep live cards within budget and never unmount off-screen iframes.', files: [], at: 1795570020000 } as unknown as Entry,
  { id: 'e4', kind: 'assistant', text: 'Confirmed: using lod.ts culled() shell and fine-grained CanvasLiveState selectors.', at: 1795570030000 } as unknown as Entry,
]
useSessions.setState((s) => ({
  sessions: {
    ...s.sessions,
    [STRESS_SESSION]: {
      ...s.sessions[STRESS_SESSION]!,
      title: 'Whiteboard Perf Session',
      entries: sampleEntries,
      artifacts: artifactsMap,
    },
  },
}))

const noteDocMeta = (id: string) => ({
  id,
  title: id === 'note_000001' ? 'Architecture Note' : `Note ${id}`,
  kind: 'note',
  created_at: 1795570000000,
  updated_at: 1795570000000,
  project: null,
  archived: false,
  agent: { name: 'theuth', color: '#7c3aed' },
})

const handleRpc = async (name: string, args: unknown[]): Promise<unknown> => {
  if (name === 'wb_blob_get') {
    const key = String(args[1] ?? '')
    if (key.startsWith('img/')) {
      const idx = Number(key.slice(4)) % IMAGE_BLOBS.length
      return { key, mime: 'image/png', data: IMAGE_BLOBS[idx]! }
    }
    if (key.startsWith('snap/')) {
      let hash = 0
      for (let i = 0; i < key.length; i++) hash = (hash * 31 + key.charCodeAt(i)) | 0
      return { key, mime: 'image/png', data: SNAP_BLOBS[Math.abs(hash) % SNAP_BLOBS.length]! }
    }
    return null
  }
  if (name === 'wb_blob_put') return null
  if (name === 'whiteboard_sessions') return []
  if (name === 'list_artifacts') return [...artifactsMap.values()]
  if (name === 'get_attachment') {
    const p = String(args[0] ?? '')
    return artifactHtmlB64.get(p) ?? ''
  }
  if (name === 'doc_open') {
    const id = String(args[0] ?? '')
    const state = id === 'note_000001' ? NOTE_STATE_PRIMARY : NOTE_STATE_GENERIC
    return { meta: noteDocMeta(id), state: [state], awareness: '', sv: '', server: null, dual: null }
  }
  if (name === 'doc_update' || name === 'doc_awareness') return null
  if (name === 'load_session') return { name: 'Whiteboard Perf Session', history: sampleEntries }
  if (name === 'list_models') return []
  if (name === 'vision_model') return null
  if (name.startsWith('list_')) return []
  return null
}

const api = new Proxy({} as Api, {
  get: (_, name: string) => (...args: unknown[]) => handleRpc(name, args),
})

const methods = [
  ...requirements.methods,
  'doc_open',
  'doc_update',
  'doc_awareness',
  'doc_subscribe',
  'doc_unsubscribe',
  'subscribe_topics',
  'unsubscribe_topics',
  'list_artifacts',
  'get_attachment',
  'load_session',
  'list_models',
  'vision_model',
]
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': {
    subscriptions: [
      { subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' },
      { subscribe: 'doc_subscribe', unsubscribe: 'doc_unsubscribe', notification: 'doc_subscribe' },
    ],
    events: [{ topic: 'document.changed', version: 1 }],
  },
} as never

const discoveryState = { phase: 'ready' as const, capabilities: null, document: discovery, unavailable: new Set<string>() }

const client = {
  generation: 1,
  state: 'open',
  discovery: discoveryState,
  onState: (cb: (s: string) => void) => {
    cb('open')
    return () => {}
  },
  onDiscovery: (cb: (d: typeof discoveryState) => void) => {
    cb(discoveryState)
    return () => {}
  },
  call: (method: string, params: unknown[]) => handleRpc(method, params),
  stream: async () => async () => {},
} as unknown as RpcClient

active().connection.setState({
  api,
  client,
  info: {} as never,
  discovery: discoveryState,
})

// ── Build the stress Y.Doc in a single transaction ──
function nested(fields: Record<string, unknown>): Y.Map<unknown> {
  const m = new Y.Map<unknown>()
  for (const [k, v] of Object.entries(fields)) if (v !== undefined) m.set(k, v)
  return m
}

const doc = new Y.Doc()
const frameIds: Id[] = []
const cardIds: Id[] = []
const cardBoxes = new Map<Id, { x: number; y: number; w: number; h: number; kind: CardKind }>()
const mutableCardIds: Id[] = []

const FRAME_COLOURS: FrameColour[] = ['blue', 'green', 'amber', 'red', 'violet', 'neutral']
const INK_COLOURS: InkColour[] = ['ink', 'red', 'blue', 'green', 'amber', 'violet']
const INK_TOOLS: InkTool[] = ['pen', 'monoline', 'marker']

// Weighted kind distribution for cards beyond the first 6 fixed slots in Frame 0
const KIND_POOL: CardKind[] = [
  'sticky', 'sticky', 'sticky', 'sticky', 'sticky', 'sticky', 'sticky', // ~27%
  'note', 'note', 'note', 'note',                                       // ~15%
  'diagram', 'diagram', 'diagram', 'diagram',                           // ~15%
  'page', 'page', 'page', 'page',                                       // ~15%
  'image', 'image', 'image',                                            // ~11%
  'excerpt', 'excerpt', 'excerpt',                                      // ~11%
  'terminal',                                                           // ~3%
  'session',                                                            // ~3%
]

let pageCounter = 0
let noteCounter = 0
let imageCounter = 0

function makeCardSpec(idx: number, forcedKind?: CardKind): { kind: CardKind; w: number; h: number; title: string; source: Source; multiVersion: boolean; hasSnap: boolean } {
  const kind = forcedKind ?? KIND_POOL[idx % KIND_POOL.length]!
  switch (kind) {
    case 'sticky':
      return {
        kind,
        w: 240,
        h: 170,
        title: `Sticky #${idx}`,
        source: {
          t: 'sticky',
          text: `Action item #${idx}: verify frame pacing under load, keep per-card subscriptions narrow, and preserve drag-to-pan rules.`,
        },
        multiVersion: false,
        hasSnap: false,
      }
    case 'note': {
      noteCounter++
      const noteDocId = padId('note', noteCounter)
      return {
        kind,
        w: 320,
        h: 240,
        title: noteCounter === 1 ? 'Architecture Note' : `Design Note #${noteCounter}`,
        source: { t: 'note', doc: noteDocId },
        multiVersion: false,
        hasSnap: idx > 6 && idx % 2 === 0,
      }
    }
    case 'diagram': {
      const isMermaid = idx % 3 === 0
      return {
        kind,
        w: 340,
        h: 250,
        title: `Diagram #${idx}`,
        source: {
          t: 'diagram',
          lang: isMermaid ? 'mermaid' : 'json-render',
          code: isMermaid ? MERMAID_TEMPLATES[idx % MERMAID_TEMPLATES.length]! : JSON.stringify(GRAPH_TEMPLATES[idx % GRAPH_TEMPLATES.length]!),
        },
        multiVersion: false,
        hasSnap: idx > 6 && idx % 3 !== 0,
      }
    }
    case 'page': {
      const pIdx = pageCounter++ % 80
      return {
        kind,
        w: 320,
        h: 240,
        title: `Mock Page #${idx}`,
        source: { t: 'page', session: STRESS_SESSION, call_id: `page_call_${pIdx}` },
        multiVersion: idx % 4 === 0,
        hasSnap: idx % 2 === 0,
      }
    }
    case 'image': {
      const imgIdx = imageCounter++ % IMAGE_BLOBS.length
      return {
        kind,
        w: 300,
        h: 210,
        title: `Asset Image #${idx}`,
        source: { t: 'image', blob: `img/${imgIdx}` },
        multiVersion: idx % 7 === 0,
        hasSnap: false,
      }
    }
    case 'excerpt':
      return {
        kind,
        w: 340,
        h: 240,
        title: `lod.ts #${idx}`,
        source: { t: 'excerpt', path: 'crates/desktop/ui/src/components/whiteboard/canvas/lod.ts', start: 48, end: 66, text: EXCERPT_SNIPPET, lang: 'ts' },
        multiVersion: false,
        hasSnap: false,
      }
    case 'terminal':
      return {
        kind,
        w: 300,
        h: 190,
        title: `Terminal #${idx}`,
        source: { t: 'terminal', session: STRESS_SESSION, job: `job_${idx}` },
        multiVersion: false,
        hasSnap: false,
      }
    case 'session':
      return {
        kind,
        w: 320,
        h: 230,
        title: `Session #${idx}`,
        source: { t: 'session', session: STRESS_SESSION },
        multiVersion: false,
        hasSnap: idx % 2 === 0,
      }
    default:
      return {
        kind: 'sticky',
        w: 240,
        h: 170,
        title: `Sticky #${idx}`,
        source: { t: 'sticky', text: `Fallback #${idx}` },
        multiVersion: false,
        hasSnap: false,
      }
  }
}

const FRAME0_ID = padId('frame', 0)
let dragCardId: Id = ''
let noteCardId: Id = ''
let stickyCardId: Id = ''

doc.transact(() => {
  const meta = doc.getMap<unknown>('meta')
  meta.set('v', 1)
  meta.set('created', 1795570000000)
  meta.set('bg', 'dots')

  const framesMap = doc.getMap<unknown>('frames')
  const cardsMap = doc.getMap<unknown>('cards')
  const linksMap = doc.getMap<unknown>('links')
  const inkMap = doc.getMap<unknown>('ink')
  const marksMap = doc.getMap<unknown>('marks')
  const aliasesMap = doc.getMap<unknown>('aliases')

  // 1. Create 12 frames arranged in a 4×3 grid
  const FRAME_STRIDE_X = 2500
  const FRAME_STRIDE_Y = 1850
  const COLS_PER_FRAME = 6
  const CELL_W = 370
  const CELL_H = 290
  const FRAME_PAD = 40
  const FRAME_TOP = 64

  for (let fi = 0; fi < FRAME_COUNT; fi++) {
    const fId = padId('frame', fi)
    frameIds.push(fId)
    const fCol = fi % 4
    const fRow = Math.floor(fi / 4)
    const fx = fCol * FRAME_STRIDE_X
    const fy = fRow * FRAME_STRIDE_Y
    const memberTarget = fi === 0 ? FRAME0_MEMBERS : 26
    const rows = Math.ceil(memberTarget / COLS_PER_FRAME)
    const fw = COLS_PER_FRAME * CELL_W + FRAME_PAD * 2 - 20
    const fh = rows * CELL_H + FRAME_TOP + FRAME_PAD
    framesMap.set(
      fId,
      nested({
        title: fi === 0 ? 'Sprint 14 — Core Flows (30 members)' : `Cluster ${fi + 1} — Subsystem`,
        x: fx,
        y: fy,
        w: fw,
        h: fh,
        colour: FRAME_COLOURS[fi % FRAME_COLOURS.length]!,
        by: 'owner',
      }),
    )
    aliasesMap.set(fId, `f${fi + 1}`)
  }

  // 2. Place cards into frames first, then loose cards around the board
  let cardIdx = 0
  const addStressCard = (x: number, y: number, frameId?: Id, forcedKind?: CardKind): Id => {
    const idx = cardIdx++
    const id = padId('card', idx)
    const spec = makeCardSpec(idx, forcedKind)
    const versions = new Y.Array<unknown>()
    const versionCount = spec.multiVersion ? 2 : 1
    const m = nested({
      kind: spec.kind,
      x,
      y,
      w: spec.w,
      h: spec.h,
      z: idx + 1,
      title: spec.title,
      state: idx % 29 === 0 ? 'dimmed' : 'live',
      tag: idx % 29 === 0 ? 'superseded' : undefined,
      frame: frameId,
      snap: spec.hasSnap ? { v: versionCount, at: 1795570100000, theme: 'light' } : undefined,
      by: 'owner',
    })
    m.set('versions', versions)
    cardsMap.set(id, m)
    if (spec.multiVersion) {
      versions.push([
        { source: spec.source, at: 1795570000000 + idx * 100, by: 'owner' },
        { source: spec.source, at: 1795570050000 + idx * 100, by: 'owner', note: 'iteration 2' },
      ])
    } else {
      versions.push([{ source: spec.source, at: 1795570000000 + idx * 100, by: 'owner' }])
    }
    aliasesMap.set(id, `c${idx + 1}`)
    cardIds.push(id)
    cardBoxes.set(id, { x, y, w: spec.w, h: spec.h, kind: spec.kind })
    if (spec.kind === 'sticky' || spec.kind === 'excerpt' || spec.kind === 'diagram') {
      mutableCardIds.push(id)
    }
    return id
  }

  // Frame 0: exactly 30 members; first 6 are fixed showcase kinds so Frame 0 has every kind on screen
  const frame0Kinds: (CardKind | undefined)[] = ['sticky', 'note', 'diagram', 'page', 'image', 'excerpt', 'terminal', 'session']
  for (let mi = 0; mi < FRAME0_MEMBERS; mi++) {
    const col = mi % COLS_PER_FRAME
    const row = Math.floor(mi / COLS_PER_FRAME)
    const x = FRAME_PAD + col * CELL_W
    const y = FRAME_TOP + row * CELL_H
    const id = addStressCard(x, y, FRAME0_ID, frame0Kinds[mi])
    if (mi === 0) stickyCardId = id
    if (mi === 1) noteCardId = id
    if (mi === 2) dragCardId = id
  }

  // Frames 1..11: 26 members each (= 286 cards; 316 framed total)
  for (let fi = 1; fi < FRAME_COUNT; fi++) {
    const fId = frameIds[fi]!
    const fCol = fi % 4
    const fRow = Math.floor(fi / 4)
    const fx = fCol * FRAME_STRIDE_X
    const fy = fRow * FRAME_STRIDE_Y
    for (let mi = 0; mi < 26; mi++) {
      const col = mi % COLS_PER_FRAME
      const row = Math.floor(mi / COLS_PER_FRAME)
      addStressCard(fx + FRAME_PAD + col * CELL_W, fy + FRAME_TOP + row * CELL_H, fId)
    }
  }

  // Loose cards below the frames until CARD_COUNT
  const looseStartY = 3 * FRAME_STRIDE_Y + 80
  let looseIdx = 0
  while (cardIdx < CARD_COUNT) {
    const col = looseIdx % 22
    const row = Math.floor(looseIdx / 22)
    addStressCard(col * 390, looseStartY + row * 310)
    looseIdx++
  }

  // 3. Create 120 links (mix of intra-frame, cross-frame, and loose)
  const LABELS = ['drives', 'blocks', 'depends on', 'feeds', 'replaces', undefined, undefined]
  const STYLES = ['solid', 'solid', 'solid', 'dashed'] as const
  const ARROWS = ['end', 'end', 'end', 'both', 'none'] as const
  for (let li = 0; li < LINK_COUNT; li++) {
    const lId = padId('link', li)
    let fromIdx: number
    let toIdx: number
    if (li < 24) {
      // Intra-Frame 0 links so they are visible immediately when zoomed on Frame 0
      fromIdx = li % (FRAME0_MEMBERS - 1)
      toIdx = (fromIdx + 1 + (li % 4)) % FRAME0_MEMBERS
    } else {
      fromIdx = Math.floor(rng() * cardIds.length)
      toIdx = (fromIdx + 1 + Math.floor(rng() * 19)) % cardIds.length
    }
    if (fromIdx === toIdx) toIdx = (toIdx + 1) % cardIds.length
    linksMap.set(
      lId,
      nested({
        from: cardIds[fromIdx]!,
        to: cardIds[toIdx]!,
        label: LABELS[li % LABELS.length],
        style: STYLES[li % STYLES.length],
        arrow: ARROWS[li % ARROWS.length],
        by: 'owner',
      }),
    )
    aliasesMap.set(lId, `l${li + 1}`)
  }

  // 4. Create 240 ink marks (card-anchored + free strokes, with realistic point curves)
  const makeStrokePoints = (x0: number, y0: number, spanX: number, spanY: number, count: number): Pt[] => {
    const pts: Pt[] = []
    for (let i = 0; i < count; i++) {
      const t = i / Math.max(1, count - 1)
      const x = x0 + t * spanX + Math.sin(t * Math.PI * 3) * 12
      const y = y0 + t * spanY + Math.cos(t * Math.PI * 2) * 10
      pts.push([x, y, 0.35 + 0.4 * Math.sin(t * Math.PI), i * 8])
    }
    return pts
  }

  for (let mi = 0; mi < INK_MARK_COUNT; mi++) {
    const sId = padId('stroke', mi)
    const mId = padId('mark', mi)
    const tool = INK_TOOLS[mi % INK_TOOLS.length]!
    const colour = INK_COLOURS[mi % INK_COLOURS.length]!
    const width = tool === 'marker' ? 6 : 2.8
    const anchored = mi % 3 !== 0 // 2/3 anchored to cards, 1/3 free canvas ink
    const targetCardId = anchored ? cardIds[(mi * 3) % cardIds.length]! : undefined
    const box = targetCardId ? cardBoxes.get(targetCardId)! : undefined
    const pts = box
      ? makeStrokePoints(20 + (mi % 4) * 35, 44 + (mi % 3) * 30, Math.min(140, box.w - 60), Math.min(60, box.h - 90), 22)
      : makeStrokePoints(
          mi < 40 ? 40 + (mi % 10) * 210 : (mi % 20) * 420,
          mi < 40 ? 40 + Math.floor(mi / 10) * 360 : Math.floor(mi / 20) * 420,
          120,
          48,
          24,
        )
    const first = pts[0]!
    const o: [number, number] = [first[0], first[1]]
    const bytes = pack(o, pts)
    const bb = bboxOf(pts, width / 2)
    const stroke: Stroke = {
      id: sId,
      pts: bytes,
      n: bytes.length / 6,
      o,
      bb,
      tool,
      colour,
      width,
      p: 1,
      at: 1795570200000 + mi * 5000,
      by: 'owner',
      ...(targetCardId && box ? { card: targetCardId, ver: 1, cs: [box.w, box.h] as [number, number] } : {}),
    }
    inkMap.set(sId, strokeValue(stroke))
    // Keep 20 marks fresh (unmarked) so freshInkSig / planSend exercise live clustering; rest are sent/pinned/answered
    if (mi >= 20) {
      const state = mi % 5 === 0 ? 'pinned' : mi % 4 === 0 ? 'answered' : 'sent'
      marksMap.set(
        mId,
        nested({
          strokes: [sId],
          card: targetCardId,
          ver: targetCardId ? 1 : undefined,
          bb: [...bb],
          state,
          sent_at: 1795570300000 + mi * 5000,
          to: [STRESS_SESSION],
          blob: false,
          by: 'owner',
        }),
      )
      aliasesMap.set(mId, `m${mi + 1}`)
    }
  }
})

// ── Live agent updates simulator (1 card's source every 200 ms) ──
let liveTimer: ReturnType<typeof setInterval> | null = null
let liveTick = 0
function applyAgentUpdate() {
  // Never mutate the primary note or sticky card currently being typed into during the typing test
  const id = mutableCardIds[liveTick % mutableCardIds.length]!
  liveTick++
  if (id === stickyCardId || id === noteCardId) return
  const cardsMap = doc.getMap<unknown>('cards')
  const m = cardsMap.get(id)
  if (!(m instanceof Y.Map)) return
  const kind = m.get('kind') as CardKind
  const versions = m.get('versions')
  if (!(versions instanceof Y.Array)) return
  let nextSource: Source | null = null
  if (kind === 'sticky') {
    nextSource = {
      t: 'sticky',
      text: `Live agent update #${liveTick}: telemetry confirms steady frame pacing and isolated card updates.`.slice(0, STICKY_MAX),
    }
  } else if (kind === 'excerpt') {
    nextSource = {
      t: 'excerpt',
      path: 'crates/desktop/ui/src/components/whiteboard/canvas/lod.ts',
      start: 48,
      end: 66,
      text: `// agent tick ${liveTick}\n${EXCERPT_SNIPPET}`,
      lang: 'ts',
    }
  } else if (kind === 'diagram') {
    const tmpl = GRAPH_TEMPLATES[liveTick % GRAPH_TEMPLATES.length]!
    nextSource = { t: 'diagram', lang: 'json-render', code: JSON.stringify(tmpl) }
  }
  if (!nextSource) return
  doc.transact(() => {
    const entry = { source: nextSource, at: Date.now(), by: `session:${STRESS_SESSION}` }
    if (IN_PLACE.includes(kind)) {
      if (versions.length > 0) versions.delete(0, versions.length)
      versions.insert(0, [entry])
    } else {
      versions.push([entry])
    }
  }, 'agent')
}

function setLive(on: boolean) {
  if (liveTimer !== null) {
    clearInterval(liveTimer)
    liveTimer = null
  }
  if (on) liveTimer = setInterval(applyAgentUpdate, 200)
}
setLive(LIVE_DEFAULT)

// ── React Profiler tracking ──
type CommitSample = { phase: string; actualDuration: number; baseDuration: number; commitTime: number }
const commitLog: CommitSample[] = []
const onProfilerRender: ProfilerOnRenderCallback = (_id, phase, actualDuration, baseDuration, _startTime, commitTime) => {
  commitLog.push({ phase, actualDuration, baseDuration, commitTime })
}

// ── Focus helper via native board.meta.focus (Canvas listens to meta.focus when follow is true) ──
function focusTarget(targetId: Id) {
  doc.transact(() => {
    doc.getMap<unknown>('meta').set('focus', { target: targetId, at: Date.now(), spotlight: false })
  }, 'agent')
}

// ── Expose deterministic stress harness API on window ──
const provider = { doc, meta: { title: 'Stress Whiteboard (520 cards)', kind: 'whiteboard' }, onStatus: () => () => {} }

const stressApi = {
  tBootStart,
  mountToInteractiveMs: -1,
  counts: { cards: cardIds.length, frames: frameIds.length, links: LINK_COUNT, inkMarks: INK_MARK_COUNT },
  ids: { frame0: FRAME0_ID, stickyCard: stickyCardId, noteCard: noteCardId, dragCard: dragCardId },
  setLive,
  getLiveTicks: () => liveTick,
  getInkCount: () => doc.getMap('ink').size,
  triggerOneUpdate: () => applyAgentUpdate(),
  focusTarget,
  resetProfiler: () => {
    commitLog.length = 0
  },
  getProfiler: () => ({
    count: commitLog.length,
    totalActualMs: commitLog.reduce((s, c) => s + c.actualDuration, 0),
    maxActualMs: commitLog.reduce((m, c) => Math.max(m, c.actualDuration), 0),
    mounts: commitLog.filter((c) => c.phase === 'mount').length,
    updates: commitLog.filter((c) => c.phase === 'update').length,
  }),
}
;(window as unknown as Record<string, unknown>).__wbStress = stressApi

function Fixture() {
  return (
    <TooltipProvider>
      <div className="h-dvh w-screen overflow-hidden">
        <Profiler id="whiteboard-shell" onRender={onProfilerRender}>
          <WhiteboardShell doc="wb-stress-fixture" provider={provider as never} frame="relative size-full overflow-hidden bg-background" embedded={false} />
        </Profiler>
      </div>
    </TooltipProvider>
  )
}

const router = createRouter({ routeTree: createRootRoute({ component: Fixture }), history: createMemoryHistory() })
const tree = (
  <QueryClientProvider client={active().qc}>
    <RouterProvider router={router} />
  </QueryClientProvider>
)

const tMountStart = performance.now()
createRoot(document.getElementById('root') as HTMLElement).render(USE_STRICT ? <StrictMode>{tree}</StrictMode> : tree)

// Measure mount-to-interactive: wait until the canvas + nodes are in DOM and 2 paint frames complete
const pollInteractive = () => {
  if (document.querySelector('.wb-canvas .react-flow__node')) {
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        stressApi.mountToInteractiveMs = performance.now() - tMountStart
        ;(stressApi as Record<string, unknown>).fixtureBuildMs = tMountStart - tBootStart
      })
    })
  } else {
    requestAnimationFrame(pollInteractive)
  }
}
requestAnimationFrame(pollInteractive)
