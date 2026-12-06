// Pure parts of scripts/chunk-sweep.ts (chunk discovery, expected-error whitelist, grouping, report, exit codes).
// No browser, no network: unit-tested in src/lib/chunk-sweep.test.ts.

import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join, posix } from 'node:path'

/** Exit codes: 0 every chunk imported (or failed only as whitelisted), 1 chunk failures, 2 infrastructure error. */
export const EXIT_OK = 0
export const EXIT_FAILED = 1
export const EXIT_INFRA = 2

/** Per-chunk import budget. A chunk that never settles (a cycle waiting on itself) is a failure, not a hang. */
export const CHUNK_TIMEOUT_MS = 20_000

export type ChunkResult = {
  /** Path relative to dist, forward slashes: `assets/foo-HASH.js`. */
  chunk: string
  ok: boolean
  message?: string
  /** Full `Error.stack` as seen by the page, origin stripped. */
  stack?: string
}

export type SweepOutcome = {
  /** Number of chunks the sweep was supposed to import. */
  total: number
  /** Chunks found in dist; `total` is smaller when tiny leaf chunks were collapsed (see `selectRepresentatives`). */
  discovered?: number
  /** Tiny chunks in dist and how many of them were imported; set with `discovered` when collapsing was active. */
  tiny?: { total: number; kept: number }
  results: ChunkResult[]
  /** Set when the sweep could not run (no Chrome, build failed, ...). */
  infraError?: string
}

export type ErrorGroup = { key: string; message: string; frame: string; chunks: string[] }

/** Every `assets/**\/*.js` under `dist`, sorted, forward-slash relative. Walks the filesystem; no directory listing from a server. */
export function discoverChunks(dist: string): string[] {
  const found: string[] = []
  const walk = (rel: string): void => {
    let entries
    try {
      entries = readdirSync(join(dist, rel), { withFileTypes: true })
    } catch {
      return
    }
    for (const e of entries) {
      const child = posix.join(rel, e.name)
      if (e.isDirectory()) walk(child)
      else if (e.isFile() && e.name.endsWith('.js')) found.push(child)
    }
  }
  walk('assets')
  return found.sort()
}

/** Ordered static relative imports of a built chunk: `import"./x.js"`, `import{a}from"./x.js"`, `export*from"./x.js"`. */
export function staticImports(source: string): string[] {
  const out: string[] = []
  for (const m of source.matchAll(/(?:^|[;}()\s])(?:import|export)\s*(?:[^"';]*?\bfrom\s*)?"(\.\/[^"]+\.js)"/g)) out.push(m[1] as string)
  return out
}

/**
 * A chunk smaller than this has no module-level logic worth testing of its own: Lucide icon chunks and tiny
 * language/data chunks. Only these are eligible for collapsing; every chunk at or above it is always imported.
 */
export const TINY_CHUNK_BYTES = 4096

export function isTinyChunk(dist: string, chunk: string): boolean {
  return statSync(join(dist, chunk)).size < TINY_CHUNK_BYTES
}

/**
 * Chunks to import by default: every chunk of TINY_CHUNK_BYTES or more (two route chunks with the same import list can
 * still differ in what they read at module init, so one passing proves nothing about the other), plus one tiny chunk per
 * distinct ordered static-import list. A Vite build has ~3000 chunks, ~2800 of them tiny leaves (one-line Lucide icons
 * importing the same two modules); importing all of them costs minutes and adds no coverage. `--all` sweeps every chunk.
 */
export function selectRepresentatives(dist: string, chunks: string[]): string[] {
  const seenTiny = new Set<string>()
  const selected: string[] = []
  for (const chunk of chunks) {
    if (!isTinyChunk(dist, chunk)) {
      selected.push(chunk)
      continue
    }
    const key = staticImports(readFileSync(join(dist, chunk), 'utf8')).join('\n')
    if (seenTiny.has(key)) continue
    seenTiny.add(key)
    selected.push(chunk)
  }
  return selected
}

/**
 * The one error a lone chunk import is allowed to end in: the entry bundle (`index-*.js`) boots the app and throws
 * "#root missing" because the blank sweep page has no root element. The same message from any other chunk is a real failure.
 */
export function isExpectedError(chunk: string, message: string): boolean {
  return /^index-[^/]*\.js$/.test(posix.basename(chunk)) && message.includes('#root')
}

export function isFailure(r: ChunkResult): boolean {
  return !r.ok && !isExpectedError(r.chunk, r.message ?? '')
}

/** First `at ...` frame of a V8 stack (the chunk:line:col that threw); `''` when the stack has none. */
export function firstStackLine(stack: string | undefined): string {
  for (const line of (stack ?? '').split('\n')) {
    const t = line.trim()
    if (t.startsWith('at ')) return t
  }
  return ''
}

export function failures(results: ChunkResult[]): ChunkResult[] {
  return results.filter(isFailure)
}

/** Failures grouped by message + first stack frame, largest group first. */
export function groupFailures(results: ChunkResult[]): ErrorGroup[] {
  const groups = new Map<string, ErrorGroup>()
  for (const r of failures(results)) {
    const message = r.message ?? '(no message)'
    const frame = firstStackLine(r.stack)
    const key = frame ? `${message} @ ${frame}` : message
    const g = groups.get(key) ?? { key, message, frame, chunks: [] }
    g.chunks.push(r.chunk)
    groups.set(key, g)
  }
  return [...groups.values()].sort((a, b) => b.chunks.length - a.chunks.length || a.key.localeCompare(b.key))
}

export function exitCodeFor(o: SweepOutcome): number {
  if (o.infraError !== undefined || o.total === 0) return EXIT_INFRA
  // Fewer results than chunks means some were never imported: not a pass.
  if (o.results.length < o.total) return EXIT_INFRA
  return failures(o.results).length > 0 ? EXIT_FAILED : EXIT_OK
}

export function formatReport(o: SweepOutcome): string {
  if (o.infraError !== undefined) return `chunk-sweep: infrastructure error: ${o.infraError}`
  if (o.total === 0) return 'chunk-sweep: infrastructure error: no assets/**/*.js chunks found in dist'
  const lines: string[] = []
  const bad = failures(o.results)
  for (const r of bad) {
    const frame = firstStackLine(r.stack)
    lines.push(`FAIL ${r.chunk}: ${r.message ?? '(no message)'}${frame ? ` @ ${frame}` : ''}`)
  }
  const groups = groupFailures(o.results)
  if (groups.length > 0) {
    lines.push('', `${groups.length} error group${groups.length === 1 ? '' : 's'}:`)
    for (const g of groups) {
      lines.push(`  [${g.chunks.length}] ${g.key}`)
      for (const c of g.chunks) lines.push(`      ${c}`)
    }
  }
  const expected = o.results.filter((r) => !r.ok && !isFailure(r)).length
  const ok = o.results.length - bad.length
  const missing = o.total - o.results.length
  const notes = [
    expected ? `${expected} expected: index "#root missing"` : '',
    o.discovered !== undefined && o.tiny && o.tiny.kept < o.tiny.total
      ? `${o.discovered} in dist, ${o.tiny.total} tiny leaf chunks collapsed to ${o.tiny.kept}`
      : '',
    missing > 0 ? `${missing} never imported` : '',
  ].filter(Boolean)
  lines.push('', `${ok}/${o.total} chunks ok${notes.length ? ` (${notes.join('; ')})` : ''}`)
  return lines.join('\n')
}
