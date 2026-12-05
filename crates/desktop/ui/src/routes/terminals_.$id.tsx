import { libraryOriginSearch, type LibraryOriginSearch } from '@/components/library/origin'
import { createFileRoute } from '@tanstack/react-router'
import { TerminalHistoryViewer } from '@/components/cloud/TerminalHistoryViewer'

/** `/terminals/$id`: durable terminal history viewer (design 234 §3.5). */
export const Route = createFileRoute('/terminals_/$id')({
  validateSearch: (s: Record<string, unknown>): LibraryOriginSearch => libraryOriginSearch(s),
  component: Page,
})

function Page() {
  const { id } = Route.useParams()
  return <TerminalHistoryViewer key={id} id={id} />
}
