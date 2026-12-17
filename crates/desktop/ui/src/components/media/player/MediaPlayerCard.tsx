import { Suspense, lazy } from 'react'
import type { Artifact } from '@/rpc/bindings/method.artifact.output'
import { classifyMediaArtifact, extractMediaMeta, formatTimeMs, type MediaMeta } from './types'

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
  if (extractMediaMeta(artifact, meta).inline_playback === false) {
    return <MediaInfoCard artifact={artifact} meta={meta} kind={mediaKind} className={className} />
  }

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

function fmtBytes(n: number): string {
  if (n < 1024) return `${n} B`
  const units = ['kB', 'MB', 'GB', 'TB']
  let v = n / 1024
  let i = 0
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i += 1
  }
  return `${v.toFixed(1)} ${units[i]}`
}

/** Metadata-only card for containers the web view cannot play (MKV, AVI, ASF/WMV/WMA). */
function MediaInfoCard({
  artifact,
  meta,
  kind,
  className,
}: {
  artifact: Artifact
  meta?: Partial<MediaMeta>
  kind: 'video' | 'audio'
  className?: string
}) {
  const m = extractMediaMeta(artifact, meta)
  const facts: string[] = [kind === 'video' ? 'Video' : 'Audio', fmtBytes(m.bytes)]
  if (m.duration_ms != null) facts.push(formatTimeMs(m.duration_ms))
  if (m.width && m.height) facts.push(`${m.width}×${m.height}`)
  if (m.fps) facts.push(`${m.fps} fps`)
  if (m.sample_rate) facts.push(`${m.sample_rate} Hz`)
  if (m.channels) facts.push(`${m.channels} ch`)
  return (
    <div
      className={`flex w-full flex-col gap-1 rounded-xl bg-[var(--bg-layer-2)] px-4 py-3 ${className ?? ''}`}
      data-testid="media-info-card"
    >
      <div className="truncate text-sm text-[var(--fg-primary)]">{artifact.name}</div>
      <div className="text-xs text-[var(--fg-secondary)]">{facts.join(' · ')}</div>
      <div className="text-xs text-[var(--fg-tertiary)]">
        {m.playback_note ?? 'No inline playback for this format; metadata only.'}
      </div>
    </div>
  )
}
