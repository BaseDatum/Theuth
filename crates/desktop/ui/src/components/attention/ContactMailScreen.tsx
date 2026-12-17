// T-25: the screen of a contact's drop (`contact_mail:<contact>:<id>`): the message, its files (Open · Save as…),
// Reply (a drop back into their Inbox), Hand to agent (a new chat with the message and its files) and Done.
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { save } from '@tauri-apps/plugin-dialog'
import { useState } from 'react'
import { ATTENTION_KEY } from '@/components/hud/queries'
import { errorText } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { fmtBytes } from '@/lib/files'
import { notify as toast } from '@/lib/notify'
import { openPath } from '@/lib/open-path'
import { useApi } from '@/lib/rpc'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { ContactCompose } from './ContactCompose'
import { CONTACT_MAIL_KEY, handToAgent, mailOf } from './contact-mail'
import { AskHeader, Body, SectionTitle, useResolved } from './shared'

export function ContactMailScreen({ item }: { item: AttentionItem }) {
  const api = useApi()
  const qc = useQueryClient()
  const navigate = useNavigate()
  const onResolved = useResolved(item)
  const ref = mailOf(item)
  const [replying, setReplying] = useState(false)
  const list = useQuery({ queryKey: CONTACT_MAIL_KEY, queryFn: () => api.contact_mail_list() })
  const mail = list.data?.find((m) => m.id === ref?.mail)
  const done = useMutation({
    mutationFn: (id: string) => api.contact_mail_dismiss(id),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: CONTACT_MAIL_KEY })
      void qc.invalidateQueries({ queryKey: ATTENTION_KEY })
      onResolved()
    },
    onError: (e) => toast(errorText(e)),
  })
  const hand = useMutation({
    mutationFn: () => (mail ? handToAgent(api, mail, crypto.randomUUID()) : Promise.reject(new Error('the drop is gone'))),
    onSuccess: (session) => void navigate({ to: '/c/$session', params: { session } }),
    onError: (e) => toast(errorText(e)),
  })
  return (
    <Body>
      <AskHeader item={item} title={item.title} lead={mail?.machine ? `from ${mail.contact} on ${mail.machine}` : undefined} />
      {list.isPending && <p className="text-sm text-fg-tertiary">Loading…</p>}
      {!list.isPending && !mail && <p className="text-sm text-fg-secondary">This drop is no longer in your Inbox.</p>}
      {mail && (
        <>
          {mail.text.trim() && <p className="text-sm whitespace-pre-wrap text-foreground">{mail.text}</p>}
          {mail.files.length > 0 && (
            <section className="flex flex-col gap-2">
              <SectionTitle>Files</SectionTitle>
              <ul className="flex flex-col gap-1.5">
                {mail.files.map((f) => (
                  <li key={f.id} className="flex flex-wrap items-center gap-2 text-sm">
                    <span className="min-w-0 truncate font-medium">{f.name}</span>
                    <span className="text-xs text-fg-tertiary">{f.size === null ? '' : fmtBytes(f.size)}</span>
                    {f.path ? (
                      <>
                        <Button size="xs" variant="outline" onClick={() => void openPath(f.path as string).catch((e: unknown) => toast(errorText(e)))}>
                          Open
                        </Button>
                        <Button
                          size="xs"
                          variant="outline"
                          onClick={() =>
                            void save({ defaultPath: f.name })
                              .then((dest) => (dest ? api.contact_file_export(f.holder, f.id, dest).then((p) => toast(`Saved ${p}`)) : undefined))
                              .catch((e: unknown) => toast(errorText(e)))
                          }
                        >
                          Save as…
                        </Button>
                      </>
                    ) : (
                      <span className="text-xs text-fg-tertiary">{f.error ?? 'receiving…'}</span>
                    )}
                  </li>
                ))}
              </ul>
            </section>
          )}
          <div className="flex flex-wrap items-center gap-1.5">
            <Button size="sm" variant="outline" onClick={() => setReplying((r) => !r)}>
              Reply
            </Button>
            <Button size="sm" variant="outline" disabled={hand.isPending} onClick={() => hand.mutate()}>
              Hand to agent
            </Button>
            <Button size="sm" className="ml-auto" disabled={done.isPending} onClick={() => done.mutate(mail.id)}>
              Done
            </Button>
          </div>
          {replying && <ContactCompose contact={mail.contact} placeholder={`Reply to ${mail.contact}…`} onSent={() => setReplying(false)} />}
        </>
      )}
    </Body>
  )
}
