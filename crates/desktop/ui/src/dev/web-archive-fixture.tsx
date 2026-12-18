// Dev-only visual fixture for 252 Web archive screenshots:
// `bunx vite` then open `/src/dev/web-archive-fixture.html?view=chat|pane|library(&dark)(&tab=reader|page|shot)`.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import {
  Outlet,
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { WebArchiveBatchCard, WebArchiveCardView } from '@/components/chat/WebArchiveCard'
import { UnifiedLibrary } from '@/components/library/UnifiedLibrary'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import { WebArchiveViewer } from '@/components/webarchive/WebArchiveViewer'
import {
  STRICT_WEBARCHIVE_CSP,
  type WebArchiveDetail,
  type WebArchiveFormatPayload,
  type WebArchiveListItem,
  type WebArchiveListResult,
} from '@/components/webarchive/types'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
const isDark = query.has('dark')
document.documentElement.classList.toggle('dark', isDark)
const view = (query.get('view') ?? 'pane') as 'chat' | 'pane' | 'library'

const NOW = Math.floor(Date.now() / 1000)

function makeThumbBase64(accent: string, bg: string, title: string, site: string): string {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400" viewBox="0 0 640 400">
    <rect width="640" height="400" fill="${bg}"/>
    <rect width="640" height="36" fill="${accent}" fill-opacity="0.16"/>
    <circle cx="20" cy="18" r="5" fill="${accent}" fill-opacity="0.7"/>
    <text x="36" y="22" font-family="-apple-system,system-ui,sans-serif" font-size="13" fill="${accent}" font-weight="600">${site}</text>
    <rect x="32" y="64" width="360" height="22" rx="4" fill="#1f2937" fill-opacity="0.82"/>
    <rect x="32" y="96" width="270" height="14" rx="3" fill="#6b7280" fill-opacity="0.5"/>
    <rect x="424" y="64" width="184" height="132" rx="10" fill="${accent}" fill-opacity="0.85"/>
    <rect x="32" y="136" width="350" height="10" rx="3" fill="#6b7280" fill-opacity="0.28"/>
    <rect x="32" y="156" width="332" height="10" rx="3" fill="#6b7280" fill-opacity="0.28"/>
    <rect x="32" y="176" width="310" height="10" rx="3" fill="#6b7280" fill-opacity="0.28"/>
    <rect x="32" y="216" width="576" height="10" rx="3" fill="#6b7280" fill-opacity="0.22"/>
    <rect x="32" y="236" width="540" height="10" rx="3" fill="#6b7280" fill-opacity="0.22"/>
    <rect x="32" y="256" width="560" height="10" rx="3" fill="#6b7280" fill-opacity="0.22"/>
    <rect x="32" y="294" width="490" height="10" rx="3" fill="#6b7280" fill-opacity="0.18"/>
    <text x="32" y="366" font-family="Georgia,serif" font-size="16" fill="#4b5563" fill-opacity="0.85">${title.slice(0, 48)}</text>
  </svg>`
  return btoa(unescape(encodeURIComponent(svg)))
}

const ARCHIVE_ITEMS: WebArchiveListItem[] = [
  {
    id: 'wa_lwn01',
    url: 'https://lwn.net/Articles/1001234/',
    url_key: 'https://lwn.net/Articles/1001234',
    title: 'Why the borrow checker rejects this loop',
    site: 'lwn.net',
    excerpt:
      'Two-phase borrows were meant to make the common case of calling a method on a vector while indexing it compile without ceremony. The trouble starts when the loop body holds a reference across the call.',
    lang: 'en',
    thumb_blob: 'blob_thumb_lwn',
    latest_snapshot: 'snap_3',
    latest_call_id: 'call_wa_lwn01',
    snapshots: 3,
    bytes: 2_458_120,
    later: true,
    read_at: null,
    note: 'Check Polonius follow-up for compiler talk.',
    project: 'theuth',
    offline_pin: true,
    tags: ['rust', 'compilers'],
    status: 'complete',
    credentialed: true,
    captured_at: NOW - 1800,
    engine: 'mac-studio',
    formats: {
      reader_md: { status: 'ok', bytes: 18_400 },
      reader_html: { status: 'ok', bytes: 38_912 },
      page_html: { status: 'ok', bytes: 1_962_400 },
      shot: { status: 'ok', bytes: 412_800, w: 1280, h: 3120 },
      thumb: { status: 'ok', bytes: 25_608, w: 640, h: 400 },
    },
    offline_here: true,
  },
  {
    id: 'wa_gix02',
    url: 'https://github.com/GitoxideLabs/gitoxide/releases/tag/gix-v0.80.0',
    url_key: 'https://github.com/GitoxideLabs/gitoxide/releases/tag/gix-v0.80.0',
    title: 'gix 0.80 release notes — faster pack negotiation and shallow clones',
    site: 'github.com',
    excerpt: 'Performance improvements across object traversal, delta cache eviction, and streaming index writes.',
    lang: 'en',
    thumb_blob: 'blob_thumb_gix',
    latest_snapshot: 'snap_gix_1',
    latest_call_id: 'call_wa_gix02',
    snapshots: 1,
    bytes: 814_200,
    later: true,
    read_at: null,
    note: null,
    project: 'theuth',
    offline_pin: false,
    tags: ['rust', 'git'],
    status: 'complete',
    credentialed: false,
    captured_at: NOW - 7200,
    engine: 'mac-studio',
    formats: {
      reader_md: { status: 'ok', bytes: 12_200 },
      reader_html: { status: 'ok', bytes: 24_800 },
      page_html: { status: 'ok', bytes: 749_100 },
      shot: { status: 'pending', bytes: 0 },
      thumb: { status: 'ok', bytes: 28_100, w: 640, h: 400 },
    },
    offline_here: true,
  },
  {
    id: 'wa_rss03',
    url: 'https://nytimes.com/2026/12/15/technology/rss-readers.html',
    url_key: 'https://nytimes.com/2026/12/15/technology/rss-readers.html',
    title: 'The quiet death of the RSS reader, and what replaced it',
    site: 'nytimes.com',
    excerpt: 'Subscriber preview captured; open in a signed-in tile and re-archive to capture the full text.',
    lang: 'en',
    thumb_blob: 'blob_thumb_nyt',
    latest_snapshot: 'snap_nyt_1',
    latest_call_id: 'call_wa_rss03',
    snapshots: 1,
    bytes: 512_900,
    later: false,
    read_at: NOW - 12_000,
    note: null,
    project: 'research',
    offline_pin: false,
    tags: ['web'],
    status: 'partial',
    credentialed: false,
    captured_at: NOW - 86_400,
    engine: 'mac-studio',
    formats: {
      reader_md: { status: 'ok', bytes: 4_120 },
      reader_html: { status: 'ok', bytes: 9_800 },
      page_html: { status: 'ok', bytes: 472_000 },
      shot: { status: 'pending', bytes: 0 },
      thumb: { status: 'ok', bytes: 26_980, w: 640, h: 400 },
    },
    offline_here: true,
    why: 'paywall detected',
  },
  {
    id: 'wa_wacz04',
    url: 'https://specs.webrecorder.net/wacz/1.1.1/',
    url_key: 'https://specs.webrecorder.net/wacz/1.1.1',
    title: 'WACZ 1.1.1 — Web Archive Collection Zipped Specification',
    site: 'specs.webrecorder.net',
    excerpt: 'A portable format for packaging WARC archives with CDXJ indexes, page lists, and full-text metadata.',
    lang: 'en',
    thumb_blob: 'blob_thumb_wacz',
    latest_snapshot: 'snap_wacz_2',
    latest_call_id: 'call_wa_wacz04',
    snapshots: 2,
    bytes: 1_420_000,
    later: false,
    read_at: NOW - 3600,
    note: null,
    project: 'theuth',
    offline_pin: true,
    tags: ['archiving', 'specs'],
    status: 'complete',
    credentialed: false,
    captured_at: NOW - 3 * 86_400,
    engine: 'mac-studio',
    formats: {
      reader_md: { status: 'ok', bytes: 22_500 },
      reader_html: { status: 'ok', bytes: 46_200 },
      page_html: { status: 'ok', bytes: 1_120_000 },
      shot: { status: 'ok', bytes: 204_000, w: 1280, h: 2400 },
      thumb: { status: 'ok', bytes: 27_300, w: 640, h: 400 },
    },
    offline_here: true,
  },
  {
    id: 'wa_hn05',
    url: 'https://news.ycombinator.com/item?id=42091821',
    url_key: 'https://news.ycombinator.com/item?id=42091821',
    title: 'Ask HN: How do you keep your bookmarks from rotting?',
    site: 'news.ycombinator.com',
    excerpt: 'Discussion of local-first snapshots, single-file HTML, reader mode extraction, and offline full-text search.',
    lang: 'en',
    thumb_blob: 'blob_thumb_hn',
    latest_snapshot: 'snap_hn_1',
    latest_call_id: 'call_wa_hn05',
    snapshots: 1,
    bytes: 632_000,
    later: true,
    read_at: null,
    note: null,
    project: 'research',
    offline_pin: false,
    tags: ['archiving'],
    status: 'complete',
    credentialed: false,
    captured_at: NOW - 5 * 86_400,
    engine: 'mac-studio',
    formats: {
      reader_md: { status: 'ok', bytes: 14_100 },
      reader_html: { status: 'ok', bytes: 29_400 },
      page_html: { status: 'ok', bytes: 565_000 },
      shot: { status: 'pending', bytes: 0 },
      thumb: { status: 'ok', bytes: 23_500, w: 640, h: 400 },
    },
    offline_here: true,
  },
  {
    id: 'wa_apple06',
    url: 'https://developer.apple.com/documentation/webkit/wkwebview/createpdf',
    url_key: 'https://developer.apple.com/documentation/webkit/wkwebview/createpdf',
    title: 'Apple WKWebView: createPDF(configuration:)',
    site: 'developer.apple.com',
    excerpt: 'Generates PDF data from the web view contents using an optional configuration rectangle.',
    lang: 'en',
    thumb_blob: 'blob_thumb_apple',
    latest_snapshot: 'snap_apple_1',
    latest_call_id: 'call_wa_apple06',
    snapshots: 1,
    bytes: 940_000,
    later: false,
    read_at: NOW - 2 * 86_400,
    note: null,
    project: 'ios',
    offline_pin: false,
    tags: ['ios', 'webkit'],
    status: 'complete',
    credentialed: false,
    captured_at: NOW - 7 * 86_400,
    engine: 'mac-studio',
    formats: {
      reader_md: { status: 'ok', bytes: 9_800 },
      reader_html: { status: 'ok', bytes: 21_600 },
      page_html: { status: 'ok', bytes: 882_000 },
      shot: { status: 'pending', bytes: 0 },
      thumb: { status: 'ok', bytes: 26_600, w: 640, h: 400 },
    },
    offline_here: false,
  },
]

const THUMBS: Record<string, string> = {
  wa_lwn01: makeThumbBase64('#2563eb', '#f8fafc', 'Why the borrow checker rejects this loop', 'lwn.net'),
  wa_gix02: makeThumbBase64('#0d9488', '#f0fdfa', 'gix 0.80 release notes', 'github.com'),
  wa_rss03: makeThumbBase64('#d97706', '#fffbeb', 'The quiet death of the RSS reader', 'nytimes.com'),
  wa_wacz04: makeThumbBase64('#7c3aed', '#f5f3ff', 'WACZ 1.1.1 Specification', 'specs.webrecorder.net'),
  wa_hn05: makeThumbBase64('#ea580c', '#fff7ed', 'Ask HN: Bookmarks from rotting', 'news.ycombinator.com'),
  wa_apple06: makeThumbBase64('#475569', '#f8fafc', 'WKWebView.createPDF', 'developer.apple.com'),
}

const READER_HTML = `
  <p class="lead">Two-phase borrows were meant to make the common case of calling a method on a vector while indexing it compile without ceremony. The trouble starts when the loop body holds a reference across the call, and the compiler has to decide which borrow comes first.</p>
  <figure>
    <img src="data:image/svg+xml;base64,${THUMBS.wa_lwn01}" alt="Borrow checker timeline diagram" />
    <figcaption>Figure 1 · Diagram inlined as a data URI at capture time — no network access when viewing.</figcaption>
  </figure>
  <h2>How Polonius reframes the liveness graph</h2>
  <p>Polonius, the long-awaited reformulation of the borrow checker, tracks origin flows along individual control-flow paths rather than collapsing them to lexical regions. That lets it accept conditional early-return patterns that NLL still conservatively rejects.</p>
  <pre><code>fn lookup_or_insert&lt;'a&gt;(map: &amp;'a mut HashMap&lt;String, Entry&gt;, key: &amp;str) -&gt; &amp;'a mut Entry {
    if let Some(entry) = map.get_mut(key) {
        return entry;
    }
    map.entry(key.to_owned()).or_default()
}</code></pre>
  <p>Because the stable compiler merges both branches at the function boundary, the mutable borrow created in the <code>if let</code> arm appears to remain live into the fallback insertion below it.</p>
