/**
 * Shared r3f Canvas, theme-aware lighting, scaled ground grid, OrbitControls, camera framing rig,
 * and WebGL context-loss lifecycle (design 236 §6.2, §6.4).
 *
 * Exported explicitly so lane P3 (`Scene3DView`) can mount data-viz layers inside the exact same
 * canvas, camera rig, lighting, and theme as `Model3DView`.
 */

import { Grid } from '@react-three/drei/core/Grid'
import { OrbitControls } from '@react-three/drei/core/OrbitControls'
import { Canvas, useThree } from '@react-three/fiber'
import { type ReactNode, useEffect, useMemo, useRef } from 'react'
import * as THREE from 'three'
import type { OrbitControls as OrbitControlsImpl } from 'three-stdlib'
import {
  type Bounds3,
  type CameraSpec,
  DEFAULT_FOV,
  UNIT_BOUNDS,
  type ViewPreset,
  cameraPosition,
  fitBounds,
  presetCamera,
} from './camera'
import { disposeRenderer } from './dispose'
import type { ModelTheme } from './theme'

export interface CameraRigProps {
  bounds: Bounds3
  /** Explicit camera spec (used by `Scene3DView` in P3); overrides preset framing when provided. */
  cameraSpec?: CameraSpec
  /** Named view preset (`iso`, `front`, `back`, `left`, `right`, `top`, `bottom`, `hero`). */
  view?: ViewPreset
  /** Increment to force re-framing even if `view` did not change (e.g. "Fit" button). */
  frameSeq?: number
  enableDamping?: boolean
}

/**
 * Imperative OrbitControls + camera framing rig driven by `camera.ts`.
 * Works with both `Model3DView` (view presets + fit-to-bounds) and `Scene3DView` (explicit `CameraSpec`).
 */
export function CameraRig({
  bounds,
  cameraSpec,
  view = 'iso',
  frameSeq = 0,
  enableDamping = true,
}: CameraRigProps) {
  const controlsRef = useRef<OrbitControlsImpl | null>(null)
  const { camera, size } = useThree()
  const aspect = size.height > 0 ? size.width / size.height : 1

  const framed = useMemo(
    () => fitBounds(bounds, cameraSpec?.fov ?? DEFAULT_FOV, aspect),
    [bounds, cameraSpec?.fov, aspect],
  )

  useEffect(() => {
    const spec = cameraSpec ?? presetCamera(view, bounds, DEFAULT_FOV, aspect)
    const eye = cameraPosition(spec)
    camera.position.set(eye[0], eye[1], eye[2])

    if (camera instanceof THREE.PerspectiveCamera) {
      camera.fov = spec.fov ?? DEFAULT_FOV
      camera.near = framed.near
      camera.far = framed.far
      camera.updateProjectionMatrix()
    } else if (camera instanceof THREE.OrthographicCamera) {
      const halfH = Math.max(
        spec.distance * Math.tan(((DEFAULT_FOV * Math.PI) / 180) * 0.5),
        1e-6,
      )
      const halfW = halfH * Math.max(aspect, 0.05)
      camera.left = -halfW
      camera.right = halfW
      camera.top = halfH
      camera.bottom = -halfH
      camera.near = -Math.max(framed.far, spec.distance * 4)
      camera.far = Math.max(framed.far, spec.distance * 4)
      camera.zoom = 1
      camera.updateProjectionMatrix()
    }
    camera.lookAt(spec.target[0], spec.target[1], spec.target[2])

    const controls = controlsRef.current
    if (controls) {
      controls.target.set(spec.target[0], spec.target[1], spec.target[2])
      controls.minDistance = Math.max(framed.radius * 0.15, 0.01)
      controls.maxDistance = Math.max(framed.distance * 12, 100)
      controls.update()
    }
  }, [camera, bounds, cameraSpec, view, frameSeq, aspect, framed.near, framed.far, framed.radius, framed.distance])

  return (
    <OrbitControls
      ref={controlsRef}
      makeDefault
      enableDamping={enableDamping}
      dampingFactor={0.08}
      rotateSpeed={0.85}
      zoomSpeed={0.95}
      panSpeed={0.8}
    />
  )
}

/** Studio 3-point + hemisphere lighting rig that requires no external HDRI fetch (CSP-safe). */
export function StageLights({ theme, radius }: { theme: ModelTheme; radius: number }) {
  const scale = Math.max(radius, 0.5) * 4
  return (
    <>
      <ambientLight intensity={theme.ambientIntensity} />
      <hemisphereLight
        args={[theme.hemisphereSky, theme.hemisphereGround, theme.hemisphereIntensity]}
      />
      <directionalLight
        color={theme.keyLightColor}
        intensity={theme.keyLightIntensity}
        position={[scale * 1.1, scale * 1.5, scale * 1.2]}
      />
      <directionalLight
        color={theme.fillLightColor}
        intensity={theme.fillLightIntensity}
        position={[-scale * 1.2, scale * 0.6, scale * 0.8]}
      />
      <directionalLight
        color={theme.rimLightColor}
        intensity={theme.rimLightIntensity}
        position={[0, scale * 0.8, -scale * 1.5]}
      />
    </>
  )
}

