// T-25: compose a drop into a contact's Inbox (`contact_send`): a message, files from this machine, or both. No chat
// session on either side. Used on a contact's card (Settings › Contacts) and as Reply on a `contact_mail` item.
import { open as pickFiles } from '@tauri-apps/plugin-dialog'
import { useMutation } from '@tanstack/react-query'
import { Paperclip, Send, X } from 'lucide-react'
import { useState } from 'react'
import { errorText } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Textarea } from '@/components/ui/textarea'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import { sendDrop, sentLine } from './contact-mail'

const basename = (p: string) => p.split(/[\\/]/).pop() ?? p

export function ContactCompose({ contact, placeholder, onSent }: { contact: string; placeholder?: string; onSent?: () => void }) {
  const api = useApi()
  const [text, setText] = useState('')
  const [files, setFiles] = useState<string[]>([])
  const send = useMutation({
    mutationFn: () => sendDrop(api, contact, text, files),
    onSuccess: (sent) => {
      setText('')
      setFiles([])
      toast(sentLine(contact, sent))
      onSent?.()
    },
  })
  const empty = !text.trim() && files.length === 0
  return (
    <form
      className="flex flex-col gap-2"
      aria-label={`Send to ${contact}'s Inbox`}
      onSubmit={(e) => {
        e.preventDefault()
        if (!empty) send.mutate()
      }}
    >
      <Textarea value={text} onChange={(e) => setText(e.target.value)} placeholder={placeholder ?? `A note for ${contact}'s Inbox…`} aria-label="Message" rows={3} disabled={send.isPending} />
      <div className="flex flex-wrap items-center gap-1.5">
        {files.map((p) => (
          <span key={p} title={p} className="inline-flex max-w-full items-center gap-1 rounded-full border border-border-subtle bg-layer-2 py-0.5 pr-1 pl-2 text-[11.5px]">
            <Paperclip className="size-3 shrink-0" aria-hidden="true" />
            <span className="truncate">{basename(p)}</span>
            <button type="button" className="rounded-full p-0.5 hover:bg-layer-3" aria-label={`Remove ${basename(p)}`} disabled={send.isPending} onClick={() => setFiles(files.filter((f) => f !== p))}>
              <X className="size-3" aria-hidden="true" />
            </button>
          </span>
        ))}
        <Button
          type="button"
          variant="ghost"
          size="xs"
          disabled={send.isPending}
          onClick={() =>
            void pickFiles({ multiple: true }).then(
              (picked) => {
                if (picked?.length) setFiles([...new Set([...files, ...picked])])
              },
              (e: unknown) => toast(errorText(e)),
            )
          }
        >
          <Paperclip aria-hidden="true" /> Attach files
        </Button>
        <Button type="submit" size="xs" className="ml-auto" disabled={empty || send.isPending}>
          <Send aria-hidden="true" /> {send.isPending ? 'Sending…' : 'Send'}
        </Button>
      </div>
      {send.isError && <p className="text-xs text-danger">{errorText(send.error)}</p>}
    </form>
  )
}
