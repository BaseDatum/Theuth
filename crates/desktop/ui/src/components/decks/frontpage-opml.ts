// 249 §3.2 & P4-1: client-side OPML 2.0 import and export.
// Import parses XML via the browser's `DOMParser` and extracts `{url, title}` pairs (deduped against
// existing feeds); Export serializes `config.feeds` into valid OPML 2.0 XML. No Rust needed.

export type OpmlFeedEntry = {
  url: string
  title: string
}

export type OpmlParseResult = {
  feeds: OpmlFeedEntry[]
  totalInFile: number
  invalidCount: number
}

export type OpmlImportPlan = {
  toAdd: OpmlFeedEntry[]
  skippedDuplicates: number
  totalInFile: number
  invalidCount: number
}

/** Normalize a feed URL for duplicate comparison (lowercase scheme+host, strip trailing slash). */
export function normalizeFeedUrl(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  try {
    const u = new URL(trimmed)
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null
    u.hash = ''
    let s = u.toString()
    if (s.endsWith('/') && u.pathname.length > 1) s = s.slice(0, -1)
    return s
  } catch {
    return null
  }
}

function escapeXmlAttr(s: string): string {
  return s
    .replaceAll('&', '&amp;')
    .replaceAll('"', '&quot;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll("'", '&apos;')
}

function escapeXmlText(s: string): string {
  return s
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
}

/**
 * Parse an OPML 1.0/2.0 document using `DOMParser`, collecting every `<outline>` that carries
 * an `http(s)` `xmlUrl` attribute. Nested category folders are traversed automatically.
 */
export function parseOpml(xmlText: string): OpmlParseResult {
  const parser = new DOMParser()
  const doc = parser.parseFromString(xmlText, 'text/xml')
  const parseErr = doc.querySelector('parsererror')
  if (parseErr) {
    throw new Error(`Invalid OPML XML: ${parseErr.textContent?.trim() || 'parse error'}`)
  }

  const outlines = Array.from(doc.getElementsByTagName('outline'))
  const feeds: OpmlFeedEntry[] = []
  let totalInFile = 0
  let invalidCount = 0

  for (const el of outlines) {
    const rawUrl = el.getAttribute('xmlUrl') ?? el.getAttribute('xmlurl')
    if (rawUrl === null) continue
    totalInFile += 1
    const norm = normalizeFeedUrl(rawUrl)
    if (!norm) {
      invalidCount += 1
      continue
    }
    const rawTitle = (el.getAttribute('title') ?? el.getAttribute('text') ?? '').trim()
    let title = rawTitle
    if (!title) {
      try {
        title = new URL(norm).hostname.replace(/^www\./, '')
      } catch {
        title = norm
      }
    }
    feeds.push({ url: norm, title })
  }

  return { feeds, totalInFile, invalidCount }
}

/**
 * Compute which feeds from an OPML file should be added vs skipped as duplicates against `existingUrls`
 * (also deduping duplicates within the OPML file itself).
 */
export function planOpmlImport(xmlText: string, existingUrls: readonly string[]): OpmlImportPlan {
  const parsed = parseOpml(xmlText)
  const seen = new Set<string>()
  for (const u of existingUrls) {
    const norm = normalizeFeedUrl(u)
    if (norm) seen.add(norm)
  }

  const toAdd: OpmlFeedEntry[] = []
  let skippedDuplicates = 0
  for (const entry of parsed.feeds) {
    if (seen.has(entry.url)) {
      skippedDuplicates += 1
      continue
    }
    seen.add(entry.url)
    toAdd.push(entry)
  }

  return {
    toAdd,
    skippedDuplicates,
    totalInFile: parsed.totalInFile,
    invalidCount: parsed.invalidCount,
  }
}

/** Serialize feeds into a valid OPML 2.0 XML document. */
export function buildOpml(
  feeds: ReadonlyArray<{ url: string; title?: string | null; htmlUrl?: string | null }>,
  docTitle = 'My front page',
  createdAt: Date = new Date(),
): string {
  const lines: string[] = [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<opml version="2.0">',
    '  <head>',
    `    <title>${escapeXmlText(docTitle)}</title>`,
    `    <dateCreated>${escapeXmlText(createdAt.toUTCString())}</dateCreated>`,
    '  </head>',
    '  <body>',
  ]
  for (const f of feeds) {
    const url = f.url.trim()
    if (!url) continue
    const title = (f.title?.trim() || url)
    const htmlAttr = f.htmlUrl?.trim() ? ` htmlUrl="${escapeXmlAttr(f.htmlUrl.trim())}"` : ''
    lines.push(
      `    <outline type="rss" text="${escapeXmlAttr(title)}" title="${escapeXmlAttr(title)}" xmlUrl="${escapeXmlAttr(url)}"${htmlAttr} />`,
    )
  }
  lines.push('  </body>', '</opml>', '')
  return lines.join('\n')
}