`

const PAGE_HTML = `<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta http-equiv="Content-Security-Policy" content="${STRICT_WEBARCHIVE_CSP}" />
    <title>Why the borrow checker rejects this loop [LWN.net]</title>
    <style>
      body { font-family: Georgia, serif; max-width: 720px; margin: 32px auto; padding: 0 24px; color: #1a1612; background: #fbfaf8; line-height: 1.6; }
      header { border-bottom: 2px solid #2563eb; padding-bottom: 12px; margin-bottom: 24px; }
      .kicker { font: 600 11px system-ui, sans-serif; text-transform: uppercase; letter-spacing: 0.08em; color: #2563eb; }
      h1 { font-size: 28px; margin: 6px 0; }
      .meta { font: 13px system-ui, sans-serif; color: #6b7280; }
      pre { background: #f3f4f6; padding: 14px; border-radius: 8px; overflow-x: auto; font-size: 13px; }
    </style>
  </head>
  <body>
    <header>
      <div class="kicker">LWN.net · Kernel &amp; Compilers</div>
      <h1>Why the borrow checker rejects this loop</h1>
      <div class="meta">By Jonathan Corbet · December 16, 2026 · Captured offline (scripts stripped)</div>
    </header>
    ${READER_HTML}
  </body>
</html>`

const LWN_DETAIL: WebArchiveDetail = {
  item: ARCHIVE_ITEMS[0]!,
  snapshots: [
    {
      id: 'snap_3',
      archive_id: 'wa_lwn01',
      call_id: 'call_wa_lwn01',
      session: 'Reading list',
      engine: 'mac-studio',
      captured_at: NOW - 1800,
      checked_at: NOW - 600,
      source: 'tile',
      credentialed: true,
      status: 'complete',
      formats: ARCHIVE_ITEMS[0]!.formats,
      words: 1_840,
      bytes: 2_458_120,
      word_delta: 212,
      offline_here: true,
    },
    {
      id: 'snap_2',
      archive_id: 'wa_lwn01',
      call_id: 'call_wa_lwn01_v2',
      session: 'Reading list',
      engine: 'ipad-pro',
      captured_at: NOW - 14 * 86_400,
      source: 'fetch',
      credentialed: false,
      status: 'complete',
      formats: {
        reader_md: { status: 'ok', bytes: 15_900 },
        reader_html: { status: 'ok', bytes: 32_100 },
        page_html: { status: 'ok', bytes: 1_710_000 },
        shot: { status: 'pending', bytes: 0 },
        thumb: { status: 'ok', bytes: 24_100 },
      },
      words: 1_628,
      bytes: 1_782_100,
      word_delta: 40,
      offline_here: true,
    },
    {
      id: 'snap_1',
      archive_id: 'wa_lwn01',
      call_id: 'call_wa_lwn01_v1',
      session: 'Reading list',
      engine: 'mac-studio',
      captured_at: NOW - 28 * 86_400,
      source: 'fetch',
      credentialed: false,
      status: 'complete',
      formats: {
        reader_md: { status: 'ok', bytes: 14_800 },
        reader_html: { status: 'ok', bytes: 30_400 },
        page_html: { status: 'ok', bytes: 1_650_000 },
        shot: { status: 'pending', bytes: 0 },
        thumb: { status: 'ok', bytes: 23_200 },
      },
      words: 1_588,
      bytes: 1_718_400,
      word_delta: null,
      offline_here: true,
    },
  ],
  manifest: {
    v: 1,
    url: 'https://lwn.net/Articles/1001234/',
    final_url: 'https://lwn.net/Articles/1001234/',
    canonical: 'https://lwn.net/Articles/1001234/',
    url_key: 'https://lwn.net/Articles/1001234',
    title: 'Why the borrow checker rejects this loop',
    byline: 'Jonathan Corbet',
    site: 'lwn.net',
    excerpt: ARCHIVE_ITEMS[0]!.excerpt,
    lang: 'en',
    published: 'December 16, 2026',
    captured_at: new Date((NOW - 1800) * 1000).toISOString(),
    engine: 'mac-studio',
    session: 'Reading list',
    source: 'tile',
    via: 'tile',
    credentialed: true,
    http: { status: 200, content_type: 'text/html; charset=utf-8' },
    words: 1_840,
    reading_min: 9,
    text_sha256: '9f3c8b214d72e409a81f2c90b12e7d346a9c8e12a21e',
    formats: ARCHIVE_ITEMS[0]!.formats,
    skipped: [
      { url: 'https://lwn.net/assets/talk-demo.mp4', kind: 'video', why: 'exceeded 8 MB per-asset cap', bytes: 14_200_000 },
    ],
  },
}

const LIST_RESULT: WebArchiveListResult = {
  items: ARCHIVE_ITEMS,
  total: ARCHIVE_ITEMS.length,
  counts: { all: 6, later: 3, unread: 3, preserved: 5, partial: 1, failed: 0 },
  tags: [
    { tag: 'rust', count: 2 },
    { tag: 'archiving', count: 2 },
    { tag: 'compilers', count: 1 },
    { tag: 'ios', count: 1 },
  ],
}

const api = new Proxy({} as Api, {
  get: (_t, name: string) => {
    if (name === 'then') return undefined
    return async (params?: Record<string, unknown>) => {
      if (name === 'web_archive_list') return LIST_RESULT
      if (name === 'web_archive_get') return LWN_DETAIL
      if (name === 'web_archive_read_format') {
        const format = String(params?.format ?? 'reader_html')
        const id = String(params?.id ?? 'wa_lwn01')
        if (format === 'thumb') {
          const payload: WebArchiveFormatPayload = {
            format: 'thumb',
            mime: 'image/svg+xml',
            encoding: 'base64',
            data: THUMBS[id] ?? THUMBS.wa_lwn01!,
            bytes: 25_608,
            w: 640,
            h: 400,
          }
          return payload
        }
        if (format === 'shot' || format === 'screenshot') {
          const payload: WebArchiveFormatPayload = {
            format: 'shot',
            mime: 'image/svg+xml',
            encoding: 'base64',
            data: THUMBS.wa_lwn01!,
            bytes: 412_800,
            w: 1280,
            h: 3120,
          }
          return payload
        }
        if (format === 'page_html') {
          const payload: WebArchiveFormatPayload = {
            format: 'page_html',
            mime: 'text/html',
            encoding: 'utf8',
            data: PAGE_HTML,
            bytes: PAGE_HTML.length,
            csp: STRICT_WEBARCHIVE_CSP,
          }
          return payload
        }
        const payload: WebArchiveFormatPayload = {
          format: 'reader_html',
          mime: 'text/html',
          encoding: 'utf8',
          data: READER_HTML,
          bytes: READER_HTML.length,
        }
        return payload
      }
      if (name === 'terminal_history_list') return { records: [] }
      return []
    }
  },
})

active().connection.setState({
  api,
  client: {} as RpcClient,
  info: null,
  state: 'open',
  discovery: { ...active().connection.getState().discovery, phase: 'legacy' },
})

function ChatFixture() {
  return (
    <div className="mx-auto flex min-h-dvh max-w-xl flex-col gap-4 bg-page p-6">
      <div className="self-end rounded-2xl rounded-br-sm bg-layer-2 px-3.5 py-2 text-sm text-foreground">
        save this for later
      </div>
      <div className="text-sm text-foreground">
        Saved. It&apos;s in your Library under <strong>Later</strong> and opens offline.
      </div>
      <WebArchiveCardView
        data={{
          archive: 'wa_lwn01',
          snapshot: 'snap_3',
          callId: 'call_wa_lwn01',
          title: 'Why the borrow checker rejects this loop',
          site: 'lwn.net',
          url: 'https://lwn.net/Articles/1001234/',
          status: 'complete',
          bytes: 2_458_120,
          words: 1_840,
          capturedAt: new Date((NOW - 1800) * 1000).toISOString(),
          credentialed: true,
          later: true,
          excerpt: ARCHIVE_ITEMS[0]!.excerpt,
          formats: {
            reader_md: 'ok',
            reader_html: 'ok',
            page_html: 'ok',
            shot: 'ok',
            thumb: 'ok',
          },
          offlineHere: true,
          source: 'tile',
          durationLabel: '3.4 s',
        }}
        onOpenPane={() => {}}
        onOpenLive={() => {}}
      />
      <div className="self-end rounded-2xl rounded-br-sm bg-layer-2 px-3.5 py-2 text-sm text-foreground">
        and the two links from yesterday&apos;s thread too
      </div>
      <WebArchiveBatchCard
        items={[
          {
            status: 'complete',
            archive: 'wa_gix02',
            snapshot: 'snap_gix_1',
            callId: 'call_wa_gix02',
            url: ARCHIVE_ITEMS[1]!.url,
            title: ARCHIVE_ITEMS[1]!.title,
            site: ARCHIVE_ITEMS[1]!.site,
            capturedAt: new Date((NOW - 7200) * 1000).toISOString(),
            formats: { reader_md: 'ok', reader_html: 'ok', page_html: 'ok', thumb: 'ok' },
            words: 980,
            bytes: 814_200,
            credentialed: false,
            later: true,
            offlineHere: true,
          },
          {
            status: 'unchanged',
            archive: 'wa_wacz04',
            snapshot: 'snap_wacz_2',
            callId: 'call_wa_wacz04',
            url: ARCHIVE_ITEMS[3]!.url,
            title: ARCHIVE_ITEMS[3]!.title,
            site: ARCHIVE_ITEMS[3]!.site,
            capturedAt: new Date((NOW - 3 * 86_400) * 1000).toISOString(),
            formats: { reader_md: 'ok', reader_html: 'ok', page_html: 'ok', shot: 'ok', thumb: 'ok' },
            words: 2_310,
            bytes: 1_420_000,
            credentialed: false,
            later: false,
            offlineHere: true,
          },
        ]}
      />
    </div>
  )
}

function PaneFixture() {
  return (
    <div className="h-dvh w-full min-w-0 overflow-hidden bg-page">
      <WebArchiveViewer archiveId="wa_lwn01" />
    </div>
  )
}

const root = createRootRoute({
  component: () => (
    <TooltipProvider>
      <SidebarProvider>
        <div className="flex h-dvh min-w-0 flex-1 flex-col bg-page">
          <Outlet />
        </div>
      </SidebarProvider>
    </TooltipProvider>
  ),
})
const libraryRoute = createRoute({ getParentRoute: () => root, path: '/library', component: UnifiedLibrary })
const chatRoute = createRoute({ getParentRoute: () => root, path: '/chat', component: ChatFixture })
const paneRoute = createRoute({ getParentRoute: () => root, path: '/pane', component: PaneFixture })

const initialPath = view === 'library' ? '/library?type=archive' : view === 'chat' ? '/chat' : '/pane'
const router = createRouter({
  routeTree: root.addChildren([libraryRoute, chatRoute, paneRoute]),
  history: createMemoryHistory({ initialEntries: [initialPath] }),
})

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)

const tab = query.get('tab')
if (view === 'pane' && tab && tab !== 'reader') {
  const timer = setInterval(() => {
    const btn = document.querySelector<HTMLButtonElement>(`[data-archive-tab="${tab}"]`)
    if (!btn) return
    clearInterval(timer)
    btn.click()
  }, 80)
}
