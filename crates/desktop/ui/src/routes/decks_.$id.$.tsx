import { createFileRoute, useLocation } from '@tanstack/react-router'
import { DeckView } from '@/components/decks/DeckView'
import { requirements } from '@/components/decks/requirements'
import { libraryOriginSearch, type LibraryOriginSearch } from '@/components/library/origin'
import { parseDeckSubpathAnchor } from '@/lib/deep-links'
import { withCapability } from '@/rpc/capabilities'

/**
 * `/decks/$id/$`: handles 249 §9.3 front-page sub-path deep links:
 * - `/decks/<deck>/editions/<n>`
 * - `/decks/<deck>/stories/<st-id>[@<n>]`
 * - `/decks/<deck>/items/<it-id>`
 */
export const Route = createFileRoute('/decks_/$id/$')({
  validateSearch: (s: Record<string, unknown>): { section?: string; snapshot?: string } & LibraryOriginSearch => ({
    ...libraryOriginSearch(s),
    section: typeof s.section === 'string' ? s.section : undefined,
    snapshot: typeof s.snapshot === 'string' ? s.snapshot : undefined,
  }),
  component: withCapability(Page, requirements),
})

function Page() {
  const { id, _splat } = Route.useParams()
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

  const splatParts = (_splat ?? '').split('/').filter(Boolean)
  const frontpageAnchor =
    splatParts.length === 2 && splatParts[0] && splatParts[1]
      ? parseDeckSubpathAnchor(splatParts[0], splatParts[1])
      : null

  return (
    <DeckView
      key={id}
      deckId={id}
      section={section}
      hashSection={hashSection}
      snapshotId={snapshot}
      frontpageAnchor={frontpageAnchor}
    />
  )
}
