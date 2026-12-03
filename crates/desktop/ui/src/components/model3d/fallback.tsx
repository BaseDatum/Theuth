/**
 * WebGL2 capability probe, context-loss fallback decision, and preview-PNG fallback view
 * (design 236 §6.2, §6.4). Shared by `Model3DView` (P2) and `Scene3DView` (P3).
 */

import { Box, RefreshCw } from 'lucide-react'
import { useState } from 'react'
import { useFileUrl } from '@/components/chat/Attachments'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

/** Design §6.4: drop to the preview PNG if the WebGL context is lost twice. */
export const MAX_CONTEXT_LOSSES = 2

export type FallbackReason =
  | 'no-webgl2'
  | 'context-lost'
  | 'external-refs'
  | 'parse-error'
  | 'load-error'

export interface FallbackDecisionInput {
  webgl2Supported: boolean
  contextLossCount: number
  error?: { reason: Exclude<FallbackReason, 'no-webgl2' | 'context-lost'>; message: string } | null
}

export interface FallbackDecision {
  fallback: boolean
  reason: FallbackReason | null
  message: string | null
  canRetry: boolean
}

/** Pure decision function for when to show the preview PNG fallback instead of the WebGL canvas. */
export function decideFallback(input: FallbackDecisionInput): FallbackDecision {
  if (!input.webgl2Supported) {
    return {
      fallback: true,
      reason: 'no-webgl2',
      message: 'WebGL2 is unavailable in this view — showing preview image.',
      canRetry: false,
    }
  }
  if (input.contextLossCount >= MAX_CONTEXT_LOSSES) {
    return {
      fallback: true,
      reason: 'context-lost',
      message: 'WebGL context was lost repeatedly — showing preview image.',
      canRetry: true,
    }
  }
  if (input.error) {
    return {
      fallback: true,
      reason: input.error.reason,
      message: input.error.message,
      canRetry: input.error.reason === 'load-error',
    }
  }
  return {
    fallback: false,
    reason: null,
    message: null,
    canRetry: false,
  }
}

let cachedWebGL2: boolean | null = null

/** Probe WebGL2 availability once and release the temporary probe context immediately. */
export function hasWebGL2(): boolean {
  if (cachedWebGL2 !== null) return cachedWebGL2
  if (typeof document === 'undefined' || typeof WebGL2RenderingContext === 'undefined') {
    cachedWebGL2 = false
    return false
  }
  try {
    const canvas = document.createElement('canvas')
    const gl = canvas.getContext('webgl2', { failIfMajorPerformanceCaveat: false })
    if (!gl) {
      cachedWebGL2 = false
      return false
    }
    gl.getExtension('WEBGL_lose_context')?.loseContext()
    cachedWebGL2 = true
    return true
  } catch {
    cachedWebGL2 = false
    return false
  }
}

/** Test hook to reset the memoized WebGL2 probe between unit tests. */
export function resetWebGL2ProbeCache(): void {
  cachedWebGL2 = null
}

export interface ModelFallbackProps {
  previewPath?: string | null
  session?: string
  name?: string
  reason: string
  canRetry?: boolean
  onRetry?: () => void
  bare?: boolean
  height?: number
  className?: string
}

function PreviewImage({ path, session, alt }: { path: string; session?: string; alt: string }) {
  const src = useFileUrl(path, session)
  const [broken, setBroken] = useState(false)

  if (src === null) {
    return <div className="h-40 w-40 animate-pulse rounded-lg bg-layer-2" />
  }
  if (src === '' || broken) {
    return (
      <div className="flex h-28 w-28 items-center justify-center rounded-xl bg-layer-2 text-fg-tertiary">
        <Box className="size-10" />
      </div>
    )
  }
  return (
    <img
      src={src}
      alt={alt}
      onError={() => setBroken(true)}
      className="max-h-full max-w-full rounded-lg object-contain"
    />
  )
}

/** Static preview PNG + one-line reason when WebGL2 is unavailable, lost, or failed to parse. */
export function ModelFallback({
  previewPath,
  session,
  name,
  reason,
  canRetry,
  onRetry,
  bare,
  height,
  className,
}: ModelFallbackProps) {
  return (
    <div
      role="region"
      aria-label={name ? `${name} 3D preview` : '3D model preview'}
      style={height ? { height } : undefined}
      className={cn(
        'flex min-h-[160px] w-full flex-col items-center justify-center gap-3 overflow-hidden bg-layer-1 p-4 text-center',
        !bare && 'rounded-xl border border-border-subtle',
        className,
      )}
    >
      <div className="flex min-h-0 flex-1 items-center justify-center overflow-hidden">
        {previewPath ? (
          <PreviewImage path={previewPath} session={session} alt={name ? `${name} preview` : '3D model preview'} />
        ) : (
          <div className="flex h-24 w-24 items-center justify-center rounded-xl bg-layer-2 text-fg-tertiary">
            <Box className="size-9" />
          </div>
        )}
      </div>
      <div className="flex max-w-md flex-wrap items-center justify-center gap-2 text-xs text-fg-secondary">
        <span>{reason}</span>
        {canRetry && onRetry && (
          <Button type="button" variant="outline" size="xs" onClick={onRetry}>
            <RefreshCw className="size-3" />
            Retry 3D
          </Button>
        )}
      </div>
    </div>
  )
}
