/**
 * Complete GPU resource disposal for Three.js scenes, geometries, materials, textures, and renderers.
 * Uses structural interfaces so unit tests can verify disposal without instantiating WebGL.
 */

export interface Disposable {
  dispose(): void
}

const TEXTURE_SLOTS = [
  'map',
  'normalMap',
  'roughnessMap',
  'metalnessMap',
  'aoMap',
  'emissiveMap',
  'alphaMap',
  'bumpMap',
  'displacementMap',
  'envMap',
  'lightMap',
  'specularMap',
  'clearcoatMap',
  'clearcoatNormalMap',
  'clearcoatRoughnessMap',
  'sheenColorMap',
  'sheenRoughnessMap',
  'transmissionMap',
  'thicknessMap',
  'iridescenceMap',
  'iridescenceThicknessMap',
  'anisotropyMap',
] as const

interface DisposableNode {
  geometry?: Disposable | null
  material?: Disposable | Disposable[] | null
}

export interface TraversableObject<T = unknown> {
  traverse(cb: (obj: T) => void): void
}

function isDisposable(v: unknown): v is Disposable {
  return typeof v === 'object' && v !== null && typeof (v as Disposable).dispose === 'function'
}

/** Dispose every geometry, material, and material texture in an `Object3D` subtree. */
export function disposeObject3D<T>(root: TraversableObject<T> | null | undefined): void {
  if (!root) return
  const seen = new Set<Disposable>()
  const disposeOnce = (d: Disposable | null | undefined) => {
    if (!d || seen.has(d)) return
    seen.add(d)
    d.dispose()
  }

  root.traverse((raw: unknown) => {
    const obj = raw as DisposableNode
    disposeOnce(obj.geometry)
    const mat = obj.material
    if (!mat) return
    const list = Array.isArray(mat) ? mat : [mat]
    for (const m of list) {
      if (!m) continue
      const record = m as unknown as Record<string, unknown>
      for (const slot of TEXTURE_SLOTS) {
        const tex = record[slot]
        if (isDisposable(tex)) disposeOnce(tex)
      }
      disposeOnce(m)
    }
  })
}

/** Dispose a WebGLRenderer's render lists and GPU context resources cleanly on unmount. */
export function disposeRenderer(gl: {
  dispose?: () => void
  renderLists?: { dispose?: () => void }
} | null | undefined): void {
  if (!gl) return
  try {
    gl.renderLists?.dispose?.()
  } catch {
    // ignore teardown errors on an already-lost context
  }
  try {
    gl.dispose?.()
  } catch {
    // ignore teardown errors on an already-lost context
  }
}
