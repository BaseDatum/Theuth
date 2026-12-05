import { chatName } from '@/lib/attach'
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"

/** 72 §2: the nil session note exports are recorded under — no chat owns them. */
const EXPORT_SESSION = '00000000-0000-0000-0000-000000000000'
const EXPORTS = 'Exports'

/** The session's name (`chatName`), "Exports" for note exports, or "Unknown chat" when the list does not know it (a deleted or foreign session). */
export function sessionLabel(id: string, sessions: SessionSummary[] | undefined): string {
  if (id === EXPORT_SESSION) return EXPORTS
  const s = sessions?.find((x) => x.id === id)
  return s ? chatName(s) : 'Unknown chat'
}
