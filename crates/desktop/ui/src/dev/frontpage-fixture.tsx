// 249 live visual fixture, dev only:
//   bunx vite --host 127.0.0.1
//   /src/dev/frontpage-fixture.html?screen=deck&theme=light
//   /src/dev/frontpage-fixture.html?screen=deck&theme=dark
//   /src/dev/frontpage-fixture.html?screen=deck&theme=light&mobile=1
//   /src/dev/frontpage-fixture.html?screen=deck&theme=dark&mobile=1
//   /src/dev/frontpage-fixture.html?screen=config&theme=light
//   /src/dev/frontpage-fixture.html?screen=config&theme=dark
//   /src/dev/frontpage-fixture.html?screen=ask&theme=light
//   /src/dev/frontpage-fixture.html?screen=ask&theme=dark
// Renders the REAL `DeckView` (with the 5 front-page template sections), `FrontPageSettingsPanel`,
// `DeckNoteSection`, `AttachChip`, and `Composer` against typed fixtures matching design 249.

import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { Lock, Newspaper } from 'lucide-react'
import { StrictMode, useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { AttachChip } from '@/components/chat/AttachChip'
import { Composer } from '@/components/chat/Composer'
import { modelRequirements } from '@/components/chat/requirements'
import { DeckNoteSection } from '@/components/decks/deck-markdown'
import { DeckView } from '@/components/decks/DeckView'
import { FRONTPAGE_ASK_PROMPT } from '@/components/decks/frontpage-ask'
import {
  type FrontPageConfigData,
  type FrontPageFeedRow,
  type FrontPageModelPricing,
  setFrontpageLocalResolver,
} from '@/components/decks/frontpage-rpc'
import { FrontPageSettingsPanel } from '@/components/decks/FrontPageSettingsPanel'
import type { DeckDetail, DeckRuntimeStatus, DeckSnapshot, ScriptRevision } from '@/components/decks/types'
import type { DeckLiveState } from '@/components/decks/useDeckLive'
import { TooltipProvider } from '@/components/ui/tooltip'
import { type AttachRef, frontpageRef, marker } from '@/lib/attach'
import { useDrafts } from '@/lib/drafts'
import { attachRef } from '@/lib/pastes'
import type { Api } from '@/rpc/bindings/client'
import type { ModelInfo } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

const query = new URLSearchParams(location.search)
const rawScreen = query.get('screen')
const screen = rawScreen === 'ask' ? 'ask' : rawScreen === 'deck' ? 'deck' : 'config'
const isDark = query.get('theme') === 'dark' || location.hash.includes('dark')
const isPhoneFrame = query.get('mobile') === '1'
const isFallbackMode = query.get('fallback') === '1'
document.documentElement.classList.toggle('dark', isDark)

const DECK_ID = 'fp7cq2mz9x4kd1rw8tbn3e6hya'
const LEAD_STORY_ID = 'st-8e41c0a2d7'
const RUST_STORY_ID = 'st-4b92e1f3a0'
const GRID_STORY_ID = 'st-7c18d4e9b2'

const ITEM_ORBIT = 'it-5f0b9e13c2a47d68'
const ITEM_NORTHWIND = 'it-91c2a7b4e8f01d32'
const ITEM_KESTREL = 'it-3a7e19c5d0b84f11'
const ITEM_OSWIRE = 'it-6c2d81a4e9f72b05'
const ITEM_LATTICE = 'it-8e4f03c2a1d95b77'
const ITEM_LEDGER = 'it-1b9a72e6f0c43d88'
const ITEM_HARBOR = 'it-2d5c84a1b9e67f03'

const LEAD_REF: AttachRef = frontpageRef({
  type: 'story',
  deckId: DECK_ID,
  storyId: LEAD_STORY_ID,
  edition: 41,
  title: 'A reusable upper stage flies and lands for the first time',
  sourceCount: 3,
  deckTitle: 'My front page',
})

const CATALOG: ModelInfo[] = [
  { id: 'anthropic/claude-haiku-4-5', name: 'Claude Haiku 4.5', provider: 'anthropic', context: 200_000, reasoning: false, image: true, efforts: [], budget_min: null, budget_max: null, local: false },
  { id: 'openai/gpt-5.2-mini', name: 'GPT-5.2 Mini', provider: 'openai', context: 200_000, reasoning: true, image: true, efforts: ['low', 'medium'], budget_min: null, budget_max: null, local: false },
  { id: 'anthropic/claude-sonnet-4-7', name: 'Claude Sonnet 4.7', provider: 'anthropic', context: 200_000, reasoning: true, image: true, efforts: ['low', 'medium', 'high'], budget_min: null, budget_max: null, local: false },
  { id: 'ollama/qwen3-14b', name: 'Qwen3 14B', provider: 'ollama', context: 128_000, reasoning: false, image: false, efforts: [], budget_min: null, budget_max: null, local: true },
]

const MODELS_WITH_PRICING: FrontPageModelPricing[] = [
  {
    id: 'default',
    label: 'Default',
    note: '· my subagent model (claude-haiku-4.5)',
    isDefault: true,
    inputPerMillionUsd: 1.0,
    outputPerMillionUsd: 5.0,
  },
  {
    id: 'openai/gpt-5.2-mini',
    label: 'gpt-5.2-mini',
    inputPerMillionUsd: 0.6,
    outputPerMillionUsd: 3.0,
  },
  {
    id: 'anthropic/claude-sonnet-4-7',
    label: 'claude-sonnet-4.7',
    inputPerMillionUsd: 3.0,
    outputPerMillionUsd: 15.0,
  },
  {
    id: 'ollama/qwen3-14b',
    label: 'local · qwen3-14b',
    note: '(this Mac)',
    local: true,
    inputPerMillionUsd: 0,
    outputPerMillionUsd: 0,
  },
]

const SAMPLE_FEEDS: FrontPageFeedRow[] = [
  { id: 'f-1', url: 'https://orbitweekly.example/feed', title: 'Orbit Weekly', weight: 'more', muted: false, outcome: 'ok', items_24h: 14 },
  { id: 'f-2', url: 'https://kestrel.example/atom.xml', title: 'Kestrel Science', weight: 'more', muted: false, outcome: 'not_modified', items_24h: 6 },
  { id: 'f-3', url: 'https://northwind.example/rss', title: 'Northwind Tech', weight: 'normal', muted: false, outcome: 'ok', items_24h: 22 },
  { id: 'f-4', url: 'https://ledger.example/markets.rss', title: 'The Ledger', weight: 'normal', muted: false, outcome: 'ok', summary_only: true, items_24h: 9 },
  { id: 'f-5', url: 'https://oswire.example/feed.json', title: 'Open Source Wire', weight: 'normal', muted: false, outcome: 'rate_limited', next_try_at: '2026-12-16T14:52:00', items_24h: 11 },
  { id: 'f-6', url: 'https://lattice.example/index.xml', title: 'Lattice', weight: 'more', muted: false, outcome: 'ok', items_24h: 2 },
  { id: 'f-7', url: 'https://harbordaily.example/local.rss', title: 'Harbor Daily', weight: 'less', muted: false, outcome: 'ok', items_24h: 31 },
  { id: 'f-8', url: 'https://celebroundup.example/rss', title: 'Celeb Roundup', weight: 'normal', muted: true, outcome: 'ok', items_24h: 48 },
  { id: 'f-9', url: 'https://pixelalmanac.example/feed', title: 'Pixel Almanac', weight: 'normal', muted: false, outcome: 'gone', dead_since: '2026-12-12T00:00:00Z', items_24h: 0 },
  ...Array.from({ length: 14 }, (_, i) => ({
    id: `f-${i + 10}`,
    url: `https://journal-${i + 1}.example/rss.xml`,
    title: `Journal ${i + 1}`,
    weight: 'normal' as const,
    muted: false,
    outcome: 'ok' as const,
    items_24h: 3 + (i % 7),
  })),
]

const INITIAL_CONFIG: FrontPageConfigData = {
  feeds: SAMPLE_FEEDS,
  model: null,
  brief:
    "I care about space launches, Rust and local-first software, and my city's transit and housing. Skip celebrity and sports news. Prefer primary sources, and say when a story has only one source.",
  limits: {
    input_tokens: 30_000,
    output_tokens: 2_500,
    usd_per_edition: 0.05,
    usd_per_day: 0.5,
    editions_per_day: 24,
    min_gap_min: 60,
    window_hours: 48,
    max_items: 150,
  },
  spend: {
    day: '2026-12-16',
    usd: 0.21,
    editions: 6,
    cap_usd: 0.5,
  },
  window_item_count: 142,
  last_import: {
    filename: 'reader-export.opml',
    total: 41,
    skipped: 18,
    added: 23,
  },
}

const FRONTPAGE_DATA = {
  frontpage: {
    edition: { n: 41, timeLabel: '14:05', storyCount: 6 },
    stories: {
      [LEAD_STORY_ID]: { id: LEAD_STORY_ID, headline: 'A reusable upper stage flies and lands for the first time', edition: 41, sourceCount: 3 },
      [RUST_STORY_ID]: { id: RUST_STORY_ID, headline: 'Rust 1.94 stabilises async closures in traits', edition: 41, sourceCount: 2 },
      [GRID_STORY_ID]: { id: GRID_STORY_ID, headline: 'Grid operator delays battery-storage auction by one quarter', edition: 41, sourceCount: 2 },
    },
    items: {
      [ITEM_ORBIT]: { id: ITEM_ORBIT, title: 'Petrel upper stage returns to the pad after 41-minute flight', feed: 'Orbit Weekly', publishedLabel: 'Dec 15 21:04' },
      [ITEM_NORTHWIND]: { id: ITEM_NORTHWIND, title: 'Halcyon lands Petrel upper stage after lifting-body entry', feed: 'Northwind Tech', publishedLabel: 'Dec 15 22:10' },
      [ITEM_KESTREL]: { id: ITEM_KESTREL, title: 'Empty payload and unverified heat shield cloud Petrel test', feed: 'Kestrel Science', publishedLabel: 'Dec 16 07:15', summaryOnly: true },
      [ITEM_OSWIRE]: { id: ITEM_OSWIRE, title: 'Rust 1.94 stabilises async closures in traits', feed: 'Open Source Wire', publishedLabel: 'Dec 16 11:20' },
      [ITEM_LATTICE]: { id: ITEM_LATTICE, title: 'Zero-box async closures arrive in Rust 1.94', feed: 'Lattice', publishedLabel: 'Dec 16 11:05' },
      [ITEM_LEDGER]: { id: ITEM_LEDGER, title: 'Grid operator delays battery-storage auction by one quarter', feed: 'The Ledger', publishedLabel: 'Dec 16 13:48', summaryOnly: true },
      [ITEM_HARBOR]: { id: ITEM_HARBOR, title: 'Fourteen bidders seek extension on battery-storage auction', feed: 'Harbor Daily', publishedLabel: 'Dec 16 13:12' },
    },
  },
}

const LEAD_MD = [
  `Halcyon Launch says its Petrel upper stage returned to the pad after a 41-minute flight on Tuesday. [Orbit Weekly](https://orbitweekly.example/petrel "theuth://decks/${DECK_ID}/items/${ITEM_ORBIT}") [Northwind Tech](https://northwind.example/petrel "theuth://decks/${DECK_ID}/items/${ITEM_NORTHWIND}")`,
  '',
  `Kestrel Science notes the stage flew empty and that Halcyon has not released heat-shield inspection results. [Kestrel Science](https://kestrel.example/petrel "theuth://decks/${DECK_ID}/items/${ITEM_KESTREL}")`,
  '',
  `[Ask about this](theuth://decks/${DECK_ID}/stories/${LEAD_STORY_ID}@41)`,
].join('\n')

const STORY_A_MD = [
  `The release lets trait methods take async closures without boxing, the project's announcement says. [Open Source Wire](https://oswire.example/rust-194 "theuth://decks/${DECK_ID}/items/${ITEM_OSWIRE}") [Lattice](https://lattice.example/rust-194 "theuth://decks/${DECK_ID}/items/${ITEM_LATTICE}")`,
  '',
  `[Ask about this](theuth://decks/${DECK_ID}/stories/${RUST_STORY_ID}@41)`,
].join('\n')

const STORY_B_MD = [
  `The Ledger reports the auction moves to the second quarter after 14 bidders asked for more time. [The Ledger](https://ledger.example/auction "theuth://decks/${DECK_ID}/items/${ITEM_LEDGER}") [Harbor Daily](https://harbordaily.example/auction "theuth://decks/${DECK_ID}/items/${ITEM_HARBOR}")`,
  '',
  `[Ask about this](theuth://decks/${DECK_ID}/stories/${GRID_STORY_ID}@41)`,
].join('\n')

// Seed stub connection + composer draft for the Ask-about-this screen
const CHAT_SESSION = '00000000-0000-4000-8000-0000000f9249'
const ok = <T,>(v: T) => Promise.resolve(v)
const info = { default_model: CATALOG[0]!.id, default_effort: null, favorite_models: [] }
const api = new Proxy(
  {
    info: () => ok(info),
    list_models: () => ok(CATALOG),
    list_skills: () => ok([]),
    vision_model: () => ok(null),
    list_sessions: () => ok([]),
    deck_list: () => ok([]),
    list_projects: () => ok([]),
    voice_status: () => ok({ model: { state: 'ready' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: [] }),
    list_mcp: () => ok([]),
  } as unknown as Api,
  { get: (t, name: string) => (t as unknown as Record<string, unknown>)[name] ?? (async () => ({})) },
)
const methods = [...modelRequirements.methods, 'list_skills', 'vision_model', 'voice_status', 'list_mcp', 'subscribe_topics', 'unsubscribe_topics']
const discovery = {
  methods: methods.map((name) => ({ name, params: [], result: {} })),
  'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
} as never
active().connection.setState({ api, client: {} as RpcClient, info: info as never, discovery: { phase: 'ready', capabilities: null, document: discovery, unavailable: new Set() } })
useSessions.getState().ensure(CHAT_SESSION)
useSessions.setState((s) => ({ sessions: { ...s.sessions, [CHAT_SESSION]: { ...s.sessions[CHAT_SESSION]!, model: 'anthropic/claude-sonnet-4-7', effort: null } } }))
useDrafts.getState().set(CHAT_SESSION, {
  text: FRONTPAGE_ASK_PROMPT,
  pastes: attachRef(LEAD_REF, new Map()),
})
setFrontpageLocalResolver((ref) => ({
  status: 'ok',
  kind: 'story',
  ref,
  deck: { id: DECK_ID, title: 'My front page' },
  edition: { n: 41, at: '2026-12-16T14:05:00Z', model: 'claude-haiku-4.5' },
  headline: LEAD_REF.title,
  sentences: [],
  items: [
    { ref: `theuth://decks/${DECK_ID}/items/${ITEM_ORBIT}`, title: 'Petrel flight', link: 'https://orbitweekly.example/petrel', feed: 'Orbit Weekly' },
    { ref: `theuth://decks/${DECK_ID}/items/${ITEM_NORTHWIND}`, title: 'Pad landing', link: 'https://northwind.example/petrel', feed: 'Northwind Tech' },
    { ref: `theuth://decks/${DECK_ID}/items/${ITEM_KESTREL}`, title: 'Heat shield', link: 'https://kestrel.example/petrel', feed: 'Kestrel Science' },
  ],
}))

function ConfigScreen() {
  const [cfg, setCfg] = useState<FrontPageConfigData>(INITIAL_CONFIG)
  return (
    <div className="min-h-screen bg-background text-foreground">
      <header className="flex h-12 items-center gap-2.5 border-b border-border px-4 text-xs sm:px-5">
        <span className="text-fg-secondary">
          Decks / <strong className="font-semibold text-foreground">My front page</strong> / Settings
        </span>
        <div className="flex-1" />
        <span className="rounded border border-border px-1.5 py-0.5 font-mono text-[10px] text-fg-secondary">
          openui
        </span>
        <span className="hidden text-fg-secondary sm:inline">
          section s5 · changes are declared actions, never a new script revision
        </span>
      </header>
      <main className="mx-auto max-w-[1120px] px-3 py-4 sm:px-5 sm:py-5">
        <FrontPageSettingsPanel
          deckId={DECK_ID}
          deckTitle="My front page"
          config={cfg}
          models={MODELS_WITH_PRICING}
          runtimeSummary={{ state: 'live', interval_secs: 1800 }}
          activeScript={{
            deck_id: DECK_ID,
            rev: 3,
            code: '',
            code_sha256: '',
            revision_sha256: '',
            declared_actions: [],
            mode: 'oneshot',
            interval_secs: 1800,
            status: 'approved',
            proposed_by: 'owner',
            change_summary: '',
            created_at: '2026-12-16T10:00:00Z',
          }}
          invokeAction={async (action, args) => {
            if (action === 'set_feed') {
              setCfg((prev) => ({
                ...prev,
                feeds: prev.feeds.map((f) =>
                  f.id === args.feed_id
                    ? {
                        ...f,
                        ...(typeof args.weight === 'string' ? { weight: args.weight as FrontPageFeedRow['weight'] } : {}),
                        ...(typeof args.muted === 'boolean' ? { muted: args.muted } : {}),
                      }
                    : f,
                ),
              }))
            } else if (action === 'set_model') {
              setCfg((prev) => ({ ...prev, model: (args.model as string | null) ?? null }))
            } else if (action === 'set_brief') {
              setCfg((prev) => ({ ...prev, brief: String(args.brief ?? '') }))
            }
            return { ok: true, action, request_id: 'fixture', private: false, cached: false, run_epoch: 1, script_rev: 3 }
          }}
          onChangeSchedule={async () => {}}
          onClose={() => {}}
        />
      </main>
    </div>
  )
}

function AskScreen() {
  const [attachedRef, setAttachedRef] = useState<AttachRef>(LEAD_REF)

  // Open the source chip hover menu on the Open Source Wire chip on mount so desktop screenshot matches mock.
  useEffect(() => {
    const t = setTimeout(() => {
      const chip = document.querySelector(`[data-frontpage-source-chip="${ITEM_OSWIRE}"]`)
      if (chip) {
        chip.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }))
      }
    }, 150)
    return () => clearTimeout(t)
  }, [])

  const handleAsk = (ref: AttachRef) => {
    setAttachedRef(ref)
    useDrafts.getState().set(CHAT_SESSION, {
      text: FRONTPAGE_ASK_PROMPT,
      pastes: attachRef(ref, new Map()),
    })
  }

  return (
    <div className="flex min-h-screen flex-col bg-background text-foreground lg:flex-row">
      {/* Left pane: Front page deck */}
      <section className="flex min-w-0 flex-col border-b border-border lg:w-[650px] lg:shrink-0 lg:border-r lg:border-b-0">
        <header className="flex h-12 shrink-0 items-center gap-2.5 border-b border-border px-4 text-xs">
          <span className="text-fg-secondary">
            Decks / <strong className="font-semibold text-foreground">My front page</strong>
          </span>
          <span className="inline-flex h-6 items-center gap-1.5 rounded-full bg-success-bg px-2.5 text-[11.5px] font-semibold text-success">
            <span className="size-1.5 rounded-full bg-success" />
            live · next fetch 14:35
          </span>
          <div className="flex-1" />
          <span className="hidden text-fg-secondary sm:inline">Edition 41 ▾</span>
        </header>

        <div className="flex flex-col gap-3.5 p-3.5 sm:p-4">
          {/* s1 Masthead & lead */}
          <div className="overflow-hidden rounded-xl border border-border bg-card">
            <div className="flex items-center gap-2 border-b border-border px-3.5 py-2 text-[11.5px] text-fg-secondary">
              <span className="rounded border border-border px-1 font-mono text-[10px]">note</span>
              <strong className="font-semibold text-foreground">Masthead &amp; lead</strong>
              <span>· s1</span>
            </div>
            <div className="flex flex-wrap items-end gap-2 border-b-[3px] border-double border-border px-4 pt-3.5 pb-2 sm:px-5">
              <h1 className="font-serif text-2xl font-bold tracking-tight text-foreground">My front page</h1>
              <div className="ml-auto text-right text-[11.5px] text-fg-secondary">
                <div className="font-semibold text-foreground">Wednesday, 16 December</div>
                <div>Edition 41 · 14:05 · 9 new since 13:05</div>
              </div>
            </div>
            <div className="px-4 py-3.5 sm:px-5">
              <div className="text-[10.5px] font-bold tracking-widest text-danger uppercase">Lead · 3 sources</div>
              <h2 className="mt-1.5 font-serif text-[22px] leading-tight font-bold tracking-tight text-foreground sm:text-[26px]">
                A reusable upper stage flies and lands for the first time
              </h2>
              <p className="mt-1.5 mb-3 font-serif text-[15px] leading-snug text-fg-secondary">
                The test carried no payload, and the data that matters most, heat-shield wear, has not been published.
              </p>
              <div className="font-serif text-[14.5px] leading-relaxed text-foreground">
                <DeckNoteSection
                  content={LEAD_MD}
                  data={FRONTPAGE_DATA}
                  deckId={DECK_ID}
                  deckTitle="My front page"
                  highlightedAnchor={{ type: 'story', id: LEAD_STORY_ID, edition: 41 }}
                  onAskAbout={handleAsk}
                />
              </div>
            </div>
          </div>

          {/* s2 Stories */}
          <div className="rounded-xl border border-border bg-card">
            <div className="flex items-center gap-2 border-b border-border px-3.5 py-2 text-[11.5px] text-fg-secondary">
              <span className="rounded border border-border px-1 font-mono text-[10px]">note</span>
              <strong className="font-semibold text-foreground">Stories</strong>
              <span>· s2</span>
            </div>
            <div className="grid grid-cols-1 divide-y divide-border sm:grid-cols-2 sm:divide-x sm:divide-y-0">
              <article className="p-4">
                <div className="mb-1.5 flex items-center gap-2">
                  <span className="inline-flex h-4.5 items-center rounded bg-info-bg px-1.5 text-[10px] font-semibold tracking-wider text-info uppercase">
                    New
                  </span>
                  <span className="text-[11px] text-fg-secondary">2 sources · 11:20</span>
                </div>
                <h3 className="mb-1.5 font-serif text-base leading-snug font-bold text-foreground">
                  Rust 1.94 stabilises async closures in traits
                </h3>
                <div className="font-serif text-[13.5px] leading-relaxed text-foreground">
                  <DeckNoteSection
                    content={STORY_A_MD}
                    data={FRONTPAGE_DATA}
                    deckId={DECK_ID}
                    deckTitle="My front page"
                    onAskAbout={handleAsk}
                  />
                </div>
              </article>

              <article className="p-4">
                <div className="mb-1.5 flex items-center gap-2">
                  <span className="inline-flex h-4.5 items-center rounded bg-warning-bg px-1.5 text-[10px] font-semibold tracking-wider text-warning uppercase">
                    Updated
                  </span>
                  <span className="text-[11px] text-fg-secondary">2 sources · 13:48</span>
                </div>
                <h3 className="mb-1.5 font-serif text-base leading-snug font-bold text-foreground">
                  Grid operator delays battery-storage auction by one quarter
                </h3>
                <div className="font-serif text-[13.5px] leading-relaxed text-foreground">
                  <DeckNoteSection
                    content={STORY_B_MD}
                    data={FRONTPAGE_DATA}
                    deckId={DECK_ID}
                    deckTitle="My front page"
                    onAskAbout={handleAsk}
                  />
                </div>
              </article>
            </div>
            <p className="border-t border-border px-4 py-2.5 text-[11.5px] text-fg-secondary">
              Source chips keep opening the article; hovering one offers Open original, Ask about this item, and Copy link.
            </p>
          </div>
        </div>
      </section>

      {/* Right pane: Chat beside My front page */}
      <section className="flex min-w-0 flex-1 flex-col bg-card">
        <header className="flex h-12 shrink-0 items-center gap-2 border-b border-border px-4 text-xs sm:px-5">
          <span className="truncate text-fg-secondary">
            <strong className="font-semibold text-foreground">Petrel upper stage flight</strong> · new chat beside My front page
          </span>
          <div className="flex-1" />
          <span className="hidden h-5.5 items-center rounded-full bg-layer-2 px-2.5 text-[11px] font-medium text-fg-secondary sm:inline-flex">
            claude-sonnet-4.7
          </span>
          <span className="inline-flex h-5.5 items-center rounded-full bg-layer-2 px-2 text-[11px] font-medium text-fg-secondary">
            $0.04
          </span>
        </header>

        <div className="flex flex-1 flex-col gap-4 p-4 sm:px-7 sm:py-5">
          {/* Attached frontpage card + chip preview */}
          <div className="flex max-w-full min-w-0 flex-col items-end gap-2 self-end">
            <div className="flex max-w-full min-w-0 items-center gap-2.5 rounded-xl border border-border bg-background px-3 py-2 sm:max-w-[520px]">
              <div className="flex size-7 shrink-0 items-center justify-center rounded-lg bg-accent text-foreground">
                <Newspaper className="size-4" />
              </div>
              <div className="min-w-0">
                <div className="text-[9.5px] font-semibold tracking-wider text-fg-accent uppercase">
                  Front page · {attachedRef.meta.split(' · ')[0] || 'story'}
                </div>
                <div className="truncate text-xs font-semibold text-foreground">{attachedRef.title}</div>
                <div className="truncate text-[11px] text-fg-secondary">
                  {attachedRef.meta.replace(/^(?:story|item|edition) · /, '')}
                </div>
              </div>
            </div>
            <AttachChip item={attachedRef} />
            <div className="max-w-full rounded-2xl rounded-br-sm bg-layer-2 px-3.5 py-2 text-xs leading-relaxed break-words text-foreground sm:text-[13.5px]">
              {FRONTPAGE_ASK_PROMPT}
            </div>
          </div>

          {/* Agent response preview */}
          <div className="flex flex-wrap items-center gap-2 rounded-lg border border-border bg-background px-3 py-2 text-xs text-fg-secondary">
            <span>▸ Looked up the story and read its 3 articles</span>
            <span className="flex-1" />
            <code className="font-mono text-[11px] text-foreground">frontpage_get · article_read</code>
            <span className="rounded bg-success-bg px-1.5 py-0.5 text-[10px] font-semibold text-success uppercase">2 read</span>
            <span className="rounded bg-warning-bg px-1.5 py-0.5 text-[10px] font-semibold text-warning uppercase">1 paywalled</span>
          </div>

          <div className="space-y-2.5 text-xs leading-relaxed text-foreground sm:text-[13.5px]">
            <p>
              Halcyon Launch flew its Petrel upper stage on Tuesday and brought it back to the pad after 41 minutes. It is
              the first time this stage has flown to orbital speed and landed intact.
            </p>
            <div className="flex items-start gap-2 rounded-lg bg-warning-bg px-3 py-2 text-xs text-warning">
              <Lock className="mt-0.5 size-3.5 shrink-0" aria-hidden="true" />
              <span className="text-foreground">Kestrel Science&apos;s article is paywalled, so only its feed summary was used.</span>
            </div>
          </div>

          {/* Real Composer with prefilled frontpage chip + editable prompt (never auto-sent) */}
          <div className="mt-auto min-w-0 pt-2">
            <Composer session={CHAT_SESSION} autoFocus={false} />
          </div>

          <div className="rounded-lg border border-dashed border-border px-3 py-2 text-[11px] text-fg-secondary">
            Wire marker line (§9.5):
            <code className="mt-1 block font-mono text-[10.5px] break-all text-foreground">{marker(attachedRef)}</code>
          </div>
        </div>
      </section>
    </div>
  )
}