/** Ground grid scaled to the current bounding box so both mm-scale and m-scale models read cleanly. */
export function StageGrid({ theme, bounds }: { theme: ModelTheme; bounds: Bounds3 }) {
  const maxSpan = Math.max(
    bounds.max[0] - bounds.min[0],
    bounds.max[2] - bounds.min[2],
    bounds.max[1] - bounds.min[1],
    0.5,
  )
  // Pick a clean power-of-10 cell step roughly ~1/8 of the model's span.
  const cellSize = Math.pow(10, Math.floor(Math.log10(maxSpan / 4)))
  const sectionSize = cellSize * 5
  const fadeDistance = Math.max(maxSpan * 10, 12)
  const centerX = (bounds.min[0] + bounds.max[0]) * 0.5
  const centerZ = (bounds.min[2] + bounds.max[2]) * 0.5
  const floorY = bounds.min[1] - maxSpan * 0.002

  return (
    <Grid
      position={[centerX, floorY, centerZ]}
      cellSize={cellSize}
      cellThickness={0.6}
      cellColor={theme.gridCell}
      sectionSize={sectionSize}
      sectionThickness={1.0}
      sectionColor={theme.gridSection}
      fadeDistance={fadeDistance}
      fadeStrength={1.5}
      infiniteGrid
    />
  )
}

export interface StageCanvasProps {
  theme: ModelTheme
  bounds?: Bounds3
  cameraSpec?: CameraSpec
  view?: ViewPreset
  frameSeq?: number
  showGrid?: boolean
  onContextLost?: () => void
  onContextRestored?: () => void
  children: ReactNode
}

/**
 * Reusable WebGL2 stage canvas with theme background, studio lights, optional ground grid,
 * OrbitControls + camera framing, context-loss listeners, and explicit renderer disposal on unmount.
 */
export function StageCanvas({
  theme,
  bounds = UNIT_BOUNDS,
  cameraSpec,
  view = 'iso',
  frameSeq = 0,
  showGrid = true,
  onContextLost,
  onContextRestored,
  children,
}: StageCanvasProps) {
  const glRef = useRef<THREE.WebGLRenderer | null>(null)
  const cleanupListenersRef = useRef<(() => void) | null>(null)
  const callbacksRef = useRef({ onContextLost, onContextRestored })
  callbacksRef.current = { onContextLost, onContextRestored }

  const radius = useMemo(() => fitBounds(bounds).radius, [bounds])

  useEffect(() => {
    return () => {
      cleanupListenersRef.current?.()
      cleanupListenersRef.current = null
      disposeRenderer(glRef.current)
      glRef.current = null
    }
  }, [])

  const isOrtho = cameraSpec?.mode === 'ortho'

  return (
    <Canvas
      key={isOrtho ? 'ortho' : 'persp'}
      orthographic={isOrtho}
      dpr={[1, 2]}
      gl={{
        antialias: true,
        alpha: false,
        powerPreference: 'default',
        preserveDrawingBuffer: false,
      }}
      camera={
        isOrtho
          ? { near: -1000, far: 1000, zoom: 1 }
          : { fov: cameraSpec?.fov ?? DEFAULT_FOV, near: 0.01, far: 1000 }
      }
      onCreated={({ gl }) => {
        cleanupListenersRef.current?.()
        glRef.current = gl
        gl.toneMapping = THREE.ACESFilmicToneMapping
        gl.toneMappingExposure = 1.05
        const dom = gl.domElement
        const handleLost = (e: Event) => {
          e.preventDefault()
          callbacksRef.current.onContextLost?.()
        }
        const handleRestored = () => {
          callbacksRef.current.onContextRestored?.()
        }
        dom.addEventListener('webglcontextlost', handleLost, false)
        dom.addEventListener('webglcontextrestored', handleRestored, false)
        cleanupListenersRef.current = () => {
          dom.removeEventListener('webglcontextlost', handleLost, false)
          dom.removeEventListener('webglcontextrestored', handleRestored, false)
        }
      }}
      style={{ width: '100%', height: '100%', display: 'block', touchAction: 'none' }}
    >
      <color attach="background" args={[theme.background]} />
      <StageLights theme={theme} radius={radius} />
      {showGrid && <StageGrid theme={theme} bounds={bounds} />}
      <CameraRig
        bounds={bounds}
        cameraSpec={cameraSpec}
        view={view}
        frameSeq={frameSeq}
      />
      {children}
    </Canvas>
  )
}
