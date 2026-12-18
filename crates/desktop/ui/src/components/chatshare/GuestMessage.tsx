// 251 §5: what a shared-link guest wrote, in the owner's transcript ("Ana · guest", on the guest's side), and the line
// on an approval a guest turn raised ("asked while answering Ana"). Both read the wire-additive `ChatGuest` fields.

import { Link2 } from 'lucide-react'
import { formatAt, fullAt } from '@/lib/time'
import { type ChatGuest, requestedBy } from './chatshare-wire'

export function GuestMessage({ guest, text, at }: { guest: ChatGuest; text: string; at?: number }) {
  return (
    <div data-chatshare-guest={guest.guest} className="flex w-full flex-col items-start gap-1">
      <span className="flex items-center gap-1.5 px-1 text-xs text-fg-secondary">
        <span className="max-w-48 truncate font-medium text-foreground">{guest.name}</span>
        <span className="rounded-full border border-info-border bg-info-bg px-1.5 text-[11px] leading-4 text-info">guest</span>
        {at !== undefined && (
          <time className="text-fg-tertiary" title={fullAt(at)}>
            {formatAt(at)}
          </time>
        )}
      </span>
      <div className="max-w-[85%] rounded-[22px] border border-border-subtle bg-layer-1 px-4 py-2.5 whitespace-pre-wrap break-words md:max-w-[70%]">{text}</div>
    </div>
  )
}

/** `asked while answering Ana (shared link)` under an approval's title; nothing for the owner's own turns. */
export function GuestAskedLine({ approval }: { approval: unknown }) {
  const by = requestedBy(approval)
  if (!by) return null
  return (
    <div data-chatshare-asked-by={by.guest} className="mt-0.5 flex items-center gap-1 text-xs text-fg-secondary">
      <Link2 className="size-3 shrink-0" aria-hidden />
      <span>
        asked while answering <span className="font-medium text-foreground">{by.name}</span> (shared link)
      </span>
    </div>
  )
}
