import { existsSync, readFileSync } from 'node:fs'
import { describe, expect, test } from 'vitest'
import { GLYPH, TEXT_KINDS } from '@/components/chat/ArtifactCard'
import {
  classifyArtifactRoute,
  isModelKind,
  isSceneKind,
  looksLikePath,
  modelFormatFromPath,
  modelPreviewSidecar,
} from './rpc'
import { disposeObject3D } from './dispose'
import { DARK_DEFAULTS, LIGHT_DEFAULTS, resolveModelTheme } from './theme'
import { findExternalGltfRefs, parseModelBuffer } from './useModel'

function buildMinimalGlb(json: object): ArrayBuffer {
  const jsonBytes = new TextEncoder().encode(JSON.stringify(json))
  const pad = (4 - (jsonBytes.byteLength % 4)) % 4
  const chunkLen = jsonBytes.byteLength + pad
  const totalLen = 12 + 8 + chunkLen
  const buf = new ArrayBuffer(totalLen)
  const view = new DataView(buf)
  const u8 = new Uint8Array(buf)
  view.setUint32(0, 0x46546c67, true) // "glTF"
  view.setUint32(4, 2, true) // version 2
  view.setUint32(8, totalLen, true)
  view.setUint32(12, chunkLen, true)
  view.setUint32(16, 0x4e4f534a, true) // "JSON"
  u8.set(jsonBytes, 20)
  for (let i = 0; i < pad; i++) u8[20 + jsonBytes.byteLength + i] = 0x20
  return buf
}

describe('artifact kind routing and model helpers', () => {
  test('routes model and scene kinds distinctly and never claims them as text', () => {
    expect(classifyArtifactRoute('model')).toBe('model')
    expect(classifyArtifactRoute('scene')).toBe('scene')
    expect(classifyArtifactRoute('markdown')).toBe('other')
    expect(classifyArtifactRoute('file')).toBe('other')

    expect(isModelKind('model')).toBe(true)
    expect(isModelKind('file')).toBe(false)
    expect(isSceneKind('scene')).toBe(true)

    expect(TEXT_KINDS.model).toBe(false)
    expect(TEXT_KINDS.scene).toBe(false)
    expect(GLYPH.model).toBeDefined()
    expect(GLYPH.scene).toBeDefined()
  })

  test('detects GLB, glTF, STL, and 3MF from path or MIME', () => {
    expect(modelFormatFromPath('/data/artifacts/abc.glb')).toBe('glb')
    expect(modelFormatFromPath('/data/artifacts/abc.GLTF')).toBe('gltf')
    expect(modelFormatFromPath('/data/artifacts/abc.stl')).toBe('stl')
    expect(modelFormatFromPath('/data/artifacts/abc.3mf')).toBe('3mf')
    expect(modelFormatFromPath('blob', 'model/gltf-binary')).toBe('glb')
    expect(modelFormatFromPath('blob', 'application/vnd.ms-package.3dmanufacturing-3dmodel+xml')).toBe('3mf')
    expect(modelFormatFromPath('/data/artifacts/report.pdf')).toBeNull()
  })

  test('derives <stem>.preview.png sidecar path from model blob path', () => {
    expect(modelPreviewSidecar('/data/artifacts/flange.glb')).toBe('/data/artifacts/flange.preview.png')
    expect(modelPreviewSidecar('artifacts/deadbeef.stl')).toBe('artifacts/deadbeef.preview.png')
    expect(modelPreviewSidecar('/data/artifacts/flange.preview.png')).toBe('/data/artifacts/flange.preview.png')
    expect(modelPreviewSidecar('noext')).toBeNull()
    expect(modelPreviewSidecar(null)).toBeNull()
  })

  test('distinguishes artifact paths from artifact ids', () => {
    expect(looksLikePath('/data/artifacts/flange.glb')).toBe(true)
    expect(looksLikePath('artifacts/flange.glb')).toBe(true)
    expect(looksLikePath('flange.stl')).toBe(true)
    expect(looksLikePath('call_01JXYZ')).toBe(false)
  })

  test('rejects external glTF/GLB buffer and image URIs while permitting inline data URIs', () => {
    const clean = buildMinimalGlb({
      asset: { version: '2.0' },
      buffers: [{ byteLength: 4 }],
      images: [{ uri: 'data:image/png;base64,iVBORw0KGgo=' }],
    })
    expect(findExternalGltfRefs(clean, 'glb')).toEqual([])

    const external = buildMinimalGlb({
      asset: { version: '2.0' },
      buffers: [{ uri: 'mesh.bin', byteLength: 4 }],
      images: [{ uri: 'textures/albedo.png' }],
    })
    expect(findExternalGltfRefs(external, 'glb')).toEqual(['mesh.bin', 'textures/albedo.png'])
  })

  test('reference fixture /tmp/forma-scout/out/flange.glb parses cleanly with GLTFLoader and disposes', async () => {
    const fixture = '/tmp/forma-scout/out/flange.glb'
    if (!existsSync(fixture)) return
    const raw = readFileSync(fixture)
    const ab = raw.buffer.slice(raw.byteOffset, raw.byteOffset + raw.byteLength)
    expect(ab.byteLength).toBeGreaterThan(1000)
    expect(findExternalGltfRefs(ab, 'glb')).toEqual([])

    const parsed = await parseModelBuffer(ab, 'glb', DARK_DEFAULTS.fgPrimary)
    expect(parsed.stats.parts).toBeGreaterThan(0)
    expect(parsed.stats.triangles).toBeGreaterThan(0)
    expect(parsed.bounds.max[0]).toBeGreaterThan(parsed.bounds.min[0])
    expect(parsed.bounds.max[1]).toBeGreaterThan(parsed.bounds.min[1])
    expect(parsed.bounds.max[2]).toBeGreaterThan(parsed.bounds.min[2])
    disposeObject3D(parsed.object)
  })

  test('theme resolution falls back cleanly to app light and dark tokens outside the DOM', () => {
    const dark = resolveModelTheme(null, 'dark')
    expect(dark.appearance).toBe('dark')
    expect(dark.background).toBe(DARK_DEFAULTS.bgLayer1)
    expect(dark.accent).toBe(DARK_DEFAULTS.fgAccent)

    const light = resolveModelTheme(null, 'light')
    expect(light.appearance).toBe('light')
    expect(light.background).toBe(LIGHT_DEFAULTS.bgLayer1)
    expect(light.accent).toBe(LIGHT_DEFAULTS.fgAccent)
  })
})
