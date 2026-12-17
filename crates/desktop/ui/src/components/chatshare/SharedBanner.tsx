// 251 §0: the line over a chat that has a live link — "Shared · interact · 2 viewers · Stop sharing". Links opens the
// share dialog (this chat's links, a new one); Stop sharing ends every link of the chat at once, no confirmation (210).

import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Link2 } from 'lucide-react'
import { useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { queryKeys } from '@/lib/rpc'
import { ShareChatDialog } from './ShareChatDialog'
import { bannerText, chatShareKeys, liveShares, presenceOf, useChatPresence, useChatShareApi, useChatShares } from './chatshare-wire'
import { useSessionField } from '@/store/sessions'

export function SharedBanner({ session }: { session: string }) {
  const title = useSessionField(session, 'title') || 'this chat'
  const api = useChatShareApi()
  const qc = useQueryClient()
  const shares = liveShares(useChatShares(session).data)
  const presence = useChatPresence()
  const [open, setOpen] = useState(false)
  const stop = useMutation({
    mutationFn: () => api.chat_share_revoke(`session:${session}`),
    onSuccess: (ended) => {
      void qc.invalidateQueries({ queryKey: chatShareKeys.all })
      void qc.invalidateQueries({ queryKey: queryKeys.sharing })
      toast.message(ended.length === 1 ? 'Stopped sharing this chat' : `Stopped ${ended.length} links to this chat`)
    },
    onError: (e) => toast.error(e instanceof Error ? e.message : String(e)),
  })
  if (shares.length === 0) return null
  const viewers = presenceOf(presence.data, session).length
  return (
    <div data-chatshare-banner="" className="mx-auto flex w-full shrink-0 items-center gap-3 px-4 py-1 text-xs md:max-w-[768px]">
      <span role="status" className="flex min-w-0 flex-1 items-center gap-1.5 text-info">
        <Link2 className="size-3.5 shrink-0" aria-hidden />
        <span className="truncate">{bannerText(shares, viewers)}</span>
      </span>
      <button type="button" className="relative shrink-0 underline underline-offset-2 hover:text-foreground" onClick={() => setOpen(true)}>
        <span aria-hidden className="absolute -inset-x-1 top-1/2 h-9 -translate-y-1/2 pointer-fine:hidden" />
        Links
      </button>
      <button type="button" disabled={stop.isPending} className="relative shrink-0 font-medium text-danger underline underline-offset-2 disabled:opacity-50" onClick={() => stop.mutate()}>
        <span aria-hidden className="absolute -inset-x-1 top-1/2 h-9 -translate-y-1/2 pointer-fine:hidden" />
        Stop sharing
      </button>
      <ShareChatDialog session={session} title={title} open={open} onOpenChange={setOpen} />
    </div>
  )
}
