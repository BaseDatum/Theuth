import { createFileRoute } from '@tanstack/react-router'
import { TerminalHistoryViewer } from '@/components/cloud/TerminalHistoryViewer'

/** `/terminals/$id`: durable terminal history viewer (design 234 §3.5). */
export const Route = createFileRoute('/terminals_/$id')({
  component: Page,
})

function Page() {
  const { id } = Route.useParams()
  return <TerminalHistoryViewer key={id} id={id} />
}
