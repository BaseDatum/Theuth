// Wide note layout visual check, dev only: `bunx vite` then open `/src/dev/notes-wide-fixture.html?paper=page|wide&dark=1&rail=0`.
// A real Editor over a local Y.Doc (long prose, a wide table, a code block, an image) beside the real outline rail.
import '@/styles.css'
import { BlockNoteEditor } from '@blocknote/core'
import { blocksToYXmlFragment } from '@blocknote/core/yjs'
import { QueryClientProvider } from '@tanstack/react-query'
import { FRAGMENT, schema } from '@theuth/documents/schema'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { Awareness } from 'y-protocols/awareness'
import * as Y from 'yjs'
import { Editor } from '@/components/editor/Editor'
import { NoteOutline, useNoteHeadings, useNoteStats } from '@/components/notes/NoteOutline'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { EngineProvider } from '@/lib/doc/provider'
import { active } from '@/store/engine-scope'

const q = new URLSearchParams(location.search)
const WIDE = q.get('paper') === 'wide'
document.documentElement.classList.toggle('dark', q.get('dark') === '1')

const LOREM =
  'The staging cluster is rolled in three waves so that a bad image never reaches every node at once. Each wave drains its nodes, waits for the readiness probes of the workloads that were scheduled there to go green again, and only then hands over to the next wave; a failed probe stops the roll and pages whoever is on call. The whole procedure is idempotent, so re-running it after a stop picks up where it left off instead of starting over.'
const svg = (w: number, h: number) =>
  `data:image/svg+xml;utf8,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}"><defs><linearGradient id="g" x1="0" x2="1"><stop offset="0" stop-color="#7c3aed"/><stop offset="1" stop-color="#0ea5e9"/></linearGradient></defs><rect width="100%" height="100%" fill="url(#g)"/><text x="50%" y="50%" fill="#fff" font-size="36" text-anchor="middle" font-family="sans-serif">1400 x 420 screenshot</text></svg>`)}`
const row = (...cs: string[]) => ({ cells: cs.map((c) => [{ type: 'text', text: c, styles: {} }]) })

const BLOCKS = [
  { type: 'heading', props: { level: 1 }, content: 'Roll the staging cluster' },
  { type: 'paragraph', content: LOREM },
  { type: 'paragraph', content: LOREM },
  { type: 'heading', props: { level: 2 }, content: 'Capacity by region' },
  {
    type: 'table',
    content: {
      type: 'tableContent',
      rows: [
        row('Region', 'Nodes', 'vCPU', 'Memory', 'Disk', 'Workloads', 'p50 latency', 'p99 latency', 'Error budget'),
        row('us-east-1', '48', '1536', '6 TiB', '96 TiB', '412', '11 ms', '84 ms', '97.2 %'),
        row('eu-west-1', '32', '1024', '4 TiB', '64 TiB', '287', '14 ms', '102 ms', '99.1 %'),
        row('ap-south-1', '16', '512', '2 TiB', '32 TiB', '143', '38 ms', '211 ms', '94.8 %'),
      ],
    },
  },
  { type: 'paragraph', content: LOREM },
  { type: 'heading', props: { level: 2 }, content: 'The roll script' },
  {
    type: 'codeBlock',
    props: { language: 'bash' },
    content:
      'for wave in 1 2 3; do\n  kubectl drain --selector "wave=$wave" --ignore-daemonsets --delete-emptydir-data --timeout=10m --force --grace-period=60 --pod-selector "app notin (kube-dns,coredns,metrics-server)"\n  kubectl rollout status deployment --all --namespace staging --timeout=15m || { echo "wave $wave failed"; exit 1; }\ndone',
  },
  { type: 'heading', props: { level: 2 }, content: 'Dashboard' },
  { type: 'image', props: { url: svg(1400, 420), name: 'dashboard.svg', caption: 'Rollout dashboard during wave 2', showPreview: true } },
  { type: 'bulletListItem', content: 'Wave 1: canary nodes, 5 % of the fleet.', children: [{ type: 'bulletListItem', content: 'Held for ten minutes.' }] },
  { type: 'bulletListItem', content: 'Wave 2: half of the remaining nodes.' },
  { type: 'paragraph', content: LOREM },
]

const doc = new Y.Doc()
const headless = BlockNoteEditor.create({ schema })
headless.replaceBlocks(headless.document, BLOCKS as never)
blocksToYXmlFragment(headless, headless.document, doc.getXmlFragment(FRAGMENT))
const off = () => () => undefined
const provider = {
  id: 'widefixture',
  doc,
  awareness: new Awareness(doc),
  meta: { title: 'Roll the staging cluster', kind: 'note', members: [], links: [], agent: { color: '#7c3aed' } },
  status: { kind: 'live' },
  viewer: false,
  onEvent: off,
  onAuthored: off,
  onStatus: off,
  agentPresence: () => null,
} as unknown as EngineProvider

function Fixture() {
  const headings = useNoteHeadings(provider)
  const stats = useNoteStats(provider)
  return (
    <TooltipProvider>
      <div className="flex h-dvh flex-col">
        <header className="flex h-12 shrink-0 items-center border-b border-border-subtle px-4 text-sm font-medium">Roll the staging cluster ({WIDE ? 'wide' : 'page'})</header>
        <div className="flex min-h-0 flex-1">
          <div data-doc="widefixture" className="relative flex min-w-0 flex-1 flex-col">
            <Editor provider={provider} status={{ kind: 'live' }} wide={WIDE} />
          </div>
          {q.get('rail') !== '0' && (
            <aside className="w-[236px] shrink-0 overflow-y-auto border-l border-border-subtle bg-layer-1/35">
              <NoteOutline docId="widefixture" headings={headings} stats={stats} />
            </aside>
          )}
        </div>
      </div>
    </TooltipProvider>
  )
}

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <Fixture />
    </QueryClientProvider>
  </StrictMode>,
)
