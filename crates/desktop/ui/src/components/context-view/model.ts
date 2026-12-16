// Pure data model, formatting, block classification, prompt-section fallback parsing,
// window-bar aggregation, and long-body paging for the Context View and Prompt View.
// All colours reference CSS theme tokens (`var(--...)`) only — never raw literals.

export type ContextBlockKind =
  | 'system_section'
  | 'tools'
  | 'summary'
  | 'memory_view'
  | 'log_marker'
  | 'ledger'
  | 'knowledge'
  | 'user'
  | 'assistant'
  | 'tool_call'
  | 'tool_result'
  | 'attachment'
  | 'note'

export type ContextCacheState = 'cached' | 'fresh'
export type ContextBlockMark = 'pin' | 'trim'

export type ContextBlock = {
  id: string
  kind: ContextBlockKind
  label: string
  subtitle?: string | null
  section_id?: string | null
  group?: string | null
  seq?: number | null
  tokens: number
  bytes: number
  flat_tokens?: number
  window_share: number
  cache: ContextCacheState
  cache_note?: string | null
  entered_at?: string | null
  mark?: ContextBlockMark | null
  mark_reason?: string | null
  mark_applied?: boolean
  content: string
  raw: string
  raw_is_json?: boolean
}

export type ContextViewData = {
  session: string
  model: string
  memory_mode: string
  transport: string
  window_tokens: number
  estimated_tokens: number
  total_bytes: number
  cached_tokens: number
  fresh_tokens: number
  bytes_per_token: number
  last_input_tokens?: number | null
  last_cache_read_tokens?: number | null
  cache_warm: boolean
  live: boolean
  external_harness?: string | null
  raw_system_prompt: string
  blocks: ContextBlock[]
}

export type KindStyle = {
  label: string
  shortLabel: string
  /** CSS variable token name (e.g. `--project-lapis`) used for chip fg, tinted bg, and window-bar segment. */
  token: string
  filterGroup: FilterGroupId
}

export type FilterGroupId = 'all' | 'system' | 'tools' | 'memory' | 'conversation' | 'attachments'

export const FILTER_GROUPS: readonly { id: FilterGroupId; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'system', label: 'System' },
  { id: 'tools', label: 'Tools' },
  { id: 'memory', label: 'Memory' },
  { id: 'conversation', label: 'Messages' },
  { id: 'attachments', label: 'Media' },
]

export const KIND_STYLE: Record<ContextBlockKind, KindStyle> = {
  system_section: { label: 'System', shortLabel: 'System', token: '--project-lapis', filterGroup: 'system' },
  tools: { label: 'Tools', shortLabel: 'Tools', token: '--project-faience', filterGroup: 'tools' },
  summary: { label: 'Summary', shortLabel: 'Summary', token: '--project-sand', filterGroup: 'memory' },
  memory_view: { label: 'Memory', shortLabel: 'Memory', token: '--project-sand', filterGroup: 'memory' },
  log_marker: { label: 'Log marker', shortLabel: 'Log', token: '--project-umber', filterGroup: 'memory' },
  ledger: { label: 'Ledger', shortLabel: 'Ledger', token: '--share-amber', filterGroup: 'memory' },
  knowledge: { label: 'Knowledge', shortLabel: 'Knowledge', token: '--project-plum', filterGroup: 'memory' },
  user: { label: 'User', shortLabel: 'User', token: '--fg-accent', filterGroup: 'conversation' },
  assistant: { label: 'Assistant', shortLabel: 'Assistant', token: '--project-malachite', filterGroup: 'conversation' },
  tool_call: { label: 'Tool call', shortLabel: 'Call', token: '--project-nile', filterGroup: 'conversation' },
  tool_result: { label: 'Tool result', shortLabel: 'Result', token: '--project-slate', filterGroup: 'conversation' },
  attachment: { label: 'Attachment', shortLabel: 'Media', token: '--project-carnelian', filterGroup: 'attachments' },
  note: { label: 'Note', shortLabel: 'Note', token: '--fg-secondary', filterGroup: 'conversation' },
}

/** Sub-tag styling for System Prompt sections so Prompt View cards are visually distinct by origin. */
export function promptSectionChip(sectionId: string | null | undefined): { label: string; token: string } {
  const id = sectionId ?? ''
  if (id.startsWith('plugin.')) return { label: 'Plugin', token: '--project-faience' }
  if (id.startsWith('skills.')) return { label: 'Skills', token: '--project-plum' }
  if (id === 'core.runtime' || id === 'core.loadout_menu') return { label: 'Runtime', token: '--project-slate' }
  if (id === 'core.log' || id === 'core.endless' || id === 'core.context_trim' || id === 'core.parent_view') {
    return { label: 'Memory', token: '--project-sand' }
  }
  if (id === 'core.standing') return { label: 'prompt.md', token: '--project-umber' }
  if (id === 'core.guidance') return { label: 'Guidance', token: '--project-malachite' }
  return { label: 'Core', token: '--project-lapis' }
}

