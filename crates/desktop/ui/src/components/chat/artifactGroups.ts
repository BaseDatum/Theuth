import { recencyBucket } from '@/lib/recency'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'

/** One `name` of the session: its newest version and how many versions there are. */
export type ArtifactRow = { name: string; head: Artifact; versions: number }
export type ArtifactDay = { label: string; rows: ArtifactRow[] }
export type ArtifactGroups = {
  /** The newest artifact of the session, whatever the filter: the card's one-tap row. */
  newest: Artifact | null
  /** Names newest first (by their newest version), under their day's header; days with no name are left out. */
  days: ArtifactDay[]
  /** Distinct names and files in the whole list, whatever the filter: the card's header counts. */
  names: number
  total: number
}

/**
 * A session's artifacts as the Artifacts card shows them: one lineage per `name` (versions are the artifacts sharing a
 * name — the rule of `headOf`, the viewer's version picker), the head being the highest `version`; rows newest first
 * under their local recency day (`recencyBucket`, as the notes list). `filter` keeps the names whose newest version's
 * name or title contains it, case-insensitively. `created_at` is Unix seconds; `now` milliseconds.
 */
export function groupArtifacts(artifacts: readonly Artifact[], now: number, filter = ''): ArtifactGroups {
  const lineages = new Map<string, ArtifactRow>()
  let newest: Artifact | null = null
  for (const a of artifacts) {
    if (!newest || a.created_at > newest.created_at) newest = a
    const row = lineages.get(a.name)
    if (!row) {
      lineages.set(a.name, { name: a.name, head: a, versions: 1 })
      continue
    }
    row.versions++
    if (a.version > row.head.version || (a.version === row.head.version && a.created_at > row.head.created_at)) row.head = a
  }
  const q = filter.trim().toLowerCase()
  const rows = [...lineages.values()].filter((r) => !q || r.name.toLowerCase().includes(q) || r.head.title.toLowerCase().includes(q))
  // A paged store may hold only a lineage's newest versions: its head's number is then the truer count.
  for (const r of rows) r.versions = Math.max(r.versions, r.head.version)
  rows.sort((x, y) => y.head.created_at - x.head.created_at)
  const days: ArtifactDay[] = []
  for (const row of rows) {
    const label = recencyBucket(row.head.created_at * 1000, now)
    const last = days.at(-1)
    if (last?.label === label) last.rows.push(row)
    else days.push({ label, rows: [row] })
  }
  return { newest, days, names: lineages.size, total: artifacts.length }
}

/** `1,301 names · 2,000 files`: the Artifacts card's header and its dash's label. */
export const artifactCounts = (names: number, total: number): string => `${names.toLocaleString()} ${names === 1 ? 'name' : 'names'} · ${total.toLocaleString()} ${total === 1 ? 'file' : 'files'}`
