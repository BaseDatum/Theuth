import { libraryOriginSearch, libraryReturnSearch, type LibraryOriginSearch } from '@/components/library/origin'
import { withCapability } from '@/rpc/capabilities'
import { requirements } from '@/components/whiteboard/requirements'
import { createFileRoute } from '@tanstack/react-router'
import { WhiteboardView } from '@/components/whiteboard/WhiteboardView'

/** `/whiteboards/$id` (218): one whiteboard; `$id` is the DocId, `?session` the chat bound beside it. */
export const Route = createFileRoute('/whiteboards_/$id')({
  validateSearch: (s: Record<string, unknown>): { session?: string } & LibraryOriginSearch => ({
    session: typeof s.session === 'string' ? s.session : undefined,
    ...libraryOriginSearch(s),
  }),
  component: withCapability(Page, requirements),
})

function Page() {
  const { id } = Route.useParams()
  const { session, from } = Route.useSearch()
  const navigate = Route.useNavigate()
  return (
    <WhiteboardView
      doc={id}
      session={session ?? null}
      onSession={(s: string | null) => void navigate({ search: (prev) => ({ ...prev, session: s ?? undefined }), replace: true })}
      // Opened from the full Library: closing returns there with its chips and search; otherwise the boards list.
      onClose={() => void (from ? navigate({ to: '/library', search: libraryReturnSearch() }) : navigate({ to: '/whiteboards' }))}
    />
  )
}
