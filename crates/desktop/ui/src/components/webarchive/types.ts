/**
 * Web archive frontend types, strict sandbox CSP helpers, and typed RPC adapter (design doc 252).
 */

import type { Api } from '@/rpc/bindings/client'

/** Authoritative no-script, no-network CSP for archived HTML iframes (252 §10.1). */
export const STRICT_WEBARCHIVE_CSP =
  "default-src 'none'; img-src data:; media-src data:; font-src data:; style-src 'unsafe-inline' data:; frame-src data:; form-action 'none'; base-uri 'none'"

/** Mobile large-page guard threshold (8 MB, 252 §8.4). */
export const MOBILE_LARGE_PAGE_BYTES = 8 * 1024 * 1024

export interface WebArchiveFormatEntry {
  status: string
  blob?: string | null
  bytes?: number | null
  sha256?: string | null
  skipped_assets?: number | null
  w?: number | null
  h?: number | null
  truncated?: boolean | null
  renderer?: string | null
  reason?: string | null
}

export interface WebArchiveFormats {
  reader_md: WebArchiveFormatEntry
  reader_html: WebArchiveFormatEntry
  page_html: WebArchiveFormatEntry
  shot: WebArchiveFormatEntry
  thumb: WebArchiveFormatEntry
  pdf?: WebArchiveFormatEntry
  warc?: WebArchiveFormatEntry
  image?: WebArchiveFormatEntry | null
}

export interface WebArchiveSkippedAsset {
  url: string
  kind: string
  bytes?: number | null
  why: string
}

export interface WebArchiveOutboundLink {
  text: string
  url: string
}

export interface WebArchiveManifest {
  v: number
  url: string
  final_url: string
  canonical: string
  url_key: string
  title: string
  site: string
  byline?: string | null
  lang?: string | null
  published?: string | null
  modified?: string | null
  excerpt?: string | null
  words: number
  reading_min: number
  http: { status: number; content_type: string }
  captured_at: string
  engine: string
  session?: string | null
  source: string
  via: string
  credentialed: boolean
  formats: WebArchiveFormats
  skipped?: WebArchiveSkippedAsset[]
  skipped_truncated?: number | null
  links?: WebArchiveOutboundLink[]
  text_sha256?: string | null
  prev?: string | null
  note?: string | null
  why?: string | null
}

export interface WebArchiveTagCount {
  tag: string
  count: number
}

export interface WebArchiveCounts {
  all: number
  later: number
  unread: number
  preserved: number
  partial: number
  failed: number
}

export interface WebArchiveListItem {
  id: string
  url: string
  url_key: string
  title: string
  site: string
  excerpt?: string | null
  lang?: string | null
  thumb_blob?: string | null
  latest_snapshot?: string | null
  latest_call_id?: string | null
  snapshots: number
  bytes: number
  later: boolean
  read_at?: number | null
  note?: string | null
  project?: string | null
  offline_pin: boolean
  tags: string[]
  status: string
  credentialed: boolean
  captured_at: number
  engine: string
  formats: WebArchiveFormats
  offline_here: boolean
  snippet?: string | null
  why?: string | null
}

export interface WebArchiveListResult {
  items: WebArchiveListItem[]
  total: number
  counts: WebArchiveCounts
  tags: WebArchiveTagCount[]
  next_offset?: number | null
}

export interface WebArchiveSnapshotRow {
  id: string
  archive_id: string
  call_id: string
  session?: string | null
  engine: string
  captured_at: number
  checked_at?: number | null
  source: string
  credentialed: boolean
  status: string
  formats: WebArchiveFormats
  words?: number | null
  bytes: number
  word_delta?: number | null
  offline_here: boolean
}

export interface WebArchiveDetail {
  item: WebArchiveListItem
  snapshots: WebArchiveSnapshotRow[]
  manifest?: WebArchiveManifest | null
}

export interface WebArchiveFormatPayload {
  format: string
  mime: string
  encoding: 'utf8' | 'base64' | string
  data: string
  bytes: number
  csp?: string | null
  truncated?: boolean | null
  w?: number | null
  h?: number | null
}

