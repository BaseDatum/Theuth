import { createFileRoute } from '@tanstack/react-router'
import { validateLibrarySearch } from '@/components/library/origin'
import { UnifiedLibrary } from '@/components/library/UnifiedLibrary'

/** `/library`: unified Library view (token omnibox + multi-select type chips + dense list; secrets stay on `/secrets`). */
export const Route = createFileRoute('/library')({
  // `?q=&sort=`: the filter Back from an opened item restores; `?type=`: a type chip to start with (see `components/library/origin`).
  validateSearch: validateLibrarySearch,
  component: UnifiedLibrary,
})
