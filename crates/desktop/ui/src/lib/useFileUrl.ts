import { useEffect, useState } from 'react'
import { pin, resolveFile, unpin } from '@/lib/files'
import { useApi } from '@/lib/rpc'
import { useEngines } from '@/link/engines'

/** A URL for an engine path via `resolveFile` (31 §9): immediate on macOS local; elsewhere `null` until the bytes arrive, `''` on failure.
 * `session` names a private owner (`privateOwner`, 51 §4.2): always over RPC, never `asset://`. */
export function useFileUrl(path: string, session?: string): string | null {
  const api = useApi()
  const active = useEngines((s) => s.active)
  // The local case is synchronous, so the first paint already has the URL; the RPC case is pinned below, so an LRU
  // eviction cannot revoke it before the effect's <img> commits (the rail mounts more thumbs than the cache holds).
  const [src, setSrc] = useState<string | null>(() => {
    const r = resolveFile(api, path, active, session)
    return typeof r === 'string' ? r : null
  })
  useEffect(() => {
    const r = resolveFile(api, path, active, session)
    if (typeof r === 'string') {
      setSrc(r)
      return
    }
    let live = true
    setSrc(null)
    // Held until unmount: an LRU eviction cannot revoke the URL out from under the mounted <img>.
    pin(path)
    r.then(
      (url) => live && setSrc(url),
      () => live && setSrc(''),
    )
    return () => {
      live = false
      unpin(path)
    }
  }, [api, path, active, session])
  return src
}
