import { describe, expect, it } from 'vitest'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { TooltipProvider } from '@/components/ui/tooltip'
import {
  STRICT_WEBARCHIVE_CSP,
  buildSandboxedSrcDoc,
  sanitizeReaderHtmlClient,
  type WebArchiveDetail,
  type WebArchiveListItem,
} from './types'
import { WebArchiveCardView, WebArchiveBatchCard, type WebArchiveCardData } from '@/components/chat/WebArchiveCard'
import { WebArchiveViewer } from './WebArchiveViewer'
import { webArchiveItemToLibraryRow, webArchivesSource } from '@/components/library/sources/webArchives'
import { WebArchiveGrid } from '@/components/library/WebArchiveGrid'

function wrap(node: ReturnType<typeof createElement>) {
  return createElement(
    QueryClientProvider,
    { client: new QueryClient() },
    createElement(TooltipProvider, null, node),
  )
}

const SAMPLE_ITEM: WebArchiveListItem = {
  id: 'arc_01JTEST1',
  url: 'https://lwn.net/Articles/1001234/',
  url_key: 'abc123',
  title: 'Why the borrow checker rejects this loop',
  site: 'lwn.net',
  excerpt: 'Two-phase borrows were meant to make the common case compile without ceremony.',
  lang: 'en',
  thumb_blob: null,
  latest_snapshot: '9f3ca21e00001111',
  latest_call_id: 'call_arc_1',
  snapshots: 2,
  bytes: 2_404_410,
  later: true,
  read_at: null,
  note: 'remind me Friday',
  project: 'rust',
  offline_pin: false,
  tags: ['rust', 'compilers'],
  status: 'ok',
  credentialed: true,
  captured_at: 1797556327,
  engine: 'this Mac',
  formats: {
    reader_md: { status: 'ok', blob: 'a1.md', bytes: 14210 },
    reader_html: { status: 'ok', blob: 'a2.html', bytes: 38411 },
    page_html: { status: 'ok', blob: 'a3.html', bytes: 1_930_112 },
    shot: { status: 'ok', blob: 'a4.jpg', bytes: 412_003, w: 1280, h: 9120, truncated: true },
    thumb: { status: 'ok', blob: 'a5.jpg', bytes: 31877 },
  },
  offline_here: true,
  snippet: null,
  why: null,
}

const SAMPLE_DETAIL: WebArchiveDetail = {
  item: SAMPLE_ITEM,
  snapshots: [
    {
      id: '9f3ca21e00001111',
      archive_id: SAMPLE_ITEM.id,
      call_id: 'call_arc_1',
      session: 'sess-1',
      engine: 'this Mac',
      captured_at: 1797556327,
      checked_at: 1797556327,
      source: 'tile',
      credentialed: true,
      status: 'ok',
      formats: SAMPLE_ITEM.formats,
      words: 2140,
      bytes: 2_404_410,
      word_delta: 212,
      offline_here: true,
    },
    {
      id: '7f3e000011112222',
      archive_id: SAMPLE_ITEM.id,
      call_id: 'call_arc_0',
      session: 'sess-1',
      engine: 'iPad',
      captured_at: 1796256000,
      checked_at: null,
      source: 'url',
      credentialed: false,
      status: 'partial',
      formats: SAMPLE_ITEM.formats,
      words: 1928,
      bytes: 42000,
      word_delta: null,
      offline_here: false,
    },
  ],
  manifest: {
    v: 1,
    url: SAMPLE_ITEM.url,
    final_url: SAMPLE_ITEM.url,
    canonical: SAMPLE_ITEM.url,
    url_key: SAMPLE_ITEM.url_key,
    title: SAMPLE_ITEM.title,
    site: SAMPLE_ITEM.site,
    byline: 'Jonathan Corbet',
    lang: 'en',
    published: '2026-12-16T00:00:00Z',
    excerpt: SAMPLE_ITEM.excerpt,
    words: 2140,
    reading_min: 9,
    http: { status: 200, content_type: 'text/html; charset=utf-8' },
    captured_at: '2026-12-18T01:12:07Z',
    engine: 'this Mac',
    source: 'tile',
    via: 'tile_dom',
    credentialed: true,
    formats: SAMPLE_ITEM.formats,
    links: [{ text: 'Polonius', url: 'https://rust-lang.github.io/polonius/' }],
  },
}

