// The host's reader of a node's update stage (STAGE CONTRACT v2): `lib/node-stage` consumes an injected
// `NodeStageReader` by engine id; this is the one that asks the relay, through the device's own signed read.

import { type NodeStageReader, setNodeStageReader } from '@/lib/node-stage'
import { useEngines } from './engines'
import { readNodeStage } from './stage-read'

type ReadDeps = NonNullable<Parameters<typeof readNodeStage>[1]>

/**
 * `engineId` is the paired engine's id, or for another node of the mesh its peer id. Only a paired engine carries a relay
 * host and a pinned ML-DSA key, so any other id (or an engine paired before link-3) reads `unknown`. A relay that cannot
 * be reached rethrows `StageReadNetworkError` (retryable): the consumer keeps the last stage and tries again.
 */
export function createStageReader(deps?: ReadDeps): NodeStageReader {
  return async (engineId) => {
    const engine = useEngines.getState().engines.find((e) => e.id === engineId)
    if (!engine?.mldsaPub || !engine.relayHost) return { state: 'unknown' }
    return readNodeStage(engine, deps)
  }
}

/** The reader the app installs. */
export const stageReader: NodeStageReader = createStageReader()

/** Install the relay reader at app start; installing again sets the same reader. */
export function installStageReader(): void {
  setNodeStageReader(stageReader)
}
