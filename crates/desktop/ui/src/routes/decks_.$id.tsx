import { libraryOriginSearch, type LibraryOriginSearch } from '@/components/library/origin'
import { createFileRoute, useLocation } from '@tanstack/react-router'
import { DeckView } from '@/components/decks/DeckView'
import { requirements } from '@/components/decks/requirements'
import { withCapability } from '@/rpc/capabilities'

/** `/decks/$id`: full-page collaborative Deck view with optional `?section`, `?snapshot`, or `#<section>`. */
export const Route = createFileRoute('/decks_/$id')({
  validateSearch: (s: Record<string, unknown>): { section?: string; snapshot?: string } & LibraryOriginSearch => ({
    ...libraryOriginSearch(s),
    section: typeof s.section === 'string' ? s.section : undefined,
    snapshot: typeof s.snapshot === 'string' ? s.snapshot : undefined,
  }),
  component: withCapability(Page, requirements),
})

function Page() {
  const { id } = Route.useParams()
  const { section, snapshot } = Route.useSearch()
  const hash = useLocation({ select: (l) => l.hash })
  const rawHash = hash ? hash.replace(/^#/, '') : ''
  let hashSection: string | undefined
  if (rawHash) {
    try {
      hashSection = decodeURIComponent(rawHash)
    } catch {
      hashSection = rawHash
    }
  }
  return <DeckView key={id} deckId={id} section={section} hashSection={hashSection} snapshotId={snapshot} />
}
