/**
 * Lazily-loaded interactive 3D model stage (design 236 §6.2–§6.4, §13 P2).
 * Only fetched through `Model3DView.tsx`'s `React.lazy` boundary when a model is actually shown.
 */

import { Html } from '@react-three/drei/web/Html'
import type { ThreeEvent } from '@react-three/fiber'
import { Grid3x3, Maximize2, Ruler, Trash2 } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import * as THREE from 'three'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import {
  type Bounds3,
  TOOLBAR_VIEWS,
  UNIT_BOUNDS,
  type ViewPreset,
  fitBounds,
  normalizeViewPreset,
} from './camera'
import { disposeObject3D } from './dispose'
import { ModelFallback, decideFallback } from './fallback'
import {
  type MeasureState,
  clearMeasurePoints,
  computeMeasurement,
  formatDistance,
  initialMeasureState,
  pushMeasurePoint,
} from './measure'
import { modelPreviewSidecar } from './rpc'
import { StageCanvas } from './StageCanvas'
import { useModelTheme } from './theme'
import { useModel } from './useModel'

export interface Model3DStageProps {
  artifact: string
  view?: ViewPreset
  height?: number
  wireframe?: boolean
  measure?: boolean
  bare?: boolean
  preview?: string | null
  session?: string
  name?: string
  caption?: string
  className?: string
}

/** Remember each material's authored wireframe state so toggling wireframe restores it cleanly. */
const originalWireframe = new WeakMap<THREE.Material, boolean>()

function applyWireframe(root: THREE.Object3D, enabled: boolean): void {
  root.traverse((obj) => {
    const mesh = obj as THREE.Mesh
    if (!mesh.isMesh || !mesh.material) return
    const mats = Array.isArray(mesh.material) ? mesh.material : [mesh.material]
    for (const mat of mats) {
      if (!('wireframe' in mat)) continue
      const wfMat = mat as THREE.Material & { wireframe: boolean }
      if (!originalWireframe.has(mat)) {
        originalWireframe.set(mat, wfMat.wireframe)
      }
      wfMat.wireframe = enabled ? true : (originalWireframe.get(mat) ?? false)
    }
  })
}

/** Picked points, connecting line, and midpoint HTML label for 2-point distance measurement. */
function MeasureOverlay({
  state,
  accent,
  radius,
}: {
  state: MeasureState
  accent: string
  radius: number
}) {
  const markerRadius = Math.max(radius * 0.022, 0.004)
  const measurement = useMemo(
    () => (state.a && state.b ? computeMeasurement(state.a, state.b) : null),
    [state.a, state.b],
  )

  // Explicit THREE.Line object disposed on change/unmount (also avoids JSX SVG <line> collision).
  const lineObj = useMemo(() => {
    if (!measurement) return null
    const geom = new THREE.BufferGeometry().setFromPoints([
      new THREE.Vector3(measurement.a[0], measurement.a[1], measurement.a[2]),
      new THREE.Vector3(measurement.b[0], measurement.b[1], measurement.b[2]),
    ])
    const mat = new THREE.LineBasicMaterial({ color: accent, depthTest: false })
    const line = new THREE.Line(geom, mat)
    line.renderOrder = 999
    return line
  }, [measurement, accent])

  useEffect(() => {
    return () => {
      if (lineObj) disposeObject3D(lineObj)
    }
  }, [lineObj])

  if (!state.a) return null

  return (
    <group name="measure-overlay">
      <mesh position={[state.a[0], state.a[1], state.a[2]]} renderOrder={999}>
        <sphereGeometry args={[markerRadius, 16, 16]} />
        <meshBasicMaterial color={accent} depthTest={false} />
      </mesh>
      {state.b && (
        <mesh position={[state.b[0], state.b[1], state.b[2]]} renderOrder={999}>
          <sphereGeometry args={[markerRadius, 16, 16]} />
          <meshBasicMaterial color={accent} depthTest={false} />
        </mesh>
      )}
      {lineObj && <primitive object={lineObj} />}
      {measurement && (
        <Html
          position={[
            measurement.midpoint[0],
            measurement.midpoint[1],
            measurement.midpoint[2],
          ]}
          center
          zIndexRange={[20, 0]}
        >
          <div className="pointer-events-none rounded-md border border-border-default bg-elevated/95 px-2 py-1 font-mono text-[11px] whitespace-nowrap text-fg-primary shadow-sm backdrop-blur-xs">
            <div className="font-semibold">{formatDistance(measurement.distance)}</div>
            <div className="text-[10px] text-fg-secondary">
              Δx {formatDistance(measurement.dx)} · Δy {formatDistance(measurement.dy)} · Δz {formatDistance(measurement.dz)}
            </div>
          </div>
        </Html>
      )}
    </group>
  )
}

