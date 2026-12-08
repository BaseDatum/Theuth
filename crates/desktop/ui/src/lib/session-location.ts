// Where a session is: the engine that RUNS its turns. Every badge, header and placeholder that names a machine for a
// session derives it here, never from `row.owner` / `row.here` alone — those say which engine holds the RECORD.
//
// The two differ for a helper spawned on a node (`spawn_subagent{agent: "<node>"}`): the caller's engine keeps a proxy
// row (`here`, `owner` = the caller) whose `remote_engine` is the node that runs it. The record's engine may go in a
// tooltip (`SessionLocation.home`); it is never the label.

import { useMemo } from 'react'
import { useMesh } from '@/components/tasks/queries'
import { engineLabel } from '@/lib/owner'
import { type MeshNames, type PlacedRow, placement } from '@/lib/remote-model'

export type SessionLocation = {
  /** The engine whose turns these are: its mesh id; `null` = this engine (or a lone one that never joined a mesh). */
  engine: string | null
  /** The engine holding the record when that is another engine than `engine` (a node child's proxy lives on the caller). */
  home: string | null
  /** The record is homed on another engine than this one (`row.here === false`): its settings route through that owner. */
  owned: boolean
  /** A helper spawned on a node: `agent` is the node's name, not a harness. */
  node: boolean
}

/**
 * Pure. `remote_engine` (a node child's proxy row) wins; on an engine that does not send it, a bare `agent` naming a
 * roster machine is the node (`placement`); else a record homed elsewhere runs at its owner; else here. An engine that
 * is this one's own id reads as here.
 */
export function sessionLocation(row: PlacedRow, agent: string | null | undefined, mesh: MeshNames): SessionLocation {
  const where = placement(row, agent, mesh)
  const named = row?.remote_engine || (where.node ? where.engine : null) || (row && !row.here ? row.owner : null) || null
  const engine = named && named !== mesh?.self_id ? named : null
  const home = engine && row?.owner && row.owner !== engine ? row.owner : null
  return { engine, home, owned: !!row && !row.here, node: where.node }
}

/** `sessionLocation` against the live mesh roster. */
export function useSessionLocation(row: PlacedRow, agent: string | null | undefined): SessionLocation {
  const { data } = useMesh()
  const { here, owner, remote_engine } = row ?? { here: true, owner: '' }
  const absent = row === undefined
  return useMemo(() => sessionLocation(absent ? undefined : { here, owner, remote_engine }, agent, data), [absent, here, owner, remote_engine, agent, data])
}

/** The machine's name for `location`, every roster machine included (this engine's own name for `engine === null`). */
export function locationName(location: Pick<SessionLocation, 'engine'>, mesh: MeshNames): string | undefined {
  if (location.engine === null) return mesh?.self_name || undefined
  return engineLabel(location.engine, [{ id: mesh?.self_id ?? '', name: mesh?.self_name ?? '' }, ...(mesh?.peers ?? [])])
}

/**
 * A sidebar row's machine badge text: `locationName` once the mesh has two or more machines (a peer besides this
 * engine); `undefined` on a lone engine, or for an engine the roster does not know (or names not).
 */
export function rowMachineName(location: Pick<SessionLocation, 'engine'>, mesh: MeshNames): string | undefined {
  const peers = mesh?.peers ?? []
  if (!peers.some((p) => p.id !== mesh?.self_id)) return undefined
  return (location.engine === null ? mesh?.self_name : peers.find((p) => p.id === location.engine)?.name) || undefined
}
