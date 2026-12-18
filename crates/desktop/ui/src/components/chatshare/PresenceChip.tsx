// 251 §2: who is viewing a shared chat and how many — the header chip (a labelled row behind the chevron on a narrow
// pane) and, on the phone, a compact count in `PhoneStatusLine` instead. Fed by `chat_share_presence` and
// `chatshare.presence@1`; nothing shows while the chat has no live link.

import { QueryClientContext } from '@tanstack/react-query'
import { Users } from 'lucide-react'
import { useContext } from 'react'
import { MenuRow } from '@/components/chat/HeaderMenu'
import { Badge } from '@/components/ui/badge'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { agoText } from '@/components/sources/origin'
import { useIsMobile } from '@/hooks/use-mobile'
import type { Mode } from '@/lib/header'
import { type ChatShareViewer, liveShares, namesText, presenceOf, useChatPresence, useChatShareSupported, useChatShares, viewersText } from './chatshare-wire'

/** The chip's words: `Ana viewing`, `Ana, Bob viewing`, `3 viewing`; `nobody viewing` at 0. */
export function presenceLabel(viewers: readonly ChatShareViewer[]): string {
  if (viewers.length === 0) return 'nobody viewing'
  return viewers.length <= 2 ? `${namesText(viewers)} viewing` : `${viewers.length} viewing`
}

export function PresenceChip({ session, mode }: { session: string; mode: Mode }) {
  const mobile = useIsMobile()
  const shares = liveShares(useChatShares(session).data)
  const presence = useChatPresence()
  if (mobile || shares.length === 0) return null
  const viewers = presenceOf(presence.data, session)
  if (mode === 'row') return <MenuRow icon={Users} label="Viewing" detail={viewers.length === 0 ? 'nobody' : namesText(viewers)} />
  return (
    <Popover>
      <PopoverTrigger asChild>
        <button type="button" data-chatshare-presence={viewers.length} aria-label={`Shared chat: ${viewersText(viewers.length)}`} className="shrink-0 rounded-full">
          <Badge variant="outline" className="max-w-56 justify-start gap-1 border-info-border text-info">
            <Users aria-hidden />
            <span className="truncate">{mode === 'full' ? presenceLabel(viewers) : viewers.length}</span>
          </Badge>
        </button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-64 p-3 text-sm">
        <ViewerList viewers={viewers} />
      </PopoverContent>
    </Popover>
  )
}

export function ViewerList({ viewers }: { viewers: readonly ChatShareViewer[] }) {
  const now = Date.now()
  return (
    <div className="flex flex-col gap-1.5">
      <span className="font-medium">{viewers.length === 0 ? 'Nobody is viewing right now' : `${viewersText(viewers.length)} now`}</span>
      <ul className="flex flex-col gap-1">
        {viewers.map((v) => (
          <li key={v.guest} className="flex items-center gap-2">
            <span className="min-w-0 flex-1 truncate">{v.name}</span>
            <span className="shrink-0 text-xs text-fg-tertiary">since {agoText(v.since_ms, now)}</span>
          </li>
        ))}
      </ul>
    </div>
  )
}

/** The phone's status line: guests viewing any shared chat; nothing while nobody is. */
export function PhonePresence() {
  // The status line may render outside an engine's query client (its own tests): nothing to count there.
  const qc = useContext(QueryClientContext)
  const supported = useChatShareSupported()
  return qc && supported ? <PhoneViewers /> : null
}

function PhoneViewers() {
  const presence = useChatPresence()
  const viewers = presenceOf(presence.data, null)
  if (viewers.length === 0) return null
  return (
    <span data-chatshare-presence={viewers.length} className="flex shrink-0 items-center gap-0.5 text-info" title={`${namesText(viewers)} viewing a shared chat`}>
      <Users className="size-2.5" aria-hidden />
      {viewers.length}
    </span>
  )
}
