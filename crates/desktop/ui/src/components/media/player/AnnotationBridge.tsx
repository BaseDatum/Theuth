import { lazy, Suspense } from 'react'
import { MessageSquarePlus, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import type { MediaNote as ImageMediaNote } from '@/components/media/image/types'
import { formatTimeMs, type MediaNote } from './types'

// Lazy-load Lane C's Annotorious-backed AnnotationLayer so Annotorious CSS/JS only loads when annotating a paused frame.
const LazyAnnotationLayer = lazy(() =>
  import('@/components/media/image/AnnotationLayer').then((m) => ({ default: m.AnnotationLayer })),
)

export interface AnnotationBridgeProps {
  cardId: string
  session?: string
  tMs: number
  frameDataUrl: string | null
  frameWidth?: number
  frameHeight?: number
  notes: readonly MediaNote[]
  onNotesChange: (nextNotes: MediaNote[]) => void
  onClose: () => void
}

function toImageNotes(notes: readonly MediaNote[]): ImageMediaNote[] {
  return notes.map((n) => ({
    id: n.id,
    card: n.card,
    t_ms: n.t_ms,
    target: {
      selector:
        n.target.selector.type === 'SvgSelector'
          ? { type: 'SvgSelector', value: n.target.selector.value }
          : {
              type: 'FragmentSelector',
              conformsTo: 'http://www.w3.org/TR/media-frags/',
              value: n.target.selector.value,
            },
      normalized: true,
    },
    body: {
      text: n.body.text,
      ...(n.body.tags ? { tags: n.body.tags } : {}),
    },
    author: n.author,
    created: n.created,
  }))
}

/**
 * Paused-frame annotation overlay that delegates to Lane C's `AnnotationLayer`
 * (`components/media/image/AnnotationLayer`) anchored at the paused frame's `t_ms`.
 */
export function AnnotationBridge({
  cardId,
  session,
  tMs,
  frameDataUrl,
  frameWidth,
  frameHeight,
  notes,
  onNotesChange,
  onClose,
}: AnnotationBridgeProps) {
  return (
    <div
      className="absolute inset-0 z-20 flex flex-col overflow-hidden bg-[var(--bg-page)]/96 backdrop-blur-xs"
      onClick={(e) => e.stopPropagation()}
    >
      <div className="flex shrink-0 items-center justify-between border-b border-[var(--border-subtle)] bg-[var(--bg-layer-1)] px-2.5 py-1.5 text-xs text-[var(--fg-primary)]">
        <span className="flex items-center gap-1.5 font-medium">
          <MessageSquarePlus className="size-3.5 text-[var(--fg-accent)]" />
          Annotate paused frame @ {formatTimeMs(tMs, true)}
        </span>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label="Close annotation layer"
          onClick={onClose}
        >
          <X className="size-3.5" />
        </Button>
      </div>

      <div className="min-h-0 flex-1 overflow-auto p-2">
        {frameDataUrl ? (
          <Suspense
            fallback={
              <div className="flex h-full min-h-32 items-center justify-center text-xs text-[var(--fg-tertiary)]">
                Loading annotation tools…
              </div>
            }
          >
            <LazyAnnotationLayer
              card={cardId}
              session={session}
              tMs={Math.round(tMs)}
              src={frameDataUrl}
              alt={`Paused frame at ${formatTimeMs(tMs, true)}`}
              naturalWidth={frameWidth}
              naturalHeight={frameHeight}
              notes={toImageNotes(notes)}
              onNotesChange={(updated) => onNotesChange(updated as unknown as MediaNote[])}
              compact
              showSendButton
              defaultTool="rectangle"
              className="mx-auto max-h-full"
              imageClassName="max-h-[260px] w-full object-contain"
            />
          </Suspense>
        ) : (
          <div className="flex h-full min-h-32 items-center justify-center text-xs text-[var(--fg-secondary)]">
            Pause on a loaded video frame to annotate it.
          </div>
        )}
      </div>
    </div>
  )
}
