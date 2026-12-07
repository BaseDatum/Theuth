// A session that runs on another machine names the machine, never the machine as a model.
//
// Two shapes reach the model picker:
// - a chat homed on another engine (`row.here === false`): `row.owner` is that engine's id;
// - a helper spawned on a node (`spawn_subagent{agent: "<node>"}`): a proxy row on this engine whose `agent` (and
//   `model`) columns hold the node's name — the convention for an external harness — with `remote_engine` set. That is
//   no harness: nothing there is a model, and the node's real model is the row's `harness_model`.
// A stored model equal to a machine name is therefore never shown as one, whichever shape holds it.

import { engineLabel } from '@/lib/owner'

type Peer = { id: string; name: string }
/** The slice of `mesh_status` this needs. */
export type MeshNames = { self_id?: string; self_name?: string; peers?: readonly Peer[] } | undefined
/** The slice of a `list_sessions` row this needs; `remote_engine` is the node child's machine (newer engines). */
export type PlacedRow = { here: boolean; owner: string; remote_engine?: string | null } | undefined

const norm = (s: string): string => s.trim().toLowerCase()

/** The roster's names: this engine's, then every peer's. */
export function machineNames(mesh: MeshNames): string[] {
  return [mesh?.self_name, ...(mesh?.peers ?? []).map((p) => p.name)].filter((n): n is string => !!n?.trim())
}

/** `value` is one of `names` (case and padding aside). */
export const isMachineName = (value: string | null | undefined, names: readonly string[]): boolean => !!value && names.some((n) => norm(n) === norm(value))

/** `value` as a model: `undefined` when blank or a machine's name. */
export function realModel(value: string | null | undefined, names: readonly string[]): string | undefined {
  const v = value?.trim()
  return v && !isMachineName(v, names) ? v : undefined
}

export type Placement = {
  /** Where the session runs when not here: the machine's mesh name (the row owner's label, or the node's name). */
  machine: string | null
  /** A helper spawned on a node: `agent` is the node's name, not a harness. */
  node: boolean
  /** The engine id whose catalog this session's models come from; `null` for a session on this engine. */
  engine: string | null
  /** Every name that must never read as a model for this session. */
  names: string[]
}

/**
 * Pure: where a session runs. A bare `agent` (no `harness@` prefix) is a node when the row carries `remote_engine`, or —
 * on an engine that does not send it — when the roster has a machine of that name. `omp@P50` is a harness on a node:
 * a harness, with its own model list.
 */
export function placement(row: PlacedRow, agent: string | null | undefined, mesh: MeshNames): Placement {
  const peers = mesh?.peers ?? []
  const names = machineNames(mesh)
  const bare = agent?.trim() && !agent.includes('@') ? agent.trim() : null
  const peer = bare ? peers.find((p) => norm(p.name) === norm(bare)) : undefined
  const remote = row?.remote_engine || undefined
  if (bare && (remote || peer)) {
    const machine = peer?.name ?? bare
    return { machine, node: true, engine: remote ?? peer?.id ?? null, names: [...names, machine] }
  }
  if (row && !row.here) {
    const machine = engineLabel(row.owner, peers)
    return { machine, node: false, engine: row.owner || null, names: [...names, machine] }
  }
  return { machine: null, node: false, engine: null, names }
}

/**
 * The machine a session runs on when that is not this engine, for the chat header's `on HOST` badge: the owner of a chat
 * homed elsewhere (`owned`), or the node a helper was spawned on (`placement`'s node). `undefined` for a local session.
 */
export function runsOn(row: PlacedRow, agent: string | null | undefined, mesh: MeshNames): { engine: string; owned: boolean } | undefined {
  if (row && !row.here) return { engine: row.owner, owned: true }
  const where = placement(row, agent, mesh)
  return where.node && where.engine ? { engine: where.engine, owned: false } : undefined
}
