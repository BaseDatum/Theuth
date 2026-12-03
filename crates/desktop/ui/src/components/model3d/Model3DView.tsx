/**
 * Public entry point for the 3D model viewer (design 236 §6.2–§6.3, contract §10).
 *
 * Intentionally has ZERO static imports from `three`, `@react-three/fiber`, or `@react-three/drei`:
 * the 3D chunk is fetched dynamically via `React.lazy` only when a model is rendered AND WebGL2 is
 * supported. If WebGL2 is unavailable or rendering fails, it falls back directly to the preview PNG.
 */

import { Component, type ErrorInfo, type ReactNode, Suspense, lazy, useState } from 'react'
import { cn } from '@/lib/utils'
import type { ViewPreset } from './camera'
import { ModelFallback, decideFallback, hasWebGL2 } from './fallback'
import { modelPreviewSidecar } from './rpc'

const LazyModel3DStage = lazy(() => import('./Model3DStage'))

export interface Model3DViewProps {
  artifact: string
  view?: ViewPreset
  height?: number
  wireframe?: boolean
  measure?: boolean
  bare?: boolean
  /** Optional preview PNG sidecar path (from `Artifact.preview`). */
  preview?: string | null
  /** Optional private session owner (from `privateOwner(a.session)`). */
  session?: string
  /** Optional human-readable model name. */
  name?: string
  /** Optional caption shown under the stage. */
  caption?: string
  className?: string
}

interface BoundaryProps {
  fallback: (error: Error, reset: () => void) => ReactNode
  children: ReactNode
}

interface BoundaryState {
  error: Error | null
}

class ModelErrorBoundary extends Component<BoundaryProps, BoundaryState> {
  state: BoundaryState = { error: null }

  static getDerivedStateFromError(error: Error): BoundaryState {
    return { error }
  }

  componentDidCatch(_error: Error, _info: ErrorInfo): void {
    // Surfaced via the fallback card; no unhandled crash.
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

export function Model3DView(props: Model3DViewProps) {
  const [webgl2] = useState(() => hasWebGL2())
  const previewPath = props.preview ?? modelPreviewSidecar(props.artifact)

  const preflight = decideFallback({
    webgl2Supported: webgl2,
    contextLossCount: 0,
  })

  if (preflight.fallback && preflight.message) {
    return (
      <ModelFallback
        previewPath={previewPath}
        session={props.session}
        name={props.name}
        reason={preflight.message}
        canRetry={false}
        bare={props.bare}
        height={props.height}
        className={props.className}
      />
    )
  }

  return (
    <ModelErrorBoundary
      fallback={(error, reset) => (
        <ModelFallback
          previewPath={previewPath}
          session={props.session}
          name={props.name}
          reason={`3D viewer error: ${error.message}`}
          canRetry
          onRetry={reset}
          bare={props.bare}
          height={props.height}
          className={props.className}
        />
      )}
    >
      <Suspense
        fallback={
          <div
            style={props.height ? { height: props.height } : undefined}
            className={cn(
              'flex min-h-[240px] w-full animate-pulse items-center justify-center bg-layer-1 text-xs text-fg-tertiary',
              !props.bare && 'rounded-xl border border-border-subtle',
              !props.height && 'h-full',
              props.className,
            )}
          >
            Loading 3D viewer…
          </div>
        }
      >
        <LazyModel3DStage {...props} />
      </Suspense>
    </ModelErrorBoundary>
  )
}
