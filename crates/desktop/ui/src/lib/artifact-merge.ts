import type { Cursor } from '@/rpc/bindings/method.artifact.input'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'

/** Upsert `incoming` by `call_id` into a copy of `existing`. Rows already held are never dropped: a list that is only a
 * delta (or an engine that ignores `after` and returns everything) both merge correctly. */
export function mergeArtifacts(existing: Map<string, Artifact>, incoming: Artifact[]): Map<string, Artifact> {
  const next = new Map(existing)
  for (const a of incoming) next.set(a.call_id, a)
  return next
}

/** The `list_artifacts` `after` cursor: the newest held row by `(created_at, rowid)` among rows that carry a `rowid`
 * (an engine that predates the cursor leaves it off). `null` when no held row has one, which means "list everything". */
export function newestCursor(artifacts: Iterable<Artifact>): Cursor | null {
  let best: Cursor | null = null
  for (const a of artifacts) {
    if (a.rowid == null) continue
    if (!best || a.created_at > best.created_at || (a.created_at === best.created_at && a.rowid > best.rowid)) {
      best = { created_at: a.created_at, rowid: a.rowid }
    }
  }
  return best
}