/** Compute inline theme-token styles for a chip or accent bar from a CSS token name. */
export function chipStyle(token: string): { color: string; backgroundColor: string; borderColor: string } {
  return {
    color: `var(${token})`,
    backgroundColor: `color-mix(in srgb, var(${token}) 13%, transparent)`,
    borderColor: `color-mix(in srgb, var(${token}) 32%, transparent)`,
  }
}

/** Accent rail colour for a block's left edge. */
export function railColor(token: string): string {
  return `color-mix(in srgb, var(${token}) 55%, transparent)`
}

/** Compact token formatting (`124`, `4.2k`, `112.4k`). */
export function formatTokens(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0'
  if (n < 1_000) return `${Math.round(n)}`
  if (n < 10_000) return `${(n / 1_000).toFixed(1)}k`
  if (n < 1_000_000) return `${(n / 1_000).toFixed(1)}k`
  return `${(n / 1_000_000).toFixed(2)}M`
}

/** Compact byte formatting (`420 B`, `12.4 KB`, `1.2 MB`). */
export function formatBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  if (n < 1024) return `${Math.round(n)} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / (1024 * 1024)).toFixed(2)} MB`
}

/** Format a fraction (`0.042`) as a concise percentage (`4.2%`, `<0.1%`). */
export function formatShare(share: number): string {
  if (!Number.isFinite(share) || share <= 0) return '0%'
  const pct = share * 100
  if (pct < 0.1) return '<0.1%'
  if (pct < 10) return `${pct.toFixed(1)}%`
  return `${Math.round(pct)}%`
}

