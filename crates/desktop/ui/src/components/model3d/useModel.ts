/**
 * Load and parse GLB / glTF / STL / 3MF model artifacts via `artifact_bytes` RPC (design 236 §6.2–§6.3).
 * Raw byte payloads are cached in a small bounded LRU (never holding GPU buffers across unmounts);
 * every parsed Three.js scene graph is disposed completely on unmount or model switch.
 */

import { useEffect, useState } from 'react'
import * as THREE from 'three'
import { useApi } from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { type Bounds3, UNIT_BOUNDS } from './camera'
import { disposeObject3D } from './dispose'
import type { FallbackReason } from './fallback'
import {
  type ModelFormat,
  fetchArtifactBytes,
  modelFormatFromPath,
  resolveModelRef,
} from './rpc'

export interface ModelStats {
  parts: number
  triangles: number
}

export interface LoadedModel {
  object: THREE.Group
  bounds: Bounds3
  stats: ModelStats
  format: ModelFormat
  name: string
  path: string
  preview: string | null
}

export interface ModelLoadError {
  reason: Exclude<FallbackReason, 'no-webgl2' | 'context-lost'>
  message: string
}

export interface UseModelResult {
  model: LoadedModel | null
  loading: boolean
  error: ModelLoadError | null
  previewPath: string | null
  resolvedName: string | null
}

// Bounded byte-only LRU cache (8 models / 128 MiB max) so re-opening avoids another RPC hop
// without keeping GPU buffers alive after unmount.
const BYTE_CACHE_MAX_ITEMS = 8
const BYTE_CACHE_MAX_BYTES = 128 * 1024 * 1024
interface CachedBytes {
  buffer: ArrayBuffer
  mime: string
  bytes: number
}
const byteCache = new Map<string, CachedBytes>()
let cachedTotalBytes = 0

function getCachedBytes(key: string): CachedBytes | undefined {
  const hit = byteCache.get(key)
  if (!hit) return undefined
  byteCache.delete(key)
  byteCache.set(key, hit)
  return hit
}

function putCachedBytes(key: string, entry: CachedBytes): void {
  if (entry.bytes > BYTE_CACHE_MAX_BYTES) return
  const existing = byteCache.get(key)
  if (existing) {
    cachedTotalBytes -= existing.bytes
    byteCache.delete(key)
  }
  byteCache.set(key, entry)
  cachedTotalBytes += entry.bytes
  while (byteCache.size > BYTE_CACHE_MAX_ITEMS || cachedTotalBytes > BYTE_CACHE_MAX_BYTES) {
    const oldest = byteCache.keys().next().value
    if (oldest === undefined) break
    const removed = byteCache.get(oldest)
    if (removed) cachedTotalBytes -= removed.bytes
    byteCache.delete(oldest)
  }
}

/** Clear the raw model byte cache (useful for tests or private-session teardown). */
export function clearModelByteCache(): void {
  byteCache.clear()
  cachedTotalBytes = 0
}

const GLB_MAGIC = 0x46546c67 // "glTF" little-endian
const GLB_JSON_CHUNK = 0x4e4f534a // "JSON" little-endian

/**
 * Inspect a GLB/glTF payload's JSON descriptor for external `buffers[].uri` or `images[].uri`
 * references (anything other than an inline `data:` URI). Per design §6.3, external references
 * cannot be resolved under the CSP and must be refused clearly ("self-contained GLB only").
 */
