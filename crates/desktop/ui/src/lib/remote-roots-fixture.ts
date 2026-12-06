import type { SessionSummary } from '@/rpc/bindings/method.agent.output'

/** `list_sessions` rows as the UI sees them: two engines' rows replicated into one list (test fixture). */
export const NOW = Date.parse('2026-12-04T17:30:00Z')
const iso = (minAgo: number) => new Date(NOW - minAgo * 60_000).toISOString()

export function summary(over: Partial<SessionSummary> & { id: string }): SessionSummary {
  return {
    agent: null,
    archived: false,
    created_at: iso(60),
    cwd: null,
    desk: null,
    effort: null,
    epoch: 1,
    here: true,
    kind: 'chat',
    memory: 'epochs',
    model: 'm',
    name: null,
    notebook: null,
    owner: 'engine-a',
    parent: null,
    pinned: false,
    project: null,
    retention: 'durable',
    running: false,
    tags: [],
    title: over.id,
    updated_at: iso(30),
    ...over,
  } as SessionSummary
}

/**
 * Engine A holds the parent `parent`, the proxy `proxy` (child of `parent`, `remote_session` = `remote`) and a native child
 * `local-child`. Engine B's remote root `remote` (parent null, `remote_parent` = `parent`) carries its own child `grand`.
 * `lonely-proxy` points at a root that is not listed; `orphan` is a remote root whose proxy is not listed.
 */
export const MESH: SessionSummary[] = [
  summary({ id: 'parent', title: 'Release 2.5', updated_at: iso(10) }),
  summary({ id: 'plain', title: 'Plain chat', updated_at: iso(20) }),
  summary({ id: 'local-child', title: 'native helper', parent: 'parent', name: 'native helper' }),
  summary({ id: 'proxy', title: 'remote worker', name: 'remote worker', parent: 'parent', remote_engine: 'engine-b', remote_session: 'remote', updated_at: iso(2) }),
  summary({ id: 'remote', title: 'remote worker', name: 'remote worker', owner: 'engine-b', here: false, remote_parent: 'parent', remote_parent_engine: 'engine-a', updated_at: iso(1), running: true }),
  summary({ id: 'grand', title: 'its helper', name: 'its helper', owner: 'engine-b', here: false, parent: 'remote', updated_at: iso(1) }),
  summary({ id: 'lonely-proxy', title: 'unopened worker', name: 'unopened worker', parent: 'parent', remote_engine: 'engine-c', remote_session: 'not-listed' }),
  summary({ id: 'orphan', title: 'Orphan remote root', owner: 'engine-d', here: false, remote_parent: 'gone-parent', updated_at: iso(40) }),
]