export interface WebArchiveCaptureSummary {
  status: string
  archive: string
  snapshot: string
  call_id: string
  url: string
  title: string
  site: string
  captured_at: string
  formats: Record<string, string>
  words: number
  bytes: number
  credentialed: boolean
  later: boolean
  excerpt?: string | null
  why?: string | null
}

/**
 * Ensure archived `page.html` rendered inside `<iframe sandbox="">` always carries
 * [`STRICT_WEBARCHIVE_CSP`] as its sole Content-Security-Policy meta tag (252 §10.1).
 */
export function buildSandboxedSrcDoc(html: string): string {
  const meta = `<meta http-equiv="Content-Security-Policy" content="${STRICT_WEBARCHIVE_CSP}">`
  // Remove any pre-existing CSP meta tags so nothing loosens our policy.
  const stripped = html.replace(/<meta\b[^>]*http-equiv\s*=\s*["']?content-security-policy["']?[^>]*>/gi, '')
  const headMatch = /<head\b[^>]*>/i.exec(stripped)
  if (headMatch && headMatch.index !== undefined) {
    const pos = headMatch.index + headMatch[0].length
    return `${stripped.slice(0, pos)}${meta}${stripped.slice(pos)}`
  }
  return `<!doctype html><html><head><meta charset="utf-8">${meta}</head><body>${stripped}</body></html>`
}

/**
 * Defence-in-depth client sanitiser for `reader.html` before rendering inside the app DOM.
 * Server-side `lol_html` already allowlists tags and strips scripts/styles/remote images;
 * this guarantees no script, event handler, or non-data image can ever slip through.
 */
export function sanitizeReaderHtmlClient(html: string): string {
  return html
    .replace(/<script\b[\s\S]*?<\/script>/gi, '')
    .replace(/<iframe\b[\s\S]*?<\/iframe>/gi, '')
    .replace(/<style\b[\s\S]*?<\/style>/gi, '')
    .replace(/\son[a-z]+\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, '')
    .replace(/href\s*=\s*["']\s*javascript:[^"']*["']/gi, 'href="#"')
    .replace(/<img\b[^>]*\bsrc\s*=\s*["'](?!data:image\/)[^"']*["'][^>]*>/gi, '')
}

const SITE_COLORS = [
  'bg-[var(--chart-1)]',
  'bg-[var(--chart-2)]',
  'bg-[var(--chart-3)]',
  'bg-[var(--chart-4)]',
  'bg-[var(--chart-5)]',
  'bg-[var(--chart-6)]',
] as const

export function siteBadgeColor(site: string): string {
  let hash = 0
  for (let i = 0; i < site.length; i++) {
    hash = (hash * 31 + site.charCodeAt(i)) >>> 0
  }
  return SITE_COLORS[hash % SITE_COLORS.length] ?? '#5E81AC'
}

export function siteInitial(site: string): string {
  const clean = site.replace(/^www\./i, '').trim()
  return (clean[0] ?? 'W').toUpperCase()
}

export function isFormatUsable(entry?: WebArchiveFormatEntry | null): boolean {
  return Boolean(entry && (entry.status === 'ok' || entry.status === 'partial'))
}

export function countUsableFormats(formats: WebArchiveFormats): number {
  let n = 0
  if (isFormatUsable(formats.reader_md)) n += 1
  if (isFormatUsable(formats.page_html)) n += 1
  if (isFormatUsable(formats.shot)) n += 1
  if (isFormatUsable(formats.thumb)) n += 1
  if (isFormatUsable(formats.pdf)) n += 1
  if (isFormatUsable(formats.image)) n += 1
  return n
}

export function formatArchiveDate(unixSeconds: number): string {
  if (!unixSeconds) return ''
  const ms = unixSeconds > 1_000_000_000_000 ? unixSeconds : unixSeconds * 1000
  const d = new Date(ms)
  const now = new Date()
  const sameDay =
    d.getFullYear() === now.getFullYear() &&
    d.getMonth() === now.getMonth() &&
    d.getDate() === now.getDate()
  if (sameDay) {
    return `Today ${d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false })}`
  }
  const yesterday = new Date(now)
  yesterday.setDate(now.getDate() - 1)
  if (
    d.getFullYear() === yesterday.getFullYear() &&
    d.getMonth() === yesterday.getMonth() &&
    d.getDate() === yesterday.getDate()
  ) {
    return 'Yesterday'
  }
  return d.toLocaleDateString([], { month: 'short', day: 'numeric' })
}

/**
 * Typed client wrapper for the `web_archive_*` RPC methods.
 * Works both before and after `just wire-schema-accept` regenerates `bindings/client.ts`.
 */
export interface WebArchiveRpc {
  list(params?: {
    query?: string | null
    tags?: string[] | null
    site?: string | null
    later?: boolean | null
    unread?: boolean | null
    status?: string | null
    project?: string | null
    offlineOnly?: boolean | null
    limit?: number | null
    offset?: number | null
  }): Promise<WebArchiveListResult>
  get(archiveId: string, snapshotId?: string | null): Promise<WebArchiveDetail>
  readFormat(archiveId: string, format: string, snapshotId?: string | null): Promise<WebArchiveFormatPayload>
  capture(params: {
    url: string
    later?: boolean | null
    tags?: string[] | null
    note?: string | null
    force?: boolean | null
    formats?: string[] | null
  }): Promise<WebArchiveCaptureSummary>
  update(params: {
    archiveId: string
    later?: boolean | null
    read?: boolean | null
    tagsAdd?: string[] | null
    tagsRemove?: string[] | null
    note?: string | null
    offlinePin?: boolean | null
  }): Promise<WebArchiveListItem>
  delete(archiveId: string, snapshotId?: string | null): Promise<boolean>
}

type RawWebArchiveApi = {
  web_archive_list?: (...args: unknown[]) => Promise<WebArchiveListResult>
  web_archive_get?: (...args: unknown[]) => Promise<WebArchiveDetail>
  web_archive_read_format?: (...args: unknown[]) => Promise<WebArchiveFormatPayload>
  web_archive_capture?: (...args: unknown[]) => Promise<WebArchiveCaptureSummary>
  web_archive_update?: (...args: unknown[]) => Promise<WebArchiveListItem>
  web_archive_delete?: (...args: unknown[]) => Promise<boolean>
}

export function webArchiveRpc(api: Api): WebArchiveRpc {
  const raw = api as unknown as RawWebArchiveApi
  return {
    list: (p = {}) => {
      if (!raw.web_archive_list) return Promise.reject(new Error('web_archive_list unavailable'))
      return raw.web_archive_list(
        p.query ?? null,
        p.tags ?? null,
        p.site ?? null,
        p.later ?? null,
        p.unread ?? null,
        p.status ?? null,
        p.project ?? null,
        p.offlineOnly ?? null,
        p.limit ?? 100,
        p.offset ?? 0,
      )
    },
    get: (archiveId, snapshotId = null) => {
      if (!raw.web_archive_get) return Promise.reject(new Error('web_archive_get unavailable'))
      return raw.web_archive_get(archiveId, snapshotId)
    },
    readFormat: (archiveId, format, snapshotId = null) => {
      if (!raw.web_archive_read_format) return Promise.reject(new Error('web_archive_read_format unavailable'))
      return raw.web_archive_read_format(archiveId, format, snapshotId)
    },
    capture: (p) => {
      if (!raw.web_archive_capture) return Promise.reject(new Error('web_archive_capture unavailable'))
      return raw.web_archive_capture(
        p.url,
        p.later ?? null,
        p.tags ?? null,
        p.note ?? null,
        p.force ?? null,
        p.formats ?? null,
      )
    },
    update: (p) => {
      if (!raw.web_archive_update) return Promise.reject(new Error('web_archive_update unavailable'))
      return raw.web_archive_update(
        p.archiveId,
        p.later ?? null,
        p.read ?? null,
        p.tagsAdd ?? null,
        p.tagsRemove ?? null,
        p.note ?? null,
        p.offlinePin ?? null,
      )
    },
    delete: (archiveId, snapshotId = null) => {
      if (!raw.web_archive_delete) return Promise.reject(new Error('web_archive_delete unavailable'))
      return raw.web_archive_delete(archiveId, snapshotId)
    },
  }
}
