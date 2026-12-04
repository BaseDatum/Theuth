/**
 * Interactive 3D data visualization viewer for `.scene3d` documents (design 236 §6.2, contract §10).
 *
 * Renders all seven `.scene3d` layer kinds (`points`, `lines`, `mesh`, `surface`, `graph`,
 * `bars`, `labels`), 3-axis frame + ticks, legend, continuous colorbar, and pointer-hover picking
 * inside the shared `StageCanvas`. Designed to be dynamically imported by hosts (`Viewer.tsx`,
 * `registry.tsx`, Decks, fences) so `three` / `r3f` / `drei` stay in the lazy 3D chunk.
 */

import { Html } from '@react-three/drei/web/Html'
import type { ThreeEvent } from '@react-three/fiber'
import { RotateCcw, Tag } from 'lucide-react'
import { Component, type ErrorInfo, type ReactNode, useCallback, useEffect, useState } from 'react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'
import { TOOLBAR_VIEWS, type ViewPreset } from './camera'
import { ModelFallback, decideFallback, hasWebGL2 } from './fallback'
import { StageCanvas } from './StageCanvas'
import { rampCssGradient, useModelTheme } from './theme'
import {
  type PickInfo,
  type Scene3d,
  formatTickValue,
  resolveScenePick,
  useScene,
} from './useScene'

export interface Scene3DViewProps {
  spec: Scene3d
  height?: number
  caption?: string
  bare?: boolean
  /** Optional preview PNG sidecar path for WebGL2 / context-loss fallback. */
  preview?: string | null
  /** Optional private session owner for loading preview sidecar. */
  session?: string
  /** Optional display name. */
  name?: string
  className?: string
}

interface BoundaryProps {
  fallback: (error: Error, reset: () => void) => ReactNode
  children: ReactNode
}

interface BoundaryState {
  error: Error | null
}

class SceneErrorBoundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { error: null }

  static getDerivedStateFromError(error: Error): BoundaryState {
    return { error }
  }

  componentDidCatch(_error: Error, _info: ErrorInfo): void {
    // Surfaced cleanly via ModelFallback.
  }

  reset = () => {
    this.setState({ error: null })
  }

  render() {
    if (this.state.error) {
      return this.props.fallback(this.state.error, this.reset)
    }
    return this.props.children
  }
}

