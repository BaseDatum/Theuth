import { useMutation } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { titleAfter } from '@/components/notes/title'
import type { EngineProvider } from '@/lib/doc/provider'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import { on } from '@/store/sessions'

/**
 * The note's title as the provider knows it (59 §7.3): `meta` lands with `doc_open`; a rename — this page's, the
 * list row's, another device's — arrives as `DocumentChanged` on the bus, not on the document stream, so the page
 * follows that too. The local rename result sets it first so the bar never flickers back.
 */
function useTitle(provider: EngineProvider | null): [string, (t: string) => void] {
  const [title, setTitle] = useState(provider?.meta?.title ?? '')
  useEffect(() => {
    if (!provider) return
    setTitle(provider.meta?.title ?? '')
    const offStatus = provider.onStatus(() => setTitle(provider.meta?.title ?? ''))
    const offChanged = on('document.changed@1', 'DocumentChanged', (e) => {
      const t = titleAfter(provider, e)
      if (t !== null) setTitle(t)
    })
    return () => {
      offStatus()
      offChanged()
    }
  }, [provider])
  return [
    title,
    (t) => {
      if (provider?.meta) provider.meta.title = t
      setTitle(t)
    },
  ]
}

/**
 * 157 D5: the title as the provider knows it, with its rename (`doc_rename`; the local result sets it first so the
 * bar never flickers back). The note page's bar and the notebook pane's header share it.
 */
export function useNoteTitle(id: string, provider: EngineProvider | null): [string, (t: string) => void] {
  const api = useApi()
  const [title, setTitle] = useTitle(provider)
  const rename = useMutation({
    mutationFn: (t: string) => api.doc_rename(id, t),
    onSuccess: (_, t) => setTitle(t),
    onError: (e) => toast.error(e.message),
  })
  return [title, (t) => t !== title && rename.mutate(t)]
}
