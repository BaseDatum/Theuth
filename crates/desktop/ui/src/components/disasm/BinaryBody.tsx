// The disassembly view bound to a session: its `file_*` calls go through `session_call_tool` (the engine's own
// tools, as the agent calls them). Loaded lazily by the artifact viewer and the file tile.

import { type ReactNode, useCallback } from 'react'
import { useApi } from '@/lib/rpc'
import { Unavailable, useQuerySupport } from '@/rpc/capabilities'
import type { CallTool } from './api'
import { DisasmView } from './DisasmView'

export function BinaryBody({ session, path, probe, fallback, className }: { session: string; path: string; probe?: boolean; fallback?: ReactNode; className?: string }) {
  const api = useApi()
  const supported = useQuerySupport(['session_call_tool'])
  const call = useCallback<CallTool>((name, args) => api.session_call_tool(session, name, args), [api, session])
  if (!supported) return <>{fallback ?? <Unavailable />}</>
  return <DisasmView call={call} scope={session} path={path} probe={probe} fallback={fallback} className={className} />
}