function Scene3DStageInner({
  spec,
  height,
  caption,
  bare = false,
  preview,
  session,
  name,
  className,
}: Scene3DViewProps) {
  const theme = useModelTheme()
  const built = useScene(spec, theme)

  const [presetView, setPresetView] = useState<ViewPreset | null>(null)
  const [frameSeq, setFrameSeq] = useState(0)
  const [showLabels, setShowLabels] = useState(true)
  const [hover, setHover] = useState<PickInfo | null>(null)
  const [contextLossCount, setContextLossCount] = useState(0)
  const [contextRestoring, setContextRestoring] = useState(false)

  // Reset camera override whenever a new spec arrives.
  useEffect(() => {
    setPresetView(null)
    setHover(null)
    setFrameSeq((n) => n + 1)
  }, [spec])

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
    setFrameSeq((n) => n + 1)
  }, [])

  const handleSelectView = useCallback((view: ViewPreset) => {
    setPresetView(view)
    setFrameSeq((n) => n + 1)
  }, [])

  const handleResetSpecCamera = useCallback(() => {
    setPresetView(null)
    setFrameSeq((n) => n + 1)
  }, [])

  const handlePointerMove = useCallback((e: ThreeEvent<PointerEvent>) => {
    e.stopPropagation()
    const info = resolveScenePick(e.object, e.point, e.index, e.instanceId)
    setHover(info)
  }, [])

  const handlePointerOut = useCallback(() => {
    setHover(null)
  }, [])

  const displayName = name ?? spec.title ?? '3D scene'
  const effectiveCaption = caption ?? spec.caption
  const showGrid = spec.axes ? (spec.axes.grid ?? true) : false

  const decision = decideFallback({
    webgl2Supported: true,
    contextLossCount,
  })

  if (decision.fallback && decision.message) {
    return (
      <ModelFallback
        previewPath={preview}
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

  return (
    <div
      role="region"
      aria-label={displayName}
      style={height ? { height } : undefined}
      className={cn(
        'relative flex min-h-[240px] w-full flex-col overflow-hidden bg-layer-1',
        !bare && 'rounded-xl border border-border-subtle',
        !height && 'h-full',
        className,
      )}
    >
      {/* Screen-reader text alternative (design §14 Accessibility) */}
      <p className="sr-only">
        {built.summary}
        {effectiveCaption ? ` — ${effectiveCaption}` : ''}
      </p>

      {/* Main WebGL2 stage (aria-hidden; accessible summary provided above) */}
      <div className="relative min-h-0 flex-1" aria-hidden="true">
        <StageCanvas
          theme={theme}
          bounds={built.bounds}
          cameraSpec={presetView ? undefined : built.resolved.camera}
          view={presetView ?? 'iso'}
          frameSeq={frameSeq}
          showGrid={showGrid}
          onContextLost={handleContextLost}
          onContextRestored={handleContextRestored}
        >
          {built.axesGroup && <primitive object={built.axesGroup} />}
          <primitive
            object={built.group}
            onPointerMove={handlePointerMove}
            onPointerOut={handlePointerOut}
          />

          {/* Axis ticks & titles */}
          {showLabels &&
            built.axisTicks.map((tick, idx) => (
              <Html
                key={`tick-${tick.axis}-${idx}`}
                position={[tick.at[0], tick.at[1], tick.at[2]]}
                center
                zIndexRange={[10, 0]}
              >
                <span className="pointer-events-none select-none font-mono text-[10px] text-fg-secondary/90 drop-shadow-xs">
                  {tick.text}
                </span>
              </Html>
            ))}

          {showLabels &&
            built.axisTitles.map((title) => (
              <Html
                key={`axis-title-${title.axis}`}
                position={[title.at[0], title.at[1], title.at[2]]}
                center
                zIndexRange={[12, 0]}
              >
                <span
                  style={{ color: title.color }}
                  className="pointer-events-none select-none whitespace-nowrap text-[11px] font-semibold drop-shadow-xs"
                >
                  {title.label}
                </span>
              </Html>
            ))}

          {/* Anchored 3D labels (LabelsLayer + graph node labels) */}
          {showLabels &&
            built.anchoredLabels.map((lbl, idx) => (
              <Html
                key={`lbl-${idx}`}
                position={[lbl.at[0], lbl.at[1], lbl.at[2]]}
                center
                zIndexRange={[15, 0]}
              >
                <div className="pointer-events-none flex -translate-y-3 items-center gap-1 rounded border border-border-default bg-elevated/90 px-1.5 py-0.5 text-[11px] whitespace-nowrap text-fg-primary shadow-xs backdrop-blur-xs">
                  {lbl.color && (
                    <span
                      className="inline-block size-2 shrink-0 rounded-full"
                      style={{ backgroundColor: lbl.color }}
                    />
                  )}
                  <span>{lbl.text}</span>
                </div>
              </Html>
            ))}

          {/* Hover picking tooltip */}
          {hover && (
            <Html position={[hover.world[0], hover.world[1], hover.world[2]]} center zIndexRange={[30, 0]}>
              <div className="pointer-events-none -translate-y-5 rounded-md border border-border-strong bg-elevated/95 px-2 py-1 text-[11px] whitespace-nowrap text-fg-primary shadow-md backdrop-blur-xs">
                <div className="flex items-center gap-1.5 font-semibold">
                  {hover.color && (
                    <span
                      className="inline-block size-2.5 shrink-0 rounded-xs"
                      style={{ backgroundColor: hover.color }}
                    />
                  )}
                  <span>{hover.title}</span>
                </div>
                <div className="font-mono text-[10px] text-fg-secondary">{hover.detail}</div>
              </div>
            </Html>
          )}
        </StageCanvas>

        {/* Title pill (top-left) */}
        {spec.title && (
          <div className="pointer-events-none absolute top-2.5 left-2.5 max-w-[60%] truncate rounded-md border border-border-subtle bg-elevated/85 px-2.5 py-1 text-xs font-semibold text-fg-primary shadow-xs backdrop-blur-xs">
            {spec.title}
          </div>
        )}

        {/* Legend (top-right) */}
        {built.legendItems.length > 0 && (
          <div className="pointer-events-none absolute top-2.5 right-2.5 flex max-w-[42%] flex-col gap-1 rounded-md border border-border-subtle bg-elevated/85 px-2.5 py-1.5 text-[11px] text-fg-primary shadow-xs backdrop-blur-xs">
            {built.legendItems.map((item, idx) => (
              <div key={`${item.label}-${idx}`} className="flex items-center gap-1.5">
                <span
                  className="inline-block size-2.5 shrink-0 rounded-xs"
                  style={{ backgroundColor: item.color }}
                />
                <span className="truncate">{item.label}</span>
              </div>
            ))}
          </div>
        )}

        {/* Colorbar (bottom-right) */}
        {built.colorbar && (
          <div className="pointer-events-none absolute right-2.5 bottom-11 flex w-44 flex-col gap-1 rounded-md border border-border-subtle bg-elevated/85 px-2.5 py-1.5 text-[10px] text-fg-secondary shadow-xs backdrop-blur-xs">
            <div className="flex items-center justify-between">
              <span className="font-medium text-fg-primary">{built.colorbar.field}</span>
              <span>{built.colorbar.ramp}</span>
            </div>
            <div
              className="h-2.5 w-full rounded-xs"
              style={{ background: rampCssGradient(built.colorbar.ramp) }}
            />
            <div className="flex items-center justify-between font-mono">
              <span>{formatTickValue(built.colorbar.min)}</span>
              <span>{formatTickValue(built.colorbar.max)}</span>
            </div>
          </div>
        )}

        {/* Context-restoring banner */}
        {contextRestoring && (
          <div className="pointer-events-none absolute inset-x-0 top-1/2 flex -translate-y-1/2 justify-center">
            <div className="rounded-md border border-border-default bg-elevated/95 px-3 py-1.5 text-xs text-fg-secondary shadow-sm">
              Restoring WebGL context…
            </div>
          </div>
        )}

        {/* Compact bottom toolbar: camera reset + view presets + labels toggle */}
        <div className="absolute right-2 bottom-2 left-2 flex flex-wrap items-center justify-between gap-1.5">
          <div className="flex flex-wrap items-center gap-0.5 rounded-lg border border-border-subtle bg-elevated/85 p-0.5 shadow-xs backdrop-blur-xs">
            <Button
              type="button"
              variant={presetView === null ? 'secondary' : 'ghost'}
              size="xs"
              className="h-6 px-1.5 text-[11px]"
              onClick={handleResetSpecCamera}
              title="Reset to scene camera"
            >
              <RotateCcw className="size-3" />
              <span className="ml-0.5">Scene</span>
            </Button>
            {TOOLBAR_VIEWS.map((v) => (
              <Button
                key={v.id}
                type="button"
                variant={presetView === v.id ? 'secondary' : 'ghost'}
                size="xs"
                className="h-6 px-1.5 text-[11px]"
                onClick={() => handleSelectView(v.id)}
                title={v.label}
              >
                {v.short}
              </Button>
            ))}
          </div>

          <div className="flex items-center gap-1 rounded-lg border border-border-subtle bg-elevated/85 p-0.5 shadow-xs backdrop-blur-xs">
            <Button
              type="button"
              variant={showLabels ? 'secondary' : 'ghost'}
              size="xs"
              className="h-6 px-1.5 text-[11px]"
              onClick={() => setShowLabels((v) => !v)}
              title="Toggle 3D labels and axis ticks"
            >
              <Tag className="size-3" />
              <span className="ml-1">Labels</span>
            </Button>
          </div>
        </div>
      </div>

      {/* Caption strip */}
      {effectiveCaption && (
        <div
          className="line-clamp-3 border-t border-border-subtle bg-layer-1 px-3 py-1.5 text-xs text-fg-secondary"
          title={effectiveCaption}
        >
          {effectiveCaption}
        </div>
      )}
    </div>
  )
}

export function Scene3DView(props: Scene3DViewProps) {
  const [webgl2] = useState(() => hasWebGL2())
  const preflight = decideFallback({
    webgl2Supported: webgl2,
    contextLossCount: 0,
  })

  if (preflight.fallback && preflight.message) {
    return (
      <ModelFallback
        previewPath={props.preview}
        session={props.session}
        name={props.name ?? props.spec.title ?? '3D scene'}
        reason={preflight.message}
        canRetry={false}
        bare={props.bare}
        height={props.height}
        className={props.className}
      />
    )
  }

  return (
    <SceneErrorBoundary
      fallback={(error, reset) => (
        <ModelFallback
          previewPath={props.preview}
          session={props.session}
          name={props.name ?? props.spec.title ?? '3D scene'}
          reason={`3D scene error: ${error.message}`}
          canRetry
          onRetry={reset}
          bare={props.bare}
          height={props.height}
          className={props.className}
        />
      )}
    >
      <Scene3DStageInner {...props} />
    </SceneErrorBoundary>
  )
}

export default Scene3DView
