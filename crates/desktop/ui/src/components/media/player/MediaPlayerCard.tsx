import { Suspense, lazy } from 'react'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { classifyMediaArtifact, type MediaMeta } from './types'

const LazyVideoCard = lazy(() => import('./VideoCard').then((m) => ({ default: m.VideoCard })))
const LazyAudioCard = lazy(() => import('./AudioCard').then((m) => ({ default: m.AudioCard })))

export interface MediaPlayerCardProps {
  artifact: Artifact
  meta?: Partial<MediaMeta>
  compact?: boolean
  fill?: boolean
  className?: string
}

/** Lazy-loaded video/audio renderer chosen by ArtifactCard and Viewer hooks. */
export function MediaPlayerCard({ artifact, meta, compact = false, fill = false, className }: MediaPlayerCardProps) {
  const mediaKind = meta?.kind === 'video' || meta?.kind === 'audio' ? meta.kind : classifyMediaArtifact(artifact)
  if (!mediaKind) return null

  const fallback = (
    <div
      className={
        mediaKind === 'video'
          ? 'aspect-video max-h-[340px] w-full animate-pulse rounded-xl bg-[var(--bg-layer-2)]'
          : 'h-24 w-full animate-pulse rounded-xl bg-[var(--bg-layer-2)]'
      }
    />
  )

  return (
    <Suspense fallback={fallback}>
      {mediaKind === 'video' ? (
        <LazyVideoCard artifact={artifact} meta={meta} compact={compact} fill={fill} className={className} />
      ) : (
        <LazyAudioCard artifact={artifact} meta={meta} compact={compact} fill={fill} className={className} />
      )}
    </Suspense>
  )
}
