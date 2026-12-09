// Device-side read of the relay's last update/startup stage for an engine (STAGE CONTRACT v2).
// Signs `theuth/stage-read/v1\n{stage_id}\n{at}` with the device's ML-DSA-65 key and POSTs to
// `https|http://<relayHost>/stage/v1/<stage_id>/read`.

import type { Engine } from './engines'
import { type Identity, b64url, getIdentity, isValidMldsaPub, mldsaSign, unb64url } from './keys'

export type StageName = 'downloading' | 'installing' | 'restarting' | 'starting' | 'ready' | 'failed'

export type StageRec = {
  stage: StageName
  version: string
  target_version: string | null
  error: string | null
  at_ms: number
}

export type NodeStage =
  | { state: 'unknown' }
  | { state: 'known'; stage_id: string; last: StageRec; history: StageRec[]; updated_ms: number }

export class StageReadNetworkError extends Error {
  readonly retryable: true = true

  constructor(message: string, options?: ErrorOptions) {
    super(message, options)
    this.name = 'StageReadNetworkError'
  }
}

const STAGE_READ_TAG = 'theuth/stage-read/v1\n'
const REQUEST_TIMEOUT_MS = 5_000
const utf8 = new TextEncoder()

const VALID_STAGES: ReadonlySet<string> = new Set<StageName>([
  'downloading',
  'installing',
  'restarting',
  'starting',
  'ready',
  'failed',
])

const UNKNOWN: NodeStage = { state: 'unknown' }

function copyBytes(src: Uint8Array): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(src.byteLength)
  out.set(src)
  return out
}

/** `base64url_nopad(sha256(engine_mldsa_pub_bytes))` (43 chars). */
export async function stageIdForPub(pub: Uint8Array | string): Promise<string> {
  const raw = typeof pub === 'string' ? unb64url(pub) : copyBytes(pub)
  if (!raw || !isValidMldsaPub(raw)) {
    throw new Error('stage-read: invalid ML-DSA-65 public key')
  }
  const digest = new Uint8Array(await globalThis.crypto.subtle.digest('SHA-256', raw))
  return b64url(digest)
}

function parseStageRec(raw: unknown): StageRec | null {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return null
  const o = raw as Record<string, unknown>
  if (typeof o.stage !== 'string' || !VALID_STAGES.has(o.stage)) return null
  if (typeof o.version !== 'string' || o.version.length === 0) return null
  if (o.target_version !== null && typeof o.target_version !== 'string') return null
  if (o.error !== null && typeof o.error !== 'string') return null
  if (typeof o.at_ms !== 'number' || !Number.isFinite(o.at_ms) || o.at_ms < 0) return null
  return {
    stage: o.stage as StageName,
    version: o.version,
    target_version: o.target_version,
    error: o.error,
    at_ms: o.at_ms,
  }
}

function parseKnownStage(raw: unknown): NodeStage {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return UNKNOWN
  const o = raw as Record<string, unknown>
  if (typeof o.stage_id !== 'string' || o.stage_id.length === 0) return UNKNOWN
  if (typeof o.updated_ms !== 'number' || !Number.isFinite(o.updated_ms) || o.updated_ms < 0) return UNKNOWN
  const last = parseStageRec(o.last)
  if (!last) return UNKNOWN
  if (!Array.isArray(o.history)) return UNKNOWN
  const history: StageRec[] = []
  for (const item of o.history) {
    const rec = parseStageRec(item)
    if (!rec) return UNKNOWN
    history.push(rec)
  }
  return {
    state: 'known',
    stage_id: o.stage_id,
    last,
    history,
    updated_ms: o.updated_ms,
  }
}

export async function readNodeStage(
  engine: Pick<Engine, 'id' | 'relayHost' | 'secure' | 'mldsaPub'> & { kind?: Engine['kind'] },
  deps?: {
    fetch?: typeof fetch
    now?: () => number
    identity?: () => Promise<Identity | null>
    deterministic?: boolean
  },
): Promise<NodeStage> {
  const relayHost = engine.relayHost.trim()
  if (!engine.mldsaPub || !relayHost) return UNKNOWN

  let stageId: string
  try {
    stageId = await stageIdForPub(engine.mldsaPub)
  } catch {
    return UNKNOWN
  }

  let identity: Identity | null
  try {
    identity = deps?.identity
      ? await deps.identity()
      : await getIdentity(engine.kind === 'mesh' ? engine.id : undefined)
  } catch {
    return UNKNOWN
  }
  if (!identity) return UNKNOWN

  let reqBody: string
  try {
    const nowMs = (deps?.now ?? Date.now)()
    const at = Number.isFinite(nowMs) && nowMs >= 0 ? Math.floor(nowMs / 1000) : 0
    const signingMsg = utf8.encode(`${STAGE_READ_TAG}${stageId}\n${at}`)
    const sig = mldsaSign(
      signingMsg,
      identity.mldsaSecret,
      deps?.deterministic ? { deterministic: true } : undefined,
    )
    reqBody = JSON.stringify({
      device_pubkey: b64url(identity.mldsaPub),
      at,
      sig: b64url(sig),
    })
  } catch {
    return UNKNOWN
  }

  const fetchFn = deps?.fetch ?? globalThis.fetch
  const url = `${engine.secure ? 'https' : 'http'}://${relayHost}/stage/v1/${stageId}/read`
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS)

  let res: Response
  try {
    res = await fetchFn(url, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: reqBody,
      signal: controller.signal,
    })
  } catch (err) {
    clearTimeout(timer)
    throw new StageReadNetworkError(
      controller.signal.aborted
        ? 'stage read timed out'
        : err instanceof Error
          ? err.message
          : 'stage read network error',
      { cause: err },
    )
  }

  try {
    if (res.status === 404 || res.status === 403) return UNKNOWN
    if (res.status === 429 || res.status >= 500) {
      throw new StageReadNetworkError(`stage read failed with HTTP ${res.status}`)
    }
    if (res.status !== 200) return UNKNOWN

    let json: unknown
    try {
      json = await res.json()
    } catch (err) {
      if (controller.signal.aborted) {
        throw new StageReadNetworkError('stage read timed out', { cause: err })
      }
      return UNKNOWN
    }
    return parseKnownStage(json)
  } finally {
    clearTimeout(timer)
  }
}
