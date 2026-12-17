// 251 §2: the live links of one chat (the share dialog) or of every chat (Settings › Sharing). Stop is never behind a
// confirmation (210); Copy link re-reveals the URL (`chat_share_link`), never the key; New key mints one and shows it
// once, which also reopens a share locked by wrong keys.

import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { Eye, KeyRound, Link2, MessageSquare, MessagesSquare, Users } from 'lucide-react'
import { useState } from 'react'
import { Section } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { CopyButton } from '@/components/ui/copy-button'
import { chatName } from '@/lib/attach'
import { copyToClipboard } from '@/lib/code-copy'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { CEILING_LABEL, type ChatShare, chatShareKeys, expiresText, liveShares, presenceOf, useChatPresence, useChatShareApi, useChatShares, viewersText } from './chatshare-wire'

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** One row's muted detail: mode (and ceiling), key, expiry, viewers, the note. */
export function shareDetail(s: ChatShare, viewers: number, now: number = Date.now()): string {
  return [
    s.mode === 'interact' ? `interact · ${CEILING_LABEL[s.ceiling ?? 'read_only'].toLowerCase()}` : 'observe',
    s.key_required ? 'key' : 'no key',
    `expires ${expiresText(s.expires_ms, now)}`,
    viewersText(viewers),
    s.created_by === 'agent' ? 'made by the agent' : null,
  ]
    .filter(Boolean)
    .join(' · ')
}

export function ChatSharesList({ session, heading }: { session: string | null; heading?: string }) {
  const api = useChatShareApi()
  const qc = useQueryClient()
  const list = useChatShares(session)
  const presence = useChatPresence()
  const shares = liveShares(list.data)
  const [revealed, setRevealed] = useState<{ id: string; key: string | null } | null>(null)
  const done = () => {
    void qc.invalidateQueries({ queryKey: chatShareKeys.all })
    void qc.invalidateQueries({ queryKey: queryKeys.sharing })
  }
  const revoke = useMutation({ mutationFn: (id: string) => api.chat_share_revoke(id), onSuccess: done, onError: (e) => toast.error(errText(e)) })
  const rotate = useMutation({
    mutationFn: (id: string) => api.chat_share_rotate_key(id, true),
    onSuccess: (r) => {
      setRevealed({ id: r.share.id, key: r.key })
      done()
    },
    onError: (e) => toast.error(errText(e)),
  })
  const link = useMutation({ mutationFn: (id: string) => api.chat_share_link(id), onSuccess: (r) => void copyToClipboard(r.url), onError: (e) => toast.error(errText(e)) })
  if (list.isError) return <p className="text-[13px] text-fg-tertiary">{errText(list.error)}</p>
  if (session !== null && shares.length === 0) return null
  const busy = revoke.isPending || rotate.isPending
  const now = Date.now()
  return (
    <section data-chatshare-list="" className="flex flex-col">
      {heading && <h3 className="mb-1 text-sm font-medium">{heading}</h3>}
      {list.isPending && <p className="py-1 text-[13px] text-fg-tertiary">Loading…</p>}
      {list.data && shares.length === 0 && <p className="py-1 text-[13px] text-fg-tertiary">No live links.</p>}
      <ul className="flex flex-col">
        {shares.map((s) => {
          const viewers = presenceOf(presence.data?.filter((p) => p.share === s.id), null).length
          const locked = s.state === 'locked'
          return (
            <li key={s.id} data-chatshare={s.id} className="flex flex-col gap-1.5 border-b border-border-subtle py-2.5 last:border-0">
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5">
                <span className="flex min-w-0 flex-1 basis-48 items-center gap-2">
                  {s.mode === 'interact' ? <MessagesSquare className="size-4 shrink-0 text-fg-secondary" aria-hidden /> : <Eye className="size-4 shrink-0 text-fg-secondary" aria-hidden />}
                  <span className="min-w-0">
                    <span className="block truncate text-sm">{session === null ? <ChatTitle session={s.session} /> : (s.label ?? s.host)}</span>
                    <span className="block text-xs text-fg-tertiary">
                      {session === null && s.label ? `${s.label} · ` : ''}
                      {shareDetail(s, viewers, now)}
                    </span>
                  </span>
                </span>
                <span className="flex shrink-0 items-center gap-1">
                  <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" disabled={link.isPending} aria-label="Copy link" onClick={() => link.mutate(s.id)}>
                    <Link2 /> Copy link
                  </Button>
                  {s.key_required && (
                    <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => rotate.mutate(s.id)}>
                      <KeyRound /> New key
                    </Button>
                  )}
                  {session === null && <OpenChat session={s.session} />}
                  <Button variant="outline" size="sm" className="text-danger pointer-coarse:min-h-11" disabled={busy} onClick={() => revoke.mutate(s.id)}>
                    Stop
                  </Button>
                </span>
              </div>
              {locked && <p role="status" className="text-[13px] text-danger">Locked after too many wrong keys. Make a new key to reopen it.</p>}
              {revealed?.id === s.id && revealed.key && (
                <div data-chatshare-newkey="" className="flex items-center gap-2 rounded-lg border border-border-subtle bg-layer-1 py-1 pr-1 pl-3">
                  <code className="min-w-0 flex-1 font-mono text-lg tracking-[0.2em] select-all">{revealed.key}</code>
                  <span className="text-xs text-warning">shown once</span>
                  <CopyButton text={revealed.key} label="Copy key" title="Copy key" className="size-9 pointer-coarse:size-11" />
                </div>
              )}
            </li>
          )
        })}
      </ul>
    </section>
  )
}

function ChatTitle({ session }: { session: string }) {
  const api = useApi()
  const sessions = useQuery({ enabled: useQuerySupport(['list_sessions']), queryKey: queryKeys.sessions, queryFn: () => api.list_sessions() })
  const row = sessions.data?.find((r) => r.id === session)
  return <>{row ? chatName(row) : 'A chat'}</>
}

function OpenChat({ session }: { session: string }) {
  const navigate = useNavigate()
  return (
    <Button variant="ghost" size="sm" className="pointer-coarse:min-h-11" onClick={() => void navigate({ to: '/c/$session', params: { session } })}>
      <MessageSquare /> Open
    </Button>
  )
}

/** Settings › Sharing: every chat's links, with Stop. Nothing on an engine without chat shares. */
export function ChatLinksSection() {
  const list = useChatShares(null)
  const presence = useChatPresence()
  const viewers = presenceOf(presence.data, null).length
  if (!list.data && !list.isError) return null
  const live = liveShares(list.data).length
  return (
    <Section title="Chat links">
      <p className="flex items-center gap-1.5 pb-1 text-[13px] text-fg-secondary">
        <Users className="size-3.5 shrink-0" aria-hidden />
        {live === 0 ? 'Links that open one chat in any browser. Make one from a chat’s ⋯ menu: Share chat…' : `${live} live link${live === 1 ? '' : 's'} · ${viewersText(viewers)}`}
      </p>
      <ChatSharesList session={null} />
    </Section>
  )
}
