// Design 250 §7: a `.typ` chat card's page-1 thumbnail when the record carries no preview PNG — the source compiled
// once (`typst_compile`, paged, unthemed; the engine caches by key) and page 1 drawn small.
import { useQuery } from '@tanstack/react-query'
import type { CompileOutput } from '@/lib/typst-types'
import { useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { TypstPage } from './TypstPage'

/** The paged compile of `source` (`undefined` while loading, without `typst_compile`, or with no source). */
export function useTypstCompile(id: string, source: string | null): CompileOutput | undefined {
  const api = useApi()
  const can = useQuerySupport(['typst_compile'])
  return useQuery({
    enabled: can && !!source,
    queryKey: ['typst-compile', id],
    queryFn: () => api.typst_compile(source ?? '', 'paged'),
    staleTime: Infinity,
  }).data
}

export function TypstThumb({ output, className }: { output: CompileOutput; className?: string }) {
  const first = output.pages[0]
  if (!first) return null
  return (
    <div className={className}>
      <TypstPage page={first} maxWidth={56} className="shadow-none ring-0" />
    </div>
  )
}