const TEMPLATE_SOURCES_JSON = JSON.stringify({
  root: 'root',
  elements: {
    root: {
      type: 'Stack',
      props: { direction: 'vertical', gap: 'md' },
      children: ['summary', 'feeds_table', 'spend_progress', 'spend_kv', 'actions'],
    },
    summary: {
      type: 'Text',
      props: { text: '{{sources.summary|0 feeds · waiting for first fetch}}', variant: 'muted' },
    },
    feeds_table: {
      type: 'Table',
      bind: 'sources.table',
      props: { columns: ['Feed', 'Status', '24 h', 'Next fetch'], rows: [] },
    },
    spend_progress: {
      type: 'Progress',
      bind: 'spend.meter',
      props: { label: 'Today · $0.00 of $0.50', value: 0, max: 100 },
    },
    spend_kv: {
      type: 'KeyValueList',
      bind: 'spend.details',
      props: { items: [] },
    },
    actions: {
      type: 'Stack',
      props: { direction: 'horizontal', gap: 'sm' },
      children: ['btn_write_now'],
    },
    btn_write_now: {
      type: 'ActionButton',
      props: { action: 'write_now', label: 'Write now', args_json: '{}', tone: 'default' },
    },
  },
})

const TEMPLATE_SETTINGS_OPENUI = [
  'live = Query("deck_data", {}, {})',
  'st = Query("deck_status", {}, {})',
  'root = Card([TextContent("Configure feeds, OPML import/export, model, editorial brief, cadence, and budgets using Settings in the toolbar above.")])',
].join('\n')

