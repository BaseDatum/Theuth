/**
 * Temporary wire client shim for `artifact_bytes` and P1 kind mirrors (design 236 contract §6, §10).
 * Pure TypeScript with zero Three.js dependency so `ArtifactCard.tsx` and `Viewer.tsx` can import
 * kind routing and preview sidecar helpers without pulling the lazy 3D chunk.
 */

import { decode } from '@/lib/base64'
import { extOf } from '@/lib/files'
import type { Api } from '@/rpc/bindings/client'
import type { Artifact, Kind } from '@/rpc/bindings/method.artifact.output'
import { type RpcClient, isTransportError } from '@/rpc/client'
import { UnsupportedCapability } from '@/rpc/discovery'

// 236-MIRROR(P1): until wire bindings regenerate with Kind::Model and Kind::Scene
export type ExtendedKind = Kind | 'model' | 'scene'

// 236-TEMP(wire): hand-written result type until `just ts-desktop-from-fixtures` regenerates client bindings
export interface ArtifactBytesResult {
  bytes: string
  mime: string
}

export type ModelFormat = 'glb' | 'gltf' | 'stl' | '3mf'

const MODEL_MIME_TO_FORMAT: Record<string, ModelFormat> = {
  'model/gltf-binary': 'glb',
  'model/gltf+json': 'gltf',
  'model/stl': 'stl',
  'application/sla': 'stl',
  'application/vnd.ms-package.3dmanufacturing-3dmodel+xml': '3mf',
}

const MODEL_EXT_TO_MIME: Record<ModelFormat, string> = {
  glb: 'model/gltf-binary',
  gltf: 'model/gltf+json',
  stl: 'model/stl',
  '3mf': 'application/vnd.ms-package.3dmanufacturing-3dmodel+xml',
}

/** True when an artifact's wire kind is `"model"` (works before and after P1 bindings land). */
export function isModelKind(kind: string): kind is 'model' {
  return kind === 'model'
}

/** True when an artifact's wire kind is `"scene"` (works before and after P1 bindings land). */
export function isSceneKind(kind: string): kind is 'scene' {
  return kind === 'scene'
}

/** Pure artifact viewer routing classifier for 3D kinds. */
export function classifyArtifactRoute(kind: string): 'model' | 'scene' | 'other' {
  if (kind === 'model') return 'model'
  if (kind === 'scene') return 'scene'
  return 'other'
}

/** Determine the 3D model loader format from file path extension and/or MIME type. */
export function modelFormatFromPath(path: string, mime?: string): ModelFormat | null {
  const ext = extOf(path)
  if (ext === 'glb' || ext === 'gltf' || ext === 'stl' || ext === '3mf') return ext
  if (mime) {
    const clean = mime.split(';')[0]?.trim().toLowerCase() ?? ''
    if (clean in MODEL_MIME_TO_FORMAT) return MODEL_MIME_TO_FORMAT[clean] ?? null
  }
  return null
}

/**
 * Derive the preview PNG sidecar path from a model artifact path (contract §6):
 * `<stem>.glb` -> `<stem>.preview.png`. Returns `null` if `path` has no recognizable stem.
 */
export function modelPreviewSidecar(path: string | null | undefined): string | null {
  if (!path) return null
  if (path.endsWith('.preview.png')) return path
  const slash = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'))
  const dot = path.lastIndexOf('.')
  if (dot <= slash + 1) return null
  return `${path.slice(0, dot)}.preview.png`
}

/** True if `ref` looks like an engine filesystem/relative path rather than an artifact id or call_id. */
export function looksLikePath(ref: string): boolean {
  if (ref.includes('/') || ref.includes('\\')) return true
  return modelFormatFromPath(ref) !== null
}

export interface DecodedArtifactBytes {
  buffer: ArrayBuffer
  bytes: Uint8Array<ArrayBuffer>
  mime: string
}

/**
 * 236-TEMP(wire): invoke the `artifact_bytes` RPC (contract §10) over `RpcClient` and decode
 * the base64 response into an `ArrayBuffer`. Falls back to `api.get_attachment` only when
 * talking to an older engine that does not yet advertise `artifact_bytes`.
 */
export async function fetchArtifactBytes(
  client: Pick<RpcClient, 'call' | 'onState'> | null,
  api: Pick<Api, 'get_attachment'>,
  path: string,
  session?: string,
): Promise<DecodedArtifactBytes> {
  const invoke = async (): Promise<ArtifactBytesResult> => {
    if (client) {
      try {
        const params = session ? [path, session] : [path]
        return await client.call<ArtifactBytesResult>('artifact_bytes', params)
      } catch (e) {
        if (!(e instanceof UnsupportedCapability)) throw e
      }
    }
    const b64 = session ? await api.get_attachment(path, session) : await api.get_attachment(path)
    const fmt = modelFormatFromPath(path)
    return { bytes: b64, mime: fmt ? MODEL_EXT_TO_MIME[fmt] : 'application/octet-stream' }
  }

  let res: ArtifactBytesResult
  try {
    res = await invoke()
  } catch (e) {
    // Mirror `readTextOnline`: retry once when a waking socket drops into `reconnecting`.
    if (!client || !isTransportError(e)) throw e
    const { promise, resolve } = Promise.withResolvers<void>()
    let off: (() => void) | undefined
    let open = false
    off = client.onState((s) => {
      if (s !== 'open') return
      open = true
      off?.()
      resolve()
    })
    if (open) off()
    await promise
    res = await invoke()
  }

  const bytes = decode(res.bytes)
  return { buffer: bytes.buffer, bytes, mime: res.mime }
}

export interface ResolvedModelRef {
  path: string
  preview: string | null
  name: string
  mime?: string
  session?: string
}

/**
 * Resolve either a direct blob path or an artifact `call_id` / `id` into `{ path, preview, name }`.
 */
export async function resolveModelRef(
  api: Pick<Api, 'get_artifact' | 'list_artifacts'>,
  artifactRef: string,
  opts?: { preview?: string | null; session?: string; name?: string },
): Promise<ResolvedModelRef> {
  if (looksLikePath(artifactRef)) {
    const slash = Math.max(artifactRef.lastIndexOf('/'), artifactRef.lastIndexOf('\\'))
    const base = slash >= 0 ? artifactRef.slice(slash + 1) : artifactRef
    return {
      path: artifactRef,
      preview: opts?.preview ?? modelPreviewSidecar(artifactRef),
      name: opts?.name ?? base,
      session: opts?.session,
    }
  }

  let record: Artifact | undefined
  try {
    record = await api.get_artifact(artifactRef, opts?.session)
  } catch {
    const all = await api.list_artifacts(opts?.session ?? null, null).catch(() => [] as Artifact[])
    record = all.find((a) => a.id === artifactRef || a.call_id === artifactRef)
  }
  if (!record) {
    throw new Error(`Model artifact not found: ${artifactRef}`)
  }
  return {
    path: record.path,
    preview: opts?.preview ?? record.preview ?? modelPreviewSidecar(record.path),
    name: opts?.name ?? record.name,
    mime: record.mime,
    session: opts?.session ?? record.session,
  }
}