export function findExternalGltfRefs(buffer: ArrayBuffer, format: 'glb' | 'gltf'): string[] {
  let jsonText: string | null = null
  if (format === 'gltf') {
    jsonText = new TextDecoder().decode(new Uint8Array(buffer))
  } else {
    if (buffer.byteLength < 20) return []
    const view = new DataView(buffer)
    if (view.getUint32(0, true) !== GLB_MAGIC) return []
    const chunkLen = view.getUint32(12, true)
    const chunkType = view.getUint32(16, true)
    if (chunkType !== GLB_JSON_CHUNK || 20 + chunkLen > buffer.byteLength) return []
    jsonText = new TextDecoder().decode(new Uint8Array(buffer, 20, chunkLen))
  }
  try {
    const doc = JSON.parse(jsonText) as {
      buffers?: Array<{ uri?: unknown }>
      images?: Array<{ uri?: unknown }>
    }
    const refs: string[] = []
    for (const item of [...(doc.buffers ?? []), ...(doc.images ?? [])]) {
      if (typeof item?.uri === 'string' && item.uri.length > 0 && !item.uri.startsWith('data:')) {
        refs.push(item.uri)
      }
    }
    return refs
  } catch {
    return []
  }
}

function measureObject(root: THREE.Object3D): { bounds: Bounds3; stats: ModelStats } {
  root.updateMatrixWorld(true)
  const box = new THREE.Box3().setFromObject(root)
  const bounds: Bounds3 = box.isEmpty()
    ? UNIT_BOUNDS
    : {
        min: [box.min.x, box.min.y, box.min.z],
        max: [box.max.x, box.max.y, box.max.z],
      }

  let parts = 0
  let triangles = 0
  root.traverse((obj) => {
    const mesh = obj as THREE.Mesh
    if (!mesh.isMesh || !mesh.geometry) return
    parts += 1
    const geom = mesh.geometry
    if (geom.index) {
      triangles += Math.floor(geom.index.count / 3)
    } else {
      const pos = geom.getAttribute('position')
      if (pos) triangles += Math.floor(pos.count / 3)
    }
  })

  return { bounds, stats: { parts, triangles } }
}

/** Parse raw GLB / glTF / STL / 3MF bytes into a fresh Three.js `Group` using lazily-imported loaders. */
export async function parseModelBuffer(
  buffer: ArrayBuffer,
  format: ModelFormat,
  defaultMeshColor: string,
): Promise<{ object: THREE.Group; bounds: Bounds3; stats: ModelStats }> {
  if (format === 'glb' || format === 'gltf') {
    const external = findExternalGltfRefs(buffer, format)
    if (external.length > 0) {
      throw Object.assign(
        new Error('Self-contained GLB only: external buffers or textures cannot be loaded.'),
        { fallbackReason: 'external-refs' as const },
      )
    }
    const { GLTFLoader } = await import('three/examples/jsm/loaders/GLTFLoader.js')
    const loader = new GLTFLoader()
    const parsed = await new Promise<THREE.Group>((resolve, reject) => {
      loader.parse(
        format === 'gltf' ? new TextDecoder().decode(new Uint8Array(buffer)) : buffer,
        '',
        (gltf) => resolve(gltf.scene),
        (err) => reject(err instanceof Error ? err : new Error(String(err))),
      )
    })
    const root = new THREE.Group()
    root.add(parsed)
    return { object: root, ...measureObject(root) }
  }

  if (format === 'stl') {
    const { STLLoader } = await import('three/examples/jsm/loaders/STLLoader.js')
    const loader = new STLLoader()
    const geometry = loader.parse(buffer)
    if (!geometry.getAttribute('normal')) {
      geometry.computeVertexNormals()
    }
    const hasColors = geometry.hasAttribute('color')
    const material = new THREE.MeshStandardMaterial({
      color: hasColors ? 0xffffff : defaultMeshColor,
      vertexColors: hasColors,
      metalness: 0.15,
      roughness: 0.55,
    })
    const mesh = new THREE.Mesh(geometry, material)
    mesh.name = 'stl-mesh'
    const root = new THREE.Group()
    root.add(mesh)
    return { object: root, ...measureObject(root) }
  }

  // 3MF
  const { ThreeMFLoader } = await import('three/examples/jsm/loaders/3MFLoader.js')
  const loader = new ThreeMFLoader()
  const parsed = loader.parse(buffer)
  parsed.traverse((obj) => {
    const mesh = obj as THREE.Mesh
    if (mesh.isMesh && mesh.geometry && !mesh.geometry.getAttribute('normal')) {
      mesh.geometry.computeVertexNormals()
    }
  })
  const root = new THREE.Group()
  root.add(parsed)
  return { object: root, ...measureObject(root) }
}

