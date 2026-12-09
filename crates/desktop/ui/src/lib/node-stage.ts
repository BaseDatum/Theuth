// The stage of a node's update as the node itself reports it through the relay (STAGE CONTRACT v2). A remote node
// pushes no `update.progress` to this device, so while it restarts (and its socket is down) the stage record is the
// only live signal. The host function that reads it is typed here and injected: until the backend wires it the
// default reader answers `unknown`, and every consumer treats `unknown` as "no stage feed" (it falls back to
// `node_update_status` and the time window).

export type StageId = 'downloading' | 'installing' | 'restarting' | 'starting' | 'ready' | 'failed'

export type StageRec = {
  stage: StageId
  /** The version running when the record was written. */
  version: string
  /** The version being installed, when known. */
  target_version: string | null
  error: string | null
  at_ms: number
}

export type NodeStage = { state: 'unknown' } | { state: 'known'; stage_id: string; last: StageRec; history: StageRec[]; updated_ms: number }

/** `engine`: the paired engine's id (as `useEngines` lists it). 404, 403 and no key all answer `unknown`. */
export type NodeStageReader = (engine: string) => Promise<NodeStage>

export const UNKNOWN_STAGE: NodeStage = { state: 'unknown' }

const unknownReader: NodeStageReader = async () => UNKNOWN_STAGE

let reader: NodeStageReader = unknownReader

/** Install the host's reader (or, with `null`, the `unknown` default again). Tests inject a fake. */
export function setNodeStageReader(next: NodeStageReader | null): void {
  reader = next ?? unknownReader
}

/** One read; a reader that throws reads as `unknown`, never an error. */
export async function readNodeStage(engine: string): Promise<NodeStage> {
  try {
    return await reader(engine)
  } catch {
    return UNKNOWN_STAGE
  }
}

export const STAGE_LABEL: Record<StageId, string> = {
  downloading: 'Downloading',
  installing: 'Installing',
  restarting: 'Restarting',
  starting: 'Starting',
  ready: 'Ready',
  failed: 'Failed',
}
