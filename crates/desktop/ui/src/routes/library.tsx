import { createFileRoute } from '@tanstack/react-router'
import { UnifiedLibrary } from '@/components/library/UnifiedLibrary'

/** `/library`: unified Library view (token omnibox + multi-select type chips + dense list; secrets stay on `/secrets`). */
export const Route = createFileRoute('/library')({
  component: UnifiedLibrary,
})
