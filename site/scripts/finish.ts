// After `react-router build`: build/client → dist, then generate and verify every crawl-facing artifact.
import { existsSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { glob } from 'node:fs/promises'
import { join } from 'node:path'
import { createGetUrl, getSlugs } from 'fumadocs-core/source'

const ROOT = new URL('..', import.meta.url).pathname
const DIST = join(ROOT, 'dist')
const SITE = 'https://theuth.io'
const STATS = '/statistics'

rmSync(DIST, { recursive: true, force: true })
renameSync(join(ROOT, 'build/client'), DIST)
rmSync(join(ROOT, 'build'), { recursive: true, force: true })
// The relay's fallback is the full prerendered homepage. RR's extra copy is dead weight.
rmSync(join(DIST, '__spa-fallback.html'), { force: true })

const getUrl = createGetUrl('/docs')
const files = (await Array.fromAsync(glob('**/*.mdx', { cwd: join(ROOT, 'content/docs') }))).sort()
const field = (frontmatter: string, name: string) => {
  const value = new RegExp(`^${name}:\\s*(.+)$`, 'm').exec(frontmatter)?.[1]?.trim() ?? ''
  return value.replace(/^(['"])(.*)\1$/, '$2')
}
const pages = files.map((file) => {
  const raw = readFileSync(join(ROOT, 'content/docs', file), 'utf8')
  const match = /^---\r?\n([\s\S]*?)\r?\n---/.exec(raw)
  const frontmatter = match?.[1] ?? ''
  return {
    file,
    url: getUrl(getSlugs(file)),
    title: field(frontmatter, 'title'),
    description: field(frontmatter, 'description'),
    body: match ? raw.slice(match[0].length).replace(/^\r?\n/, '') : raw,
  }
})
const urls = pages.map((page) => page.url).sort()
const sitemapUrls = ['/', STATS, ...urls]
const sitemap = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${sitemapUrls
  .map((url) => `  <url><loc>${SITE}${url}</loc></url>`)
  .join('\n')}\n</urlset>\n`
writeFileSync(join(DIST, 'sitemap.xml'), sitemap)

const readIfExists = (path: string) => (existsSync(path) ? readFileSync(path, 'utf8') : '')
const decodeEntities = (text: string) =>
  text.replace(/&(#x[0-9a-f]+|#\d+|amp|lt|gt|quot|apos|nbsp);/gi, (entity, code: string) => {
    const lower = code.toLowerCase()
    if (lower === 'amp') return '&'
    if (lower === 'lt') return '<'
    if (lower === 'gt') return '>'
    if (lower === 'quot') return '"'
    if (lower === 'apos') return "'"
    if (lower === 'nbsp') return ' '
    if (lower.startsWith('#x')) return String.fromCodePoint(Number.parseInt(lower.slice(2), 16))
    if (lower.startsWith('#')) return String.fromCodePoint(Number.parseInt(lower.slice(1), 10))
    return entity
  })
const htmlToText = (html: string) =>
  decodeEntities(
    html
      .replace(/<!--([\s\S]*?)-->/g, '')
      .replace(/<(script|style|svg)\b[^>]*>[\s\S]*?<\/\1>/gi, '')
      .replace(/<a\b[^>]*href=["']([^"']+)["'][^>]*>([\s\S]*?)<\/a>/gi, (_match, href: string, label: string) => {
        const target = href.startsWith('/') ? `${SITE}${href}` : href
        return `${label} (${target})`
      })
      .replace(/<br\s*\/?>/gi, '\n')
      .replace(/<\/t[dh]>/gi, ' | ')
      .replace(/<\/(?:h[1-6]|p|li|tr|section|article|div|ul|ol|table|pre|blockquote)>/gi, '\n')
      .replace(/<[^>]+>/g, ''),
  )
    .split('\n')
    .map((line) => line.replace(/\s+/g, ' ').trim())
    .filter(Boolean)
    .join('\n')
const extract = (html: string, tag: string) => new RegExp(`<${tag}\\b[^>]*>([\\s\\S]*?)<\\/${tag}>`, 'i').exec(html)?.[1] ?? ''

const normalizeGeneratedCopy = (text: string) => text.replace(/\s*—\s*/g, ': ').replace(/\s*–\s*/g, '-')

const homeHtml = readIfExists(join(DIST, 'index.html'))
const statsHtml = readIfExists(join(DIST, STATS, 'index.html'))
const homeText = htmlToText(extract(homeHtml, 'main'))
const statsText = htmlToText(extract(statsHtml, 'article'))

const summary =
  'theuth is a personal AI for one-person organisations and anyone with more to do than hours. You give it a goal in plain words, say what it may do alone and step away; it breaks the work down, does it on your own computer, keeps only the changes it can show are better and stops to ask before anything you marked as yours to decide. You answer from the iPhone and iPad app or from Slack, Signal, Telegram or WhatsApp. In the morning you read a short report. It runs as a desktop app on macOS, Windows and Linux, with the iPhone and iPad app in TestFlight beta. It keeps working for as long as the machine it runs on is on and awake, such as a computer at home or a cloud server of your own. Passwords and keys live in an encrypted vault and are never shown to the AI model. Full documentation is at https://theuth.io/docs.'
const llms = `# theuth\n\n> ${summary}\n\n## Primary pages.\n\n- [theuth](${SITE}/): Product overview and downloads.\n- [AI agent statistics for 2026](${SITE}/statistics): Sourced statistics, methodology and places where studies disagree.\n- [Why theuth](${SITE}/docs/getting-started/why-theuth): Direct comparisons and answers about coding agents, cloud sandboxes, MCP, secrets and sharing.\n\n## Documentation.\n\n${pages
  .map((page) => `- [${page.title}](${SITE}${page.url}): ${page.description}`)
  .join('\n')}\n`
const normalizedLlms = normalizeGeneratedCopy(llms)
writeFileSync(join(DIST, 'llms.txt'), normalizedLlms)

const fullSections = [
  `# theuth\n\n> ${summary}`,
  `## Product overview.\n\nSource: ${SITE}/\n\n${homeText}`,
  `## AI agent statistics for 2026.\n\nSource: ${SITE}/statistics\n\n${statsText}`,
  ...pages.map((page) => {
    const body = page.body.replace(/\]\(\/(?=docs\b|statistics\b)/g, `](${SITE}/`)
    return `## ${page.title}.\n\nSource: ${SITE}${page.url}\n\n${body}`
  }),
]
const llmsFull = normalizeGeneratedCopy(`${fullSections.join('\n\n---\n\n')}\n`)
writeFileSync(join(DIST, 'llms-full.txt'), llmsFull)

const containsType = (value: unknown, type: string): boolean => {
  if (Array.isArray(value)) return value.some((entry) => containsType(entry, type))
  if (!value || typeof value !== 'object') return false
  const record = value as Record<string, unknown>
  const ownType = record['@type']
  if (ownType === type || (Array.isArray(ownType) && ownType.includes(type))) return true
  return Object.values(record).some((entry) => containsType(entry, type))
}
const hasJsonLdType = (html: string, type: string) => {
  for (const match of html.matchAll(/<script[^>]*type=["']application\/ld\+json["'][^>]*>([\s\S]*?)<\/script>/gi)) {
    try {
      if (containsType(JSON.parse(match[1] ?? '{}'), type)) return true
    } catch {
      // The required-type check below reports invalid or missing markup as a build problem.
    }
  }
  return false
}

const problems: string[] = []
if (!homeHtml) problems.push('dist/index.html missing')
else {
  if (!/<title>[^<]+<\/title>/.test(homeHtml)) problems.push('/: no <title>')
  if (!homeHtml.includes(`<link rel="canonical" href="${SITE}/"`)) problems.push('/: no canonical')
  if (!homeHtml.includes('<main id="main">')) problems.push('/: no prerendered main element')
  if (!homeText.includes('It keeps working when you stop.')) problems.push('/: no prerendered marketing copy')
  if (!hasJsonLdType(homeHtml, 'Organization')) problems.push('/: no Organization JSON-LD')
  if (!hasJsonLdType(homeHtml, 'SoftwareApplication')) problems.push('/: no SoftwareApplication JSON-LD')
}
if (!statsHtml) problems.push('/statistics: no prerendered HTML')
else {
  if (!/<title>[^<]+<\/title>/.test(statsHtml)) problems.push('/statistics: no <title>')
  if (!statsHtml.includes(`<link rel="canonical" href="${SITE}/statistics"`)) problems.push('/statistics: no canonical')
  if (!statsHtml.includes('<article')) problems.push('/statistics: no article body')
  if (statsText.length < 1000) problems.push('/statistics: prerendered article text is too short')
  if (!hasJsonLdType(statsHtml, 'Article')) problems.push('/statistics: no Article JSON-LD')
  if (!hasJsonLdType(statsHtml, 'Dataset')) problems.push('/statistics: no Dataset JSON-LD')
}
for (const url of urls) {
  const html = readIfExists(join(DIST, url, 'index.html'))
  if (!html) {
    problems.push(`${url}: no prerendered HTML`)
    continue
  }
  if (!/<title>[^<]+<\/title>/.test(html)) problems.push(`${url}: no <title>`)
  if (!html.includes(`<link rel="canonical" href="${SITE}${url}"`)) problems.push(`${url}: no canonical`)
  if (!html.includes('<article')) problems.push(`${url}: no article body`)
  if (!hasJsonLdType(html, 'TechArticle')) problems.push(`${url}: no TechArticle JSON-LD`)
  if (!hasJsonLdType(html, 'BreadcrumbList')) problems.push(`${url}: no BreadcrumbList JSON-LD`)
  // Client navigation renders from this file (routes/docs.tsx): the browser bundle has page bodies only.
  const file = pages.find((page) => page.url === url)?.file ?? ''
  if (!readIfExists(join(DIST, `${url}.data`)).includes(file)) problems.push(`${url}: no prerendered .data for ${file}`)
  if (url === '/docs/getting-started/why-theuth' && !hasJsonLdType(html, 'FAQPage'))
    problems.push(`${url}: no FAQPage JSON-LD`)
}
for (const url of sitemapUrls) {
  if (!sitemap.includes(`<loc>${SITE}${url}</loc>`)) problems.push(`sitemap.xml: missing ${url}`)
}
if (!llms.includes(`](${SITE}/statistics)`)) problems.push('llms.txt: missing /statistics')
if (!llms.includes(`](${SITE}/docs/getting-started/why-theuth)`)) problems.push('llms.txt: missing buyer guide')
if (statsText.length < 1000) problems.push('llms-full.txt: statistics body missing')
if (homeText.length < 1000) problems.push('llms-full.txt: homepage body missing')
if (/[—–]/.test(normalizedLlms + llmsFull)) problems.push('llms files: em or en dash found')
if (/zero-knowledge|nothing leaves your machine/i.test(normalizedLlms + llmsFull))
  problems.push('llms files: banned phrase found')
const robots = readIfExists(join(DIST, 'robots.txt'))
for (const agent of ['OAI-SearchBot', 'GPTBot', 'ClaudeBot', 'PerplexityBot', 'Google-Extended']) {
  if (!robots.includes(`User-agent: ${agent}`)) problems.push(`robots.txt: missing ${agent}`)
}
if (!robots.includes('Disallow: /api/')) problems.push('robots.txt: /api/ is not disallowed')
try {
  const records = JSON.parse(readFileSync(join(DIST, 'api/search'), 'utf8')) as { url?: string }[]
  if (records.length !== urls.length) problems.push(`dist/api/search: ${records.length} records for ${urls.length} pages`)
} catch (error) {
  problems.push(`dist/api/search: ${(error as Error).message}`)
}
if (problems.length) {
  console.error(problems.join('\n'))
  process.exit(1)
}
console.log(`dist ok: full homepage, statistics, ${urls.length} docs pages, sitemap.xml, llms.txt, llms-full.txt, robots.txt, api/search`)