/**
 * React hook: fetch a 3D model artifact over `artifact_bytes`, parse it into a Three.js `Group`,
 * and dispose every GPU resource when the artifact changes or the component unmounts.
 */
export function useModel(
  artifactRef: string,
  opts: {
    preview?: string | null
    session?: string
    name?: string
    defaultMeshColor: string
    retry?: number
  },
): UseModelResult {
  const api = useApi()
  const client = useConnection((s) => s.client)
  const [model, setModel] = useState<LoadedModel | null>(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<ModelLoadError | null>(null)
  const [previewPath, setPreviewPath] = useState<string | null>(opts.preview ?? null)
  const [resolvedName, setResolvedName] = useState<string | null>(opts.name ?? null)

  const { preview, session, name, defaultMeshColor, retry = 0 } = opts

  useEffect(() => {
    let live = true
    let ownedObject: THREE.Group | null = null

    setLoading(true)
    setError(null)
    setModel((prev) => {
      if (prev) disposeObject3D(prev.object)
      return null
    })

    const run = async () => {
      let resolved: Awaited<ReturnType<typeof resolveModelRef>>
      try {
        resolved = await resolveModelRef(api, artifactRef, { preview, session, name })
      } catch (e) {
        if (!live) return
        setError({
          reason: 'load-error',
          message: e instanceof Error ? e.message : String(e),
        })
        setLoading(false)
        return
      }
      if (!live) return
      setPreviewPath(resolved.preview)
      setResolvedName(resolved.name)

      const cacheKey = `${resolved.session ?? ''}:${resolved.path}`
      let raw = getCachedBytes(cacheKey)
      if (!raw) {
        try {
          const decoded = await fetchArtifactBytes(client, api, resolved.path, resolved.session)
          raw = { buffer: decoded.buffer, mime: decoded.mime, bytes: decoded.bytes.byteLength }
          putCachedBytes(cacheKey, raw)
        } catch (e) {
          if (!live) return
          setError({
            reason: 'load-error',
            message: e instanceof Error ? e.message : `Could not load ${resolved.name}`,
          })
          setLoading(false)
          return
        }
      }
      if (!live) return

      const format = modelFormatFromPath(resolved.path, raw.mime || resolved.mime)
      if (!format) {
        setError({
          reason: 'parse-error',
          message: `Unsupported 3D model format: ${resolved.name}`,
        })
        setLoading(false)
        return
      }

      try {
        // Clone buffer before parse so loaders cannot detach/mutate our cached ArrayBuffer.
        const copy = raw.buffer.slice(0)
        const parsed = await parseModelBuffer(copy, format, defaultMeshColor)
        if (!live) {
          disposeObject3D(parsed.object)
          return
        }
        ownedObject = parsed.object
        setModel({
          object: parsed.object,
          bounds: parsed.bounds,
          stats: parsed.stats,
          format,
          name: resolved.name,
          path: resolved.path,
          preview: resolved.preview,
        })
        setLoading(false)
      } catch (e) {
        if (!live) return
        const customReason =
          typeof e === 'object' && e !== null && 'fallbackReason' in e
            ? ((e as { fallbackReason?: 'external-refs' }).fallbackReason ?? 'parse-error')
            : 'parse-error'
        setError({
          reason: customReason,
          message: e instanceof Error ? e.message : `Failed to parse ${resolved.name}`,
        })
        setLoading(false)
      }
    }

    void run()

    return () => {
      live = false
      if (ownedObject) {
        disposeObject3D(ownedObject)
        ownedObject = null
      }
    }
  }, [api, client, artifactRef, preview, session, name, defaultMeshColor, retry])

  return { model, loading, error, previewPath, resolvedName }
}
