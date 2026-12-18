import { createFileRoute, useNavigate } from '@tanstack/react-router'
import { ChevronLeft } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  libraryBackTarget,
  libraryOriginSearch,
  type LibraryOriginSearch,
  useLibraryOrigin,
} from '@/components/library/origin'
import { useInsideTile } from '@/components/tiles/tile-context'
import { WebArchiveViewer } from '@/components/webarchive/WebArchiveViewer'

function WebArchivePage() {
  const { id } = Route.useParams()
  const navigate = useNavigate()
  const insideTile = useInsideTile()
  const libraryOrigin = useLibraryOrigin()

  const goBack = () => {
    const back = libraryOrigin ? libraryBackTarget(true) : { to: '/library' as const, search: { type: 'archive' } }
    void navigate(back)
  }

  return (
    <div className="flex h-full min-h-0 flex-col bg-page">
      {!insideTile && (
        <div className="flex h-10 shrink-0 items-center gap-2 border-b border-border-subtle bg-layer-1 px-3">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-7 gap-1 px-2 text-xs text-fg-secondary"
            onClick={goBack}
          >
            <ChevronLeft className="size-3.5" aria-hidden />
            Library
          </Button>
          <span className="text-xs text-fg-tertiary">Web archive</span>
        </div>
      )}
      <div className="min-h-0 flex-1">
        <WebArchiveViewer archiveId={id} onDeleted={goBack} />
      </div>
    </div>
  )
}

export const Route = createFileRoute('/archives/$id')({
  validateSearch: (s: Record<string, unknown>): LibraryOriginSearch => libraryOriginSearch(s),
  component: WebArchivePage,
})