function DeckScreen() {
  const [cfg, setCfg] = useState<FrontPageConfigData>(INITIAL_CONFIG)

  const bannerMd = isFallbackMode
    ? "> **Couldn't write a new edition** (provider timeout). Showing edition 41 from 14:05 and 6 new items. Next try 15:10."
    : ''

  const mastheadMd = [
    '## My front page',
    `**Edition 41** · 14:05 · 9 new since 13:05 · ${cfg.feeds.length} feeds · written by claude-haiku-4.5 · $0.031 · [Previous edition](theuth://decks/${DECK_ID}/editions/40)`,
  ].join('\n')

  const leadMd = [
    '**LEAD · 3 sources**',
    '### A reusable upper stage flies and lands for the first time',
    '_The test carried no payload, and the data that matters most, heat-shield wear, has not been published._',
    `Halcyon Launch says its Petrel upper stage returned to the pad after a 41-minute flight on Tuesday. [Orbit Weekly](https://orbitweekly.example/petrel "theuth://decks/${DECK_ID}/items/${ITEM_ORBIT}") [Northwind Tech](https://northwind.example/petrel "theuth://decks/${DECK_ID}/items/${ITEM_NORTHWIND}")`,
    `Kestrel Science notes the stage flew empty and that Halcyon has not released heat-shield inspection results. [Kestrel Science](https://kestrel.example/petrel "theuth://decks/${DECK_ID}/items/${ITEM_KESTREL}")`,
    '**NEW** · Covered by Orbit Weekly, Northwind Tech, Kestrel Science',
    `[Ask about this](theuth://decks/${DECK_ID}/stories/${LEAD_STORY_ID}@41)`,
    '---\n_1 sentence withheld (unsupported) · every link opens the original item_',
  ].join('\n\n')

  const storiesMd = [
    [
      '**NEW** · 2 sources',
      '### Rust 1.94 stabilises async closures in traits',
      `The release lets trait methods take async closures without boxing, the project's announcement says. [Open Source Wire](https://oswire.example/rust-194 "theuth://decks/${DECK_ID}/items/${ITEM_OSWIRE}") [Lattice](https://lattice.example/rust-194 "theuth://decks/${DECK_ID}/items/${ITEM_LATTICE}")`,
      `[Ask about this](theuth://decks/${DECK_ID}/stories/${RUST_STORY_ID}@41)`,
    ].join('\n\n'),
    [
      '**UPDATED** · 2 sources',
      '### Grid operator delays battery-storage auction by one quarter',
      `The Ledger reports the auction moves to the second quarter after 14 bidders asked for more time. [The Ledger](https://ledger.example/auction "theuth://decks/${DECK_ID}/items/${ITEM_LEDGER}") [Harbor Daily](https://harbordaily.example/auction "theuth://decks/${DECK_ID}/items/${ITEM_HARBOR}")`,
      `[Ask about this](theuth://decks/${DECK_ID}/stories/${GRID_STORY_ID}@41)`,
    ].join('\n\n'),
  ].join('\n\n---\n\n')

  const briefsMd = [
    '#### Briefs',
    `- A second test flight of the small lunar lander slipped to late January. [Orbit Weekly](https://orbitweekly.example/lunar "theuth://decks/${DECK_ID}/items/${ITEM_ORBIT}") [Ask about this](theuth://decks/${DECK_ID}/items/${ITEM_ORBIT})`,
    `- City transit agency trials contactless fares on two ferry routes. [Harbor Daily](https://harbordaily.example/ferry "theuth://decks/${DECK_ID}/items/${ITEM_HARBOR}") [Ask about this](theuth://decks/${DECK_ID}/items/${ITEM_HARBOR})`,
  ].join('\n')

  const alsoMd = [
    '#### Also in your feeds (3 new)',
    '',
    '**Northwind Tech** · 2',
    `- [Hands-on: a foldable e-reader that runs for a month](https://northwind.example/ereader "theuth://decks/${DECK_ID}/items/${ITEM_NORTHWIND}") · 13:52`,
    `- [Podcast: building offline-first apps](https://northwind.example/offline-podcast "theuth://decks/${DECK_ID}/items/${ITEM_NORTHWIND}") · 10:02`,
    '',
    '**Harbor Daily** · 1',
    `- [Weekend road closures for the bridge inspection](https://harbordaily.example/bridge "theuth://decks/${DECK_ID}/items/${ITEM_HARBOR}") · 13:30`,
  ].join('\n')

  const frameData = {
    page: {
      banner_md: bannerMd,
      masthead_md: mastheadMd,
      lead_md: leadMd,
      stories_md: storiesMd,
      briefs_md: briefsMd,
    },
    raw: { also_md: alsoMd, new_count: 3 },
    sources: {
      summary: `${cfg.feeds.length} feeds · 1 muted · 1 dead · $${cfg.spend.usd.toFixed(2)} / $${cfg.spend.cap_usd.toFixed(2)}`,
      table: {
        columns: ['Feed', 'Status', '24 h', 'Next fetch'],
        rows: cfg.feeds.slice(0, 6).map((f) => [
          f.title,
          f.dead_since ? 'dead' : f.outcome === 'rate_limited' ? 'rate limited · retry 14:52' : f.summary_only ? 'ok · summary only' : (f.outcome ?? 'ok').replaceAll('_', ' '),
          String(f.items_24h ?? 0),
          f.dead_since ? 'daily' : '14:35',
        ]),
      },
    },
    spend: {
      day: cfg.spend.day,
      usd: cfg.spend.usd,
      editions: cfg.spend.editions,
      calls: 7,
      cap_usd: cfg.spend.cap_usd,
      cap_calls: 60,
      cap_editions: cfg.limits.editions_per_day,
      meter: {
        label: `Today · $${cfg.spend.usd.toFixed(2)} of $${cfg.spend.cap_usd.toFixed(2)}`,
        value: Math.round((cfg.spend.usd / cfg.spend.cap_usd) * 100),
        max: 100,
      },
      details: {
        items: [
          { key: 'Today', value: `$${cfg.spend.usd.toFixed(2)} of $${cfg.spend.cap_usd.toFixed(2)}` },
          { key: 'Editions', value: `${cfg.spend.editions} of ${cfg.limits.editions_per_day} · last 14:05` },
          { key: 'Per edition', value: '≤ 30 k in · ≤ 2.5 k out · ≤ $0.05' },
          { key: 'Model calls skipped', value: '17 ticks with nothing new' },
          { key: 'Window', value: `48 h · ${cfg.window_item_count ?? 142} items` },
        ],
      },
    },
    config: {
      feeds: cfg.feeds,
      model: cfg.model,
      brief: cfg.brief,
      min_gap_min: cfg.limits.min_gap_min,
      limits: {
        input_tokens: cfg.limits.input_tokens,
        output_tokens: cfg.limits.output_tokens,
        usd_per_edition: cfg.limits.usd_per_edition,
        usd_per_day: cfg.limits.usd_per_day,
        editions_per_day: cfg.limits.editions_per_day,
      },
      window: { hours: cfg.limits.window_hours, max_items: cfg.limits.max_items },
      window_item_count: cfg.window_item_count,
      last_import: cfg.last_import,
    },
    frontpage: FRONTPAGE_DATA.frontpage,
  }

  const activeScript: ScriptRevision = {
    deck_id: DECK_ID,
    rev: 1,
    code: '# Front page template script',
    code_sha256: 'sha-code',
    revision_sha256: 'sha-rev',
    declared_actions: [
      { name: 'add_feed', title: 'Add feed', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
      { name: 'set_feed', title: 'Update feed', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
      { name: 'remove_feed', title: 'Remove feed', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
      { name: 'import_opml', title: 'Import OPML', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
      { name: 'set_model', title: 'Set model', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
      { name: 'set_brief', title: 'Set brief', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
      { name: 'set_limits', title: 'Set limits', description: '', schema: {}, mutates_state: true, allow_while_paused: true },
      { name: 'write_now', title: 'Write now', description: '', schema: {}, mutates_state: true, allow_while_paused: false },
      { name: 'retry_feed', title: 'Retry feed', description: '', schema: {}, mutates_state: true, allow_while_paused: false },
      { name: 'export_config', title: 'Export config', description: '', schema: {}, mutates_state: false, allow_while_paused: true },
    ],
    mode: 'oneshot',
    interval_secs: 1800,
    status: 'approved',
    proposed_by: 'front_page_template',
    approved_by: 'owner',
    change_summary: 'Front page RSS template',
    created_at: '2026-12-16T10:00:00Z',
    approved_at: '2026-12-16T10:01:00Z',
  }

  const runtime: DeckRuntimeStatus = {
    deck_id: DECK_ID,
    session_id: 'sess-fp-template',
    state: 'scheduled_idle',
    run_epoch: 1,
    active_rev: 1,
    pending_rev: null,
    stale: false,
    last_ok_snapshot_id: 'snap_41',
    last_ok_at: '2026-12-16T14:05:00Z',
    last_error: null,
    last_error_at: null,
    consecutive_failures: 0,
    step_count: 41,
    checkout_alive: true,
    pending_approval: null,
  }

  const snap: DeckSnapshot = {
    snapshot_id: 'snap_41',
    deck_id: DECK_ID,
    script_rev: 1,
    run_epoch: 1,
    seq: 41,
    data: frameData,
    created_at: '2026-12-16T14:05:00Z',
  }

  const nowMs = Date.parse('2026-12-16T14:05:00Z')
  const detail: DeckDetail = {
    doc: {
      doc_id: DECK_ID,
      title: 'My front page',
      description: 'Personal front page written from your RSS feeds.',
      layout: 'grid',
      columns: 12,
      script_ref: {
        active_rev: 1,
        pending_rev: null,
        mode: 'interval',
        schedule: '1800s',
        updated_at: nowMs,
      },
      sections: [
        {
          id: 'sec-s1',
          alias: 's1',
          kind: 'note',
          title: 'Masthead & lead',
          content: '{{page.banner_md|}}\n\n{{page.masthead_md|}}\n\n{{page.lead_md|}}',
          col_span: 12,
          rank: 1,
          rev: 1,
          archived: false,
          created_at: nowMs,
          updated_at: nowMs,
          created_by: 'owner',
          updated_by: 'owner',
        },
        {
          id: 'sec-s2',
          alias: 's2',
          kind: 'note',
          title: 'Stories',
          content: '{{page.stories_md|}}',
          col_span: 8,
          rank: 2,
          rev: 1,
          archived: false,
          created_at: nowMs,
          updated_at: nowMs,
          created_by: 'owner',
          updated_by: 'owner',
        },
        {
          id: 'sec-s3',
          alias: 's3',
          kind: 'note',
          title: 'Briefs & also new',
          content: '{{page.briefs_md|}}\n\n{{raw.also_md|}}',
          col_span: 4,
          rank: 3,
          rev: 1,
          archived: false,
          created_at: nowMs,
          updated_at: nowMs,
          created_by: 'owner',
          updated_by: 'owner',
        },
        {
          id: 'sec-s4',
          alias: 's4',
          kind: 'json_render',
          title: 'Sources & spend',
          content: TEMPLATE_SOURCES_JSON,
          col_span: 12,
          rank: 4,
          rev: 1,
          archived: false,
          created_at: nowMs,
          updated_at: nowMs,
          created_by: 'owner',
          updated_by: 'owner',
        },
        {
          id: 'sec-s5',
          alias: 's5',
          kind: 'openui',
          title: 'Settings',
          content: TEMPLATE_SETTINGS_OPENUI,
          col_span: 12,
          rank: 5,
          data_key: 'config',
          rev: 1,
          archived: false,
          created_at: nowMs,
          updated_at: nowMs,
          created_by: 'owner',
          updated_by: 'owner',
        },
      ],
      archived_sections: [],
    },
    runtime,
    runtime_summary: {
      state: 'live',
      interval_secs: 1800,
      next_run_at: '2026-12-16T14:35:00Z',
      last_frame_at: '2026-12-16T14:05:00Z',
    },
    active_script: activeScript,
    pending_script: null,
    last_snapshot: snap,
    live_frame: null,
  }

  const liveState: DeckLiveState = {
    detail,
    isPending: false,
    isError: false,
    error: null,
    runtime,
    lastSnapshot: snap,
    liveFrame: null,
    globalSnapshot: snap,
    globalFrame: null,
    sectionSnapshots: {},
    sectionFrames: {},
    dataVersion: 1,
    activeData: frameData,
    pendingApproval: null,
    lastResult: null,
    actionBusy: false,
    controlBusy: false,
    refetch: () => {},
    invokeAction: async (action, args) => {
      if (action === 'set_brief') {
        setCfg((prev) => ({ ...prev, brief: String(args.brief ?? '') }))
      } else if (action === 'set_model') {
        setCfg((prev) => ({ ...prev, model: (args.model as string | null) ?? null }))
      }
      return { ok: true, action, request_id: 'fixture', private: false, cached: false, run_epoch: 1, script_rev: 1 }
    },
    controlRuntime: async () => {},
    approveScript: async () => activeScript,
    rejectScript: async () => activeScript,
    setTrust: async () => null,
    resolveApproval: async () => {},
    sectionAdd: async () => detail.doc.sections[0]!,
    sectionPatch: async () => detail.doc.sections[0]!,
    sectionMove: async () => [],
    sectionArchive: async () => detail.doc.sections[0]!,
    sectionHistory: async () => [],
    focusSection: async () => {},
    setSchedule: async () => true,
  }

  return (
    <div className="min-h-screen bg-background text-foreground">
      <DeckView deckId={DECK_ID} liveState={liveState} />
    </div>
  )
}

function FixtureApp() {
  const body = screen === 'ask' ? <AskScreen /> : screen === 'deck' ? <DeckScreen /> : <ConfigScreen />
  return (
    <TooltipProvider>
      {isPhoneFrame ? (
        <div className="w-[390px] max-w-full overflow-x-hidden">{body}</div>
      ) : (
        body
      )}
    </TooltipProvider>
  )
}

const rootRoute = createRootRoute({ component: FixtureApp })
const router = createRouter({ routeTree: rootRoute, history: createMemoryHistory({ initialEntries: ['/'] }) })

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
