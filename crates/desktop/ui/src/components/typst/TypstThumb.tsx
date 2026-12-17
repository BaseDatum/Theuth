// Design 250 §7: a `.typ` chat card without the engine's preview PNG or page count — the source compiled once
// (`typst_compile`, paged, unthemed; react-query shares the one compile between the slot and the meta line) and page 1
// drawn small.
import { useQuery } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import type { CompileOutput } from '@/lib/typst-types'
import { useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { TypstPage } from './TypstPage'

/** The paged compile of `source` (`undefined` while loading, without `typst_compile`, or with no source). */
function useTypstCompile(id: string, source: string | null): CompileOutput | undefined {
  const api = useApi()
  const can = useQuerySupport(['typst_compile'])
  return useQuery({
    enabled: can && !!source,
    queryKey: ['typst-compile', id],
    queryFn: () => api.typst_compile(source ?? '', 'paged'),
    staleTime: Infinity,
  }).data
}

/** Page 1 of the compiled `source`, else `fallback`. */
export function TypstThumb({ id, source, fallback, className }: { id: string; source: string | null; fallback: ReactNode; className?: string }) {
  const first = useTypstCompile(id, source)?.pages[0]
  if (!first) return fallback
  return (
    <div className={className}>
      <TypstPage page={first} maxWidth={56} className="shadow-none ring-0" />
    </div>
  )
}

/** `children` with the compiled page count (`null` until known). */
export function TypstPageCount({ id, source, children }: { id: string; source: string | null; children: (pages: number | null) => ReactNode }) {
  const out = useTypstCompile(id, source)
  return children(out?.ok ? out.pages.length : null)
}