describe('Web archive strict sandbox & CSP (252 §10.1)', () => {
  it('injects strict no-script, no-network CSP and replaces weaker CSP tags', () => {
    const dirty =
      '<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="default-src *"><title>T</title></head><body>Hi</body></html>'
    const doc = buildSandboxedSrcDoc(dirty)
    expect(doc).toContain(STRICT_WEBARCHIVE_CSP)
    expect(doc).not.toContain('default-src *')
    expect(doc).not.toContain('https:')
    expect(doc).not.toContain('http:')
    expect(doc).not.toContain('allow-scripts')
  })

  it('client reader sanitiser removes scripts, handlers, and remote images while keeping data: images', () => {
    const out = sanitizeReaderHtmlClient(
      '<p onclick="evil()">Text</p><script>alert(1)</script><img src="https://evil.example/px.gif"><img src="data:image/png;base64,AAA">',
    )
    expect(out).not.toContain('<script')
    expect(out).not.toContain('onclick=')
    expect(out).not.toContain('evil.example')
    expect(out).toContain('data:image/png;base64,AAA')
  })

  it('Original page tab renders <iframe sandbox=""> with strict CSP and no script permissions', () => {
    const html = renderToStaticMarkup(
      wrap(
        createElement(WebArchiveViewer, {
          archiveId: SAMPLE_ITEM.id,
          fixture: {
            detail: SAMPLE_DETAIL,
            pageHtml: '<html><head></head><body><p>Frozen page</p></body></html>',
            initialTab: 'page',
            initialRailOpen: true,
          },
        }),
      ),
    )
    expect(html).toContain('data-webarchive-sandbox-iframe')
    // Must be empty sandbox="" — never allow-scripts or allow-same-origin
    expect(html).toMatch(/<iframe[^>]*sandbox=""/)
    expect(html).not.toContain('allow-scripts')
    expect(html).not.toContain('allow-same-origin')
    expect(html).toContain('default-src &#x27;none&#x27;')
    expect(html).toContain('Offline copy')
    expect(html).toContain('Open live')
    expect(html).toContain('Re-archive')
    expect(html).toContain('Snapshots · 2')
  })

  it('Screenshot tab renders truncated banner when truncated is true', () => {
    const html = renderToStaticMarkup(
      wrap(
        createElement(WebArchiveViewer, {
          archiveId: SAMPLE_ITEM.id,
          fixture: {
            detail: SAMPLE_DETAIL,
            shotDataUrl: 'data:image/jpeg;base64,AAAA',
            shotTruncated: true,
            initialTab: 'shot',
          },
        }),
      ),
    )
    expect(html).toContain('data-shot-truncated')
    expect(html).toContain('16 384 px')
  })
})

describe('WebArchiveCard chat states (252 §8.1)', () => {
  const baseCard: WebArchiveCardData = {
    status: 'ok',
    archive: 'arc_01JTEST1',
    callId: 'call_1',
    url: 'https://lwn.net/Articles/1001234/',
    title: 'Why the borrow checker rejects this loop',
    site: 'lwn.net',
    capturedAt: '01:12 today',
    formats: { reader: 'ok', page: 'ok', shot: 'ok' },
    words: 2140,
    bytes: 2_404_410,
    credentialed: true,
    later: true,
    excerpt: 'Two-phase borrows were meant to make the common case compile.',
    offlineHere: true,
  }

  it('renders Offline chat card with Reader preview and never embeds an iframe in chat', () => {
    const html = renderToStaticMarkup(
      wrap(
        createElement(WebArchiveCardView, {
          data: baseCard,
          onOpenPane: () => undefined,
          onOpenLive: () => undefined,
        }),
      ),
    )
    expect(html).toContain('Why the borrow checker rejects this loop')
    expect(html).toContain('Offline')
    expect(html).toContain('signed-in')
    expect(html).toContain('Open in pane')
    expect(html).toContain('Open live')
    expect(html).not.toContain('<iframe')
  })

  it('renders Capturing, Partial, and Needs sign-in states', () => {
    const cap = renderToStaticMarkup(
      wrap(createElement(WebArchiveCardView, { data: { ...baseCard, status: 'pending' } })),
    )
    expect(cap).toContain('Capturing')

    const partial = renderToStaticMarkup(
      wrap(
        createElement(WebArchiveCardView, {
          data: { ...baseCard, status: 'partial', why: 'paywall detected' },
        }),
      ),
    )
    expect(partial).toContain('Partial')

    const failed = renderToStaticMarkup(
      wrap(
        createElement(WebArchiveCardView, {
          data: { ...baseCard, status: 'failed', why: 'login wall (HTTP 200)' },
        }),
      ),
    )
    expect(failed).toContain('Needs sign-in')
  })

  it('renders stacked batch card', () => {
    const html = renderToStaticMarkup(
      wrap(
        createElement(WebArchiveBatchCard, {
          items: [
            baseCard,
            { ...baseCard, callId: 'call_2', status: 'failed', why: 'login wall' },
          ],
        }),
      ),
    )
    expect(html).toContain('Archived 1 of 2')
    expect(html).toContain('1 need attention')
  })
})

describe('Library webArchives source and grid (252 §8.3)', () => {
  it('registers type archive with expected subTypes and maps items to LibraryRows', () => {
    expect(webArchivesSource.type).toBe('archive')
    expect(webArchivesSource.label).toBe('Web archives')
    const subValues = (webArchivesSource.subTypes ?? []).map((s) => s.value)
    expect(subValues).toEqual(
      expect.arrayContaining(['later', 'unread', 'read', 'partial', 'failed', 'credentialed']),
    )

    const row = webArchiveItemToLibraryRow(SAMPLE_ITEM, () => undefined)
    expect(row.type).toBe('archive')
    expect(row.tags).toEqual(['rust', 'compilers'])
    expect(row.sub).toBe('later')
    expect(row.badge).toBe('offline')
  })

  it('renders responsive Library grid cards with status badge, tags, formats, and offline dot', () => {
    const html = renderToStaticMarkup(
      wrap(
        createElement(WebArchiveGrid, {
          items: [
            SAMPLE_ITEM,
            {
              ...SAMPLE_ITEM,
              id: 'arc_01JTEST2',
              title: 'Bank statement — November',
              site: 'online.mybank.example',
              status: 'failed',
              credentialed: false,
              later: false,
              why: 'login wall',
              formats: {
                ...SAMPLE_ITEM.formats,
                page_html: { status: 'failed:login' },
              },
            },
          ],
          onOpen: () => undefined,
        }),
      ),
    )
    expect(html).toContain('Why the borrow checker rejects this loop')
    expect(html).toContain('preserved')
    expect(html).toContain('signed-in')
    expect(html).toContain('#rust')
    expect(html).toContain('offline')
    expect(html).toContain('needs sign-in')
  })
})