/** Concise relative timestamp for `entered_at`. */
export function formatEnteredAt(iso: string | null | undefined, nowMs = Date.now()): string | null {
  if (!iso) return null
  const ms = Date.parse(iso)
  if (!Number.isFinite(ms)) return null
  const diffSec = Math.max(0, Math.round((nowMs - ms) / 1000))
  if (diffSec < 60) return 'just now'
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`
  if (diffSec < 86_400) return `${Math.floor(diffSec / 3600)}h ago`
  return `${Math.floor(diffSec / 86_400)}d ago`
}

export type WindowSegment = {
  id: string
  label: string
  token: string
  tokens: number
  pct: number
}

/** Group blocks into ordered segments for the top context-window fill bar. */
export function buildWindowSegments(blocks: readonly ContextBlock[], windowTokens: number): WindowSegment[] {
  if (windowTokens <= 0) return []
  const buckets: { id: string; label: string; token: string; kinds: readonly ContextBlockKind[] }[] = [
    { id: 'system', label: 'System prompt', token: '--project-lapis', kinds: ['system_section'] },
    { id: 'tools', label: 'Tools', token: '--project-faience', kinds: ['tools'] },
    { id: 'memory', label: 'Memory & ledger', token: '--project-sand', kinds: ['summary', 'memory_view', 'log_marker', 'ledger'] },
    { id: 'knowledge', label: 'Knowledge', token: '--project-plum', kinds: ['knowledge'] },
    { id: 'messages', label: 'Messages', token: '--fg-accent', kinds: ['user', 'assistant', 'note'] },
    { id: 'tool_io', label: 'Tool calls & results', token: '--project-nile', kinds: ['tool_call', 'tool_result'] },
    { id: 'media', label: 'Attachments', token: '--project-carnelian', kinds: ['attachment'] },
  ]
  const out: WindowSegment[] = []
  for (const b of buckets) {
    const tokens = blocks.reduce((acc, blk) => (b.kinds.includes(blk.kind) ? acc + blk.tokens : acc), 0)
    if (tokens > 0) {
      out.push({
        id: b.id,
        label: b.label,
        token: b.token,
        tokens,
        pct: Math.min(100, (tokens / windowTokens) * 100),
      })
    }
  }
  return out
}

/** Filter blocks by selected filter group. */
export function filterBlocks(blocks: readonly ContextBlock[], group: FilterGroupId): ContextBlock[] {
  if (group === 'all') return [...blocks]
  return blocks.filter((b) => KIND_STYLE[b.kind].filterGroup === group)
}

/** Threshold above which a card body starts collapsed with a preview. */
export const COLLAPSE_LINE_LIMIT = 8
export const COLLAPSE_CHAR_LIMIT = 600
/** Page size in characters for very long blocks when expanded. */
export const PAGE_CHAR_SIZE = 4_000

export function isCollapsible(text: string): boolean {
  if (text.length > COLLAPSE_CHAR_LIMIT) return true
  let lines = 1
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10 && ++lines > COLLAPSE_LINE_LIMIT) return true
  }
  return false
}

export function previewText(text: string): string {
  const lines = text.split('\n')
  const sliced = lines.slice(0, COLLAPSE_LINE_LIMIT).join('\n')
  if (sliced.length <= COLLAPSE_CHAR_LIMIT) return sliced
  return sliced.slice(0, COLLAPSE_CHAR_LIMIT).trimEnd() + '…'
}

/** Split a long body cleanly on line boundaries into pages of ~`pageSize` chars. */
export function paginateText(text: string, pageSize = PAGE_CHAR_SIZE): string[] {
  if (text.length <= pageSize) return [text]
  const pages: string[] = []
  let pos = 0
  while (pos < text.length) {
    const end = Math.min(pos + pageSize, text.length)
    if (end >= text.length) {
      pages.push(text.slice(pos))
      break
    }
    // Prefer breaking at the last newline in the second half of the page.
    const nl = text.lastIndexOf('\n', end)
    const cut = nl > pos + Math.floor(pageSize * 0.5) ? nl + 1 : end
    pages.push(text.slice(pos, cut))
    pos = cut
  }
  return pages
}

/** Build the global Raw representation for the full Context View. */
export function formatGlobalRawContext(view: ContextViewData): string {
  return JSON.stringify(
    {
      session: view.session,
      model: view.model,
      memory_mode: view.memory_mode,
      transport: view.transport,
      window_tokens: view.window_tokens,
      estimated_tokens: view.estimated_tokens,
      total_bytes: view.total_bytes,
      cached_tokens: view.cached_tokens,
      fresh_tokens: view.fresh_tokens,
      bytes_per_token: Number(view.bytes_per_token.toFixed(3)),
      last_input_tokens: view.last_input_tokens ?? null,
      last_cache_read_tokens: view.last_cache_read_tokens ?? null,
      cache_warm: view.cache_warm,
      blocks: view.blocks.map((b) => ({
        id: b.id,
        kind: b.kind,
        label: b.label,
        subtitle: b.subtitle ?? undefined,
        seq: b.seq ?? undefined,
        tokens: b.tokens,
        bytes: b.bytes,
        cache: b.cache,
        mark: b.mark ?? undefined,
        entered_at: b.entered_at ?? undefined,
        raw: b.raw_is_json ? tryParseJson(b.raw) : b.raw,
      })),
    },
    null,
    2,
  )
}

function tryParseJson(s: string): unknown {
  try {
    return JSON.parse(s)
  } catch {
    return s
  }
}

/**
 * Fallback parser for older engines that only expose `get_prompt(session)` (plain text)
 * without `session_context_view`: splits the assembled prompt into logical section cards
 * on top-level `## Heading` lines so the Prompt View keeps the exact same card UX everywhere.
 */
export function parseRawPromptToBlocks(rawPrompt: string, bpt = 2.7, windowTokens = 200_000): ContextBlock[] {
  const trimmed = rawPrompt.trim()
  if (!trimmed) return []
  const lines = trimmed.split('\n')
  const sections: { id: string; label: string; body: string[] }[] = []
  let current: { id: string; label: string; body: string[] } = {
    id: 'core.header',
    label: 'Persona & environment',
    body: [],
  }
  const flush = () => {
    const text = current.body.join('\n').trim()
    if (text) sections.push({ ...current, body: [text] })
  }

  for (const line of lines) {
    const m = /^##\s+(.+?)\s*$/.exec(line)
    if (m) {
      flush()
      const heading = m[1]!
      const slug = heading.toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_|_$/g, '')
      const id =
        slug === 'guidance'
          ? 'core.guidance'
          : slug === 'skills'
            ? 'skills.index'
            : slug === 'runtime'
              ? 'core.runtime'
              : slug === 'peers'
                ? 'core.peers'
                : `plugin.${slug || sections.length}`
      current = { id, label: heading, body: [line] }
    } else {
      current.body.push(line)
    }
  }
  flush()

  return sections.map((s, i) => {
    const text = s.body[0]!
    const bytes = new TextEncoder().encode(text).length
    const tokens = Math.max(1, Math.round(bytes / bpt))
    return {
      id: `sys:${s.id}:${i}`,
      kind: 'system_section',
      label: s.label,
      subtitle: s.id,
      section_id: s.id,
      tokens,
      bytes,
      flat_tokens: 0,
      window_share: windowTokens > 0 ? tokens / windowTokens : 0,
      cache: 'fresh',
      cache_note: null,
      content: text,
      raw: text,
      raw_is_json: false,
    }
  })
}