export default function Model3DStage({
  artifact,
  view: initialView,
  height,
  wireframe: initialWireframe = false,
  measure: initialMeasure = false,
  bare = false,
  preview,
  session,
  name,
  caption,
  className,
}: Model3DStageProps) {
  const theme = useModelTheme()
  const [view, setView] = useState<ViewPreset>(() => normalizeViewPreset(initialView))
  const [frameSeq, setFrameSeq] = useState(0)
  const [wireframe, setWireframe] = useState(initialWireframe)
  const [measure, setMeasure] = useState<MeasureState>(() => initialMeasureState(initialMeasure))
  const [contextLossCount, setContextLossCount] = useState(0)
  const [contextRestoring, setContextRestoring] = useState(false)
  const [retryCount, setRetryCount] = useState(0)

  // Track pointer-down coordinates so orbiting does not accidentally drop a measure point.
  const pointerDownRef = useRef<{ x: number; y: number } | null>(null)

  useEffect(() => {
    if (initialView) {
      setView(normalizeViewPreset(initialView))
      setFrameSeq((n) => n + 1)
    }
  }, [initialView])

  useEffect(() => {
    setWireframe(initialWireframe)
  }, [initialWireframe])

  useEffect(() => {
    setMeasure((prev) => ({ ...prev, active: initialMeasure }))
  }, [initialMeasure])

  const { model, loading, error, previewPath, resolvedName } = useModel(artifact, {
    preview,
    session,
    name,
    defaultMeshColor: theme.defaultMeshColor,
    retry: retryCount,
  })

  useEffect(() => {
    if (!model) return
    applyWireframe(model.object, wireframe)
  }, [model, wireframe])

  const handleContextLost = useCallback(() => {
    setContextRestoring(true)
    setContextLossCount((c) => c + 1)
  }, [])

  const handleContextRestored = useCallback(() => {
    setContextRestoring(false)
  }, [])

  const handleRetry = useCallback(() => {
    setContextLossCount(0)
    setContextRestoring(false)
    setRetryCount((n) => n + 1)
  }, [])

  const handleSelectView = useCallback((next: ViewPreset) => {
    setView(next)
    setFrameSeq((n) => n + 1)
  }, [])

  const handleFit = useCallback(() => {
    setFrameSeq((n) => n + 1)
  }, [])

  const handlePointerDown = useCallback((e: ThreeEvent<PointerEvent>) => {
    pointerDownRef.current = { x: e.clientX, y: e.clientY }
  }, [])

  const handleClick = useCallback(
    (e: ThreeEvent<MouseEvent>) => {
      if (!measure.active) return
      const down = pointerDownRef.current
      if (down && Math.hypot(e.clientX - down.x, e.clientY - down.y) > 5) return
      e.stopPropagation()
      setMeasure((prev) => pushMeasurePoint(prev, [e.point.x, e.point.y, e.point.z]))
    },
    [measure.active],
  )

  const effectivePreview = previewPath ?? preview ?? modelPreviewSidecar(artifact)
  const displayName = resolvedName ?? name ?? '3D model'

  const decision = decideFallback({
    webgl2Supported: true,
    contextLossCount,
    error,
  })

  if (decision.fallback && decision.message) {
    return (
      <ModelFallback
        previewPath={effectivePreview}
        session={session}
        name={displayName}
        reason={decision.message}
        canRetry={decision.canRetry}
        onRetry={handleRetry}
        bare={bare}
        height={height}
        className={className}
      />
    )
  }

  const bounds: Bounds3 = model?.bounds ?? UNIT_BOUNDS
  const radius = fitBounds(bounds).radius
  const activeMeasurement = measure.a && measure.b ? computeMeasurement(measure.a, measure.b) : null
  const summary = model
    ? `${displayName}: ${model.stats.parts} part${model.stats.parts === 1 ? '' : 's'}, ${model.stats.triangles.toLocaleString()} triangles, ${view} view`
    : `Loading ${displayName}`

  return (
    <div
      className={cn(
        'relative flex w-full flex-col overflow-hidden bg-layer-1',
        !bare && 'rounded-xl border border-border-subtle',
        !height && 'h-full min-h-[320px]',
        className,
      )}
      style={height ? { height } : undefined}
    >
      {/* Screen-reader alternative (design §14 Accessibility) */}
      <span className="sr-only">{summary}</span>

      {/* Top overlay toolbar */}
      <div className="pointer-events-none absolute inset-x-2 top-2 z-10 flex flex-wrap items-center justify-between gap-1.5">
        <div
          role="group"
          aria-label="Camera views"
          className="pointer-events-auto flex flex-wrap items-center gap-0.5 rounded-lg border border-border-subtle bg-elevated/90 p-0.5 shadow-xs backdrop-blur-xs"
        >
          {TOOLBAR_VIEWS.map((preset) => (
            <button
              key={preset.id}
              type="button"
              title={preset.label}
              aria-pressed={view === preset.id}
              onClick={() => handleSelectView(preset.id)}
              className={cn(
                'rounded-md px-1.5 py-1 text-[11px] font-medium transition-colors',
                view === preset.id
                  ? 'bg-layer-2 text-fg-primary'
                  : 'text-fg-secondary hover:bg-layer-2/60 hover:text-fg-primary',
              )}
            >
              {preset.short}
            </button>
          ))}
          <button
            type="button"
            title="Fit to bounds"
            aria-label="Fit to bounds"
            onClick={handleFit}
            className="rounded-md p-1 text-fg-secondary transition-colors hover:bg-layer-2/60 hover:text-fg-primary"
          >
            <Maximize2 className="size-3.5" />
          </button>
        </div>

        <div className="pointer-events-auto flex items-center gap-1 rounded-lg border border-border-subtle bg-elevated/90 p-0.5 shadow-xs backdrop-blur-xs">
          <Button
            type="button"
            variant={wireframe ? 'secondary' : 'ghost'}
            size="xs"
            aria-pressed={wireframe}
            title="Toggle wireframe"
            onClick={() => setWireframe((v) => !v)}
            className="h-6 gap-1 px-1.5 text-[11px]"
          >
            <Grid3x3 className="size-3.5" />
            {!bare && <span>Wire</span>}
          </Button>
          <Button
            type="button"
            variant={measure.active ? 'secondary' : 'ghost'}
            size="xs"
            aria-pressed={measure.active}
            title="Measure distance between two points"
            onClick={() => setMeasure((prev) => ({ ...prev, active: !prev.active }))}
            className="h-6 gap-1 px-1.5 text-[11px]"
          >
            <Ruler className="size-3.5" />
            {!bare && <span>Measure</span>}
          </Button>
          {measure.a && (
            <Button
              type="button"
              variant="ghost"
              size="xs"
              aria-label="Clear measurement"
              title="Clear measurement"
              onClick={() => setMeasure((prev) => clearMeasurePoints(prev))}
              className="h-6 px-1 text-fg-secondary"
            >
              <Trash2 className="size-3.5" />
            </Button>
          )}
        </div>
      </div>

      {/* 3D WebGL2 Canvas */}
      <div
        aria-hidden="true"
        className={cn('relative min-h-0 flex-1', measure.active && 'cursor-crosshair')}
      >
        <StageCanvas
          theme={theme}
          bounds={bounds}
          view={view}
          frameSeq={frameSeq}
          onContextLost={handleContextLost}
          onContextRestored={handleContextRestored}
        >
          {model && (
            <primitive
              object={model.object}
              onPointerDown={handlePointerDown}
              onClick={handleClick}
            />
          )}
          <MeasureOverlay state={measure} accent={theme.accent} radius={radius} />
        </StageCanvas>

        {loading && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-layer-1/70">
            <div className="rounded-lg border border-border-subtle bg-elevated px-3 py-1.5 text-xs text-fg-secondary shadow-xs">
              Loading {displayName}…
            </div>
          </div>
        )}

        {contextRestoring && !decision.fallback && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-layer-1/80">
            <div className="rounded-lg border border-border-subtle bg-elevated px-3 py-1.5 text-xs text-fg-secondary shadow-xs">
              Restoring WebGL context…
            </div>
          </div>
        )}
      </div>

      {/* Bottom status / measure prompt / caption */}
      {(!bare || measure.active || caption) && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border-subtle bg-layer-1 px-3 py-1.5 text-[11px] text-fg-secondary">
          <span className="truncate" title={measure.active ? undefined : caption}>
            {measure.active
              ? activeMeasurement
                ? `Distance: ${formatDistance(activeMeasurement.distance)} (click model to measure another pair)`
                : measure.a
                  ? 'Click a second point on the model to measure distance'
                  : 'Click a point on the model to start measuring'
              : caption ?? (model ? `${model.stats.parts} part${model.stats.parts === 1 ? '' : 's'} · ${model.stats.triangles.toLocaleString()} tris · ${model.format.toUpperCase()}` : displayName)}
          </span>
          {!bare && (
            <span className="shrink-0 text-fg-tertiary">Drag to orbit · Scroll to zoom</span>
          )}
        </div>
      )}
    </div>
  )
}
