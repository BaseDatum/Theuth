// The chat card's "Disassembly" line for a shown executable: container, architecture and kind from `file_inspect`
// (one cached call, shared with the view). A probed name that does not parse draws nothing, leaving the file card.

import { useCallback, useMemo } from 'react'
import { useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { binaryClient, type CallTool } from './api'
import { useInspect } from './hooks'

/** `Disassembly · elf · x86-64 · shared library`, or nothing while unknown / when the file is not a binary. */
export function BinaryCardMeta({ session, path }: { session: string; path: string }) {
  const api = useApi()
  const supported = useQuerySupport(['session_call_tool'])
  const call = useCallback<CallTool>((name, args) => api.session_call_tool(session, name, args), [api, session])
  const client = useMemo(() => binaryClient(call, path), [call, path])
  const { data } = useInspect(session, client, supported)
  if (!data) return null
  return (
    <div className="truncate text-xs text-fg-secondary" data-binary-meta="">
      <span className="font-medium text-fg-accent">Disassembly</span> · {[data.container, data.arch, data.kind].filter(Boolean).join(' · ')}
    </div>
  )
}
