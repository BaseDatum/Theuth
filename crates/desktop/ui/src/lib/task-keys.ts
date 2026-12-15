import { QueryClient, QueryClientContext, useQuery } from '@tanstack/react-query'
import { useContext, useMemo } from 'react'
import { useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { Item, ResolvedKey } from '@/rpc/bindings/method.tasks.output'

/** Valid project key pattern: 1–6 uppercase ASCII alphanumerics starting with a letter. */
export const PROJECT_KEY_RE = /^[A-Z][A-Z0-9]{0,5}$/

/** Human-readable task or item key token pattern (`LETTERS-NUMBER`, e.g. `T-412`, `T-7`). */
export const TASK_KEY_TOKEN_RE = /\b[A-Z][A-Z0-9]{0,5}-\d+\b/g

/** Validate an edited project key; empty string is allowed (resets to derived default). */
export function validateProjectKey(raw: string): string | null {
  const trimmed = raw.trim()
  if (trimmed === '') return null
  if (!PROJECT_KEY_RE.test(trimmed)) {
    return 'Key must match [A-Z][A-Z0-9]{0,5} (1–6 uppercase letters/digits starting with a letter).'
  }
  return null
}

/** Human-readable label for a task (`T-412`), falling back to the last 6 chars of its UUID. */
export const taskKeyLabel = (t: Pick<Task, 'id' | 'key'>): string => t.key ?? t.id.slice(-6)

/** Human-readable label for an item (`T-7`), falling back to the last 6 chars of its UUID. */
export const itemKeyLabel = (i: Pick<Item, 'id' | 'key'>): string => i.key ?? i.id.slice(-6)

/**
 * Segments of markdown text where bare task/item keys should NOT be linkified:
 * fenced code blocks (``` or ~~~), inline code spans (`...`), existing markdown links `[...](...)`,
 * and explicit URLs (`https://...`, `http://...`, `theuth://...`).
 */
const SKIP_SEGMENT_RE =
  /(```[\s\S]*?```|~~~[\s\S]*?~~~|`[^`\n]+`|\[[^\]]*\]\([^)]+\)|(?:https?|theuth):\/\/[^\s)\]>]+)/g

/** Extract unique candidate task/item keys (e.g. `T-12`, `T-7`) from prose outside code & links. */
export function extractCandidateTaskKeys(text: string): string[] {
  if (!text) return []
  const out: string[] = []
  const seen = new Set<string>()
  const parts = text.split(SKIP_SEGMENT_RE)
  for (let i = 0; i < parts.length; i += 2) {
    const prose = parts[i]
    if (!prose) continue
    for (const m of prose.matchAll(TASK_KEY_TOKEN_RE)) {
      const token = m[0]
      if (!seen.has(token)) {
        seen.add(token)
        out.push(token)
      }
    }
  }
  return out
}

/**
 * Rewrite resolved task/item keys in markdown prose into clickable `theuth://tasks/<key>` or
 * `theuth://items/<key>` links. Unknown keys stay plain text; fenced code, inline code,
 * existing markdown links, and URLs are never modified.
 */
export function linkifyTaskKeysMarkdown(
  markdown: string,
  resolved: Readonly<Record<string, ResolvedKey>>,
): string {
  if (!markdown || Object.keys(resolved).length === 0) return markdown
  const parts = markdown.split(SKIP_SEGMENT_RE)
  for (let i = 0; i < parts.length; i += 2) {
    const prose = parts[i]
    if (!prose) continue
    parts[i] = prose.replace(TASK_KEY_TOKEN_RE, (token) => {
      const hit = resolved[token]
      if (!hit) return token
      const schemeKind = hit.kind === 'item' ? 'items' : 'tasks'
      const safeTitle = hit.title.replace(/["\\]/g, '').trim()
      return safeTitle
        ? `[${token}](theuth://${schemeKind}/${encodeURIComponent(token)} "${safeTitle}")`
        : `[${token}](theuth://${schemeKind}/${encodeURIComponent(token)})`
    })
  }
  return parts.join('')
}

export type TextKeySegment =
  | { kind: 'text'; text: string }
  | { kind: 'key'; token: string; resolved: ResolvedKey }

/** Split plain text (e.g. a user chat bubble or comment) into text and resolved task/item key links. */
export function splitTextWithTaskKeys(
  text: string,
  resolved: Readonly<Record<string, ResolvedKey>>,
): TextKeySegment[] {
  if (!text || Object.keys(resolved).length === 0) return [{ kind: 'text', text }]
  const out: TextKeySegment[] = []
  const parts = text.split(SKIP_SEGMENT_RE)
  const pushText = (s: string) => {
    if (!s) return
    const last = out[out.length - 1]
    if (last && last.kind === 'text') last.text += s
    else out.push({ kind: 'text', text: s })
  }
  for (let i = 0; i < parts.length; i++) {
    const segment = parts[i] ?? ''
    if (!segment) continue
    if (i % 2 === 1) {
      pushText(segment)
      continue
    }
    let lastIndex = 0
    for (const m of segment.matchAll(TASK_KEY_TOKEN_RE)) {
      const idx = m.index ?? 0
      const token = m[0]
      const hit = resolved[token]
      if (!hit) continue
      if (idx > lastIndex) pushText(segment.slice(lastIndex, idx))
      out.push({ kind: 'key', token, resolved: hit })
      lastIndex = idx + token.length
    }
    if (lastIndex < segment.length) pushText(segment.slice(lastIndex))
  }
  return out.length > 0 ? out : [{ kind: 'text', text }]
}

/** One task or item offered in the composer's `@` mention popover. */
export type TaskMentionEntry = {
  kind: 'task' | 'item'
  id: string
  key: string
  title: string
  project: string | null
  status: string
  updatedMs: number
  open: boolean
}

const KEY_LIKE_QUERY_RE = /^[A-Za-z][A-Za-z0-9]{0,5}-\d*$/

/** True when `query` looks like a task/item key prefix (e.g. `T-`, `T-4`, `T-412`). */
export function isKeyLikeQuery(query: string): boolean {
  return KEY_LIKE_QUERY_RE.test(query.trim())
}

const CLOSED_TASK_STATES = new Set(['done', 'cancelled'])
const CLOSED_ITEM_STATUSES = new Set(['done'])

function scoreMention(entry: TaskMentionEntry, q: string): number {
  const k = entry.key.toLowerCase()
  const t = entry.title.toLowerCase()
  const p = (entry.project ?? '').toLowerCase()
  if (k === q) return 1000
  if (k.startsWith(q)) return 800 - Math.min(k.length - q.length, 50)
  if (k.includes(q)) return 600
  if (t.startsWith(q)) return 450
  const idx = t.indexOf(q)
  if (idx >= 0) {
    const prev = idx > 0 ? t[idx - 1] : ' '
    const wordStart = prev === ' ' || prev === '-' || prev === '_' || prev === '/' || prev === ':'
    return wordStart ? 400 : 250
  }
  if (p && p.includes(q)) return 100
  return -1
}

/**
 * Filter and rank tasks and items for the composer `@`-mention popover.
 * Ranked by exact key match → key prefix → key substring → title word match → title substring → project,
 * with open items/tasks preferred over closed ones and newer updates first.
 */
export function rankTaskMentions(
  tasks: readonly Pick<Task, 'id' | 'key' | 'title' | 'project' | 'state' | 'updated_ms'>[],
  items: readonly Pick<Item, 'id' | 'key' | 'name' | 'project' | 'status' | 'created_ms' | 'closed_ms' | 'is_upkeep'>[],
  query: string,
  limit = 8,
): TaskMentionEntry[] {
  const entries: TaskMentionEntry[] = []
  for (const t of tasks) {
    if (!t.key) continue
    entries.push({
      kind: 'task',
      id: t.id,
      key: t.key,
      title: t.title,
      project: t.project ?? null,
      status: t.state,
      updatedMs: Number(t.updated_ms ?? 0),
      open: !CLOSED_TASK_STATES.has(t.state),
    })
  }
  for (const it of items) {
    if (!it.key) continue
    entries.push({
      kind: 'item',
      id: it.id,
      key: it.key,
      title: it.name,
      project: it.project ?? null,
      status: it.status,
      updatedMs: Number(it.closed_ms ?? it.created_ms ?? 0),
      open: !CLOSED_ITEM_STATUSES.has(it.status),
    })
  }
  const q = query.trim().toLowerCase()
  if (q === '') {
    return entries
      .sort((a, b) => Number(b.open) - Number(a.open) || b.updatedMs - a.updatedMs || a.key.localeCompare(b.key))
      .slice(0, limit)
  }
  const scored: { entry: TaskMentionEntry; score: number }[] = []
  for (const entry of entries) {
    const score = scoreMention(entry, q)
    if (score >= 0) scored.push({ entry, score })
  }
  scored.sort(
    (a, b) =>
      b.score - a.score ||
      Number(b.entry.open) - Number(a.entry.open) ||
      b.entry.updatedMs - a.entry.updatedMs ||
      a.entry.key.localeCompare(b.entry.key),
  )
  return scored.slice(0, limit).map((s) => s.entry)
}

/**
 * Replace the `@word` starting at `start` with `insertion` (e.g. `T-412`), ensuring one trailing
 * space after the key unless already followed by whitespace, and return the next text and caret.
 */
export function replaceAtWithText(
  text: string,
  start: number,
  word: string,
  insertion: string,
): { text: string; caret: number } {
  const end = start + 1 + word.length
  const before = text.slice(0, start)
  const after = text.slice(end)
  const hasTrailingSpace = after.startsWith(' ')
  const mid = hasTrailingSpace ? insertion : `${insertion} `
  const nextText = `${before}${mid}${after}`
  const caret = before.length + insertion.length + 1
  return { text: nextText, caret }
}

const EMPTY_RESOLVED: Readonly<Record<string, ResolvedKey>> = {}
const IDLE_QUERY_CLIENT = new QueryClient()

function useOptionalApi() {
  try {
    return useApi()
  } catch {
    return null
  }
}

/**
 * Resolve any candidate task/item keys found in `text` via `resolve_task_keys`.
 * Returns an empty map while loading, when disconnected / outside a QueryClientProvider,
 * when there are no candidates, or when the engine lacks `resolve_task_keys` — so unknown
 * keys are never linkified.
 */
export function useResolvedTaskKeys(text: string): Readonly<Record<string, ResolvedKey>> {
  const candidates = useMemo(() => extractCandidateTaskKeys(text), [text])
  const supported = useQuerySupport(['resolve_task_keys'])
  const api = useOptionalApi()
  const qc = useContext(QueryClientContext)
  const keyStr = candidates.join(',')
  const canCall = Boolean(qc) && supported && candidates.length > 0 && typeof api?.resolve_task_keys === 'function'
  const q = useQuery(
    {
      enabled: canCall,
      queryKey: ['tasks', 'resolve-keys', keyStr],
      queryFn: () => api!.resolve_task_keys(candidates),
      staleTime: 60_000,
    },
    qc ?? IDLE_QUERY_CLIENT,
  )
  return canCall ? (q.data ?? EMPTY_RESOLVED) : EMPTY_RESOLVED
}
