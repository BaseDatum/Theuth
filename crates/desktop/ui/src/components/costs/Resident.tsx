// 160 R2: the costs page is resident once first visited. It mounts lazily on the first visit to `/costs` and stays
// mounted when you leave, laid out off-screen at the real width (hidden, inert, frozen), so returning to `/costs` only
// flips its visibility without paying Recharts mount cost again.
// The `/costs` route renders nothing under this host; a popped-out window (no host) renders the page itself.

import { useRouterState } from '@tanstack/react-router'
import { createContext, lazy, Suspense, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { type CostsSearch, validateCostsSearch } from '@/lib/costs/search'
import { cn } from '@/lib/utils'
import { CostsVisibleCtx } from './ui'

const CostsPage = lazy(() => import('./CostsPage').then((m) => ({ default: m.CostsPage })))

/** `true` under the shell's resident host: the `/costs` route component then renders nothing. */
export const ResidentCtx = createContext(false)

export function CostsResident() {
  const location = useRouterState({ select: (s) => s.location })
  const here = location.pathname === '/costs'
  const key = here ? JSON.stringify(location.search) : null
  // The page shows the last /costs view while away (it is hidden and frozen then).
  const [last, setLast] = useState<{ key: string; search: CostsSearch } | null>(null)
  const search = useMemo(() => (key !== null ? validateCostsSearch(JSON.parse(key)) : (last?.search ?? {})), [key, last])
  useEffect(() => {
    if (key !== null && key !== last?.key) setLast({ key, search })
  }, [key, last, search])
  const [visited, setVisited] = useState(here)
  useEffect(() => {
    if (here && !visited) setVisited(true)
  }, [here, visited])
  // Hidden, its width is pinned to what it last was (`right: auto`), so the column resizing under it (a sidebar toggle or
  // drag, a split) never re-lays out the page or fires its charts' resize observers; on /costs it takes the column again.
  const box = useRef<HTMLDivElement>(null)
  const mounted = visited || here
  useLayoutEffect(() => {
    const el = box.current
    if (!el) return
    if (here) {
      el.style.width = ''
      el.style.right = ''
    } else if (!el.style.width) {
      el.style.width = `${el.clientWidth}px`
      el.style.right = 'auto'
    }
  }, [here, mounted])
  if (!mounted) return null
  return (
    <div
      ref={box}
      // Laid out at the column's size; showing it changes only non-inherited properties (opacity, z-order) and `inert`,
      // so the browser does not restyle the page's thousands of nodes. Hidden: inert (no focus, no pointer, out of the
      // accessibility tree), transparent and at a frozen width (above).
      className={cn('absolute inset-0 flex flex-col overflow-hidden [contain:strict]', !here && '-z-10 opacity-0')}
      inert={!here}
    >
      <CostsVisibleCtx value={here}>
        <Suspense fallback={null}>
          <CostsPage search={search} visible={here} />
        </Suspense>
      </CostsVisibleCtx>
    </div>
  )
}
