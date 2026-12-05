import { createFileRoute, redirect } from '@tanstack/react-router'
import { ARTIFACTS_LIBRARY } from '@/components/library/origin'

/**
 * `/artifacts` is retired as a list: the Library with its Artifacts chip is the list. Old links, bookmarks and page windows
 * land there; an old `?q=` name filter becomes the Library's text query. (`/artifacts/$callId` is still the viewer.)
 */
export const Route = createFileRoute('/artifacts/')({
  validateSearch: (s: Record<string, unknown>): { q?: string } => (typeof s.q === 'string' && s.q !== '' ? { q: s.q } : {}),
  beforeLoad: ({ search }) => {
    throw redirect({ to: ARTIFACTS_LIBRARY.to, search: { ...ARTIFACTS_LIBRARY.search, ...search }, replace: true })
  },
})
