// 251 §2: the owner side of chat shares over the generated bindings (`chat_share_*`, `chatshare.*@1`), plus the
// helpers the owner UI shares. Events follow `PublicShareHost.tsx`: listen, then seed.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect } from 'react'
import { queryKeys, useApi } from '@/lib/rpc'
import type { MethodMap } from '@/rpc/bindings/client'
import type { ChatGuest } from '@/rpc/bindings/event.tools_2eapproval_2drequested.output'
import type { Expiry } from '@/rpc/bindings/method.chatshare.input'
import type { ChatShare, ChatSharePresence, ChatShareViewer, Risk } from '@/rpc/bindings/method.chatshare.output'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { onTopic } from '@/store/sessions'

// ------------------------------------------------------------------------------------------------ types (§2)

export type { ChatGuest } from '@/rpc/bindings/event.tools_2eapproval_2drequested.output'
export type { ChatShareChanged } from '@/rpc/bindings/event.chatshare_2echanged.output'
export type {
  ChatShare,
  ChatShareCreated,
  ChatShareCreatedBy,
  ChatShareEndedBy,
  ChatShareMode,
  ChatSharePresence,
  ChatShareState,
  ChatShareViewer,
} from '@/rpc/bindings/method.chatshare.output'
/** `tools::Risk`: the tool ceiling of an interact share's guest turns. */
export type ChatShareCeiling = Risk
export type ChatShareExpiry = Expiry

// ------------------------------------------------------------------------------------------------ discovery

/** The engine offers chat shares: `supports(discovery, {methods: ['chat_share_create']})`. */
export const CHAT_SHARE_REQUIREMENTS = { methods: ['chat_share_create'] as const satisfies readonly (keyof MethodMap)[] }

export function useChatShareSupported(): boolean {
  return useConnection((s) => supports(s.discovery, CHAT_SHARE_REQUIREMENTS))
}

// ------------------------------------------------------------------------------------------------ queries + events

export const chatShareKeys = {
  all: ['chatshare'] as const,
  list: (session: string | null) => ['chatshare', 'list', session] as const,
  presence: ['chatshare', 'presence'] as const,
}

/** Follow `chatshare.changed@1` / `chatshare.presence@1` while mounted. Every consumer installs its own pair: the
 * cache writes are idempotent, so two mounted at once cost one extra refetch, never a wrong state. */
export function useChatShareEvents(): void {
  const qc = useQueryClient()
  const supported = useChatShareSupported()
  useEffect(() => {
    if (!supported) return
    const offs = [
      onTopic('chatshare.changed@1', ({ share }) => {
        void qc.invalidateQueries({ queryKey: chatShareKeys.all })
        void qc.invalidateQueries({ queryKey: queryKeys.sharing })
        if (share.state === 'ended') qc.setQueryData<ChatSharePresence[]>(chatShareKeys.presence, (rows) => rows?.filter((r) => r.share !== share.id))
      }),
      onTopic('chatshare.presence@1', (p) => {
        qc.setQueryData<ChatSharePresence[]>(chatShareKeys.presence, (rows) => [...(rows ?? []).filter((r) => r.share !== p.share), p])
      }),
    ]
    return () => {
      for (const off of offs) off()
    }
  }, [qc, supported])
}

/** Live (and locked) shares of one chat, or of every chat with `session === null`. */
export function useChatShares(session: string | null) {
  const supported = useChatShareSupported()
  const open = useConnection((s) => s.client !== null)
  const api = useApi()
  useChatShareEvents()
  return useQuery({ enabled: supported && open, queryKey: chatShareKeys.list(session), queryFn: () => api.chat_share_list(session, false) })
}

/** Every share's viewers; a chat reads its own with `presenceOf`. Events keep it live. */
export function useChatPresence() {
  const supported = useChatShareSupported()
  const open = useConnection((s) => s.client !== null)
  const api = useApi()
  useChatShareEvents()
  return useQuery({ enabled: supported && open, queryKey: chatShareKeys.presence, queryFn: () => api.chat_share_presence(null) })
}

// ------------------------------------------------------------------------------------------------ pure helpers

export const EXPIRIES: readonly ChatShareExpiry[] = ['1h', '8h', '24h', '7d']
export const DEFAULT_EXPIRY: ChatShareExpiry = '24h'

export const CEILING_LABEL: Record<ChatShareCeiling, string> = {
  read_only: 'Read only',
  mutating: 'Can edit',
  destructive: 'Can delete',
}

/** The shares still open to guests (`ended` rows only come back with `include_ended`). */
export const liveShares = (shares: readonly ChatShare[] | undefined): ChatShare[] => (shares ?? []).filter((s) => s.state !== 'ended')

/** One chat's viewers, distinct by guest across its shares, oldest first. */
export function presenceOf(rows: readonly ChatSharePresence[] | undefined, session: string | null): ChatShareViewer[] {
  const by = new Map<string, ChatShareViewer>()
  for (const r of rows ?? []) if (session === null || r.session === session) for (const v of r.viewers) if (!by.has(v.guest)) by.set(v.guest, v)
  return [...by.values()].sort((a, b) => a.since_ms - b.since_ms)
}

export const viewersText = (n: number): string => `${n} viewer${n === 1 ? '' : 's'}`

/** Names for a tooltip: `Ana, Bob and 3 more`. */
export function namesText(viewers: readonly Pick<ChatShareViewer, 'name'>[], max = 3): string {
  const names = viewers.map((v) => v.name)
  if (names.length <= max) return names.join(', ')
  return `${names.slice(0, max).join(', ')} and ${names.length - max} more`
}

/** `Shared · interact · 2 viewers`: interact wins when any live share of the chat allows typing. */
export function bannerText(shares: readonly ChatShare[], viewers: number): string {
  const mode = shares.some((s) => s.mode === 'interact') ? 'interact' : 'observe'
  const parts = ['Shared', shares.length > 1 ? `${shares.length} links · ${mode}` : mode, viewersText(viewers)]
  if (shares.some((s) => s.state === 'locked')) parts.push('locked')
  return parts.join(' · ')
}

/** `in 23 h`, `in 45 min`, `in 6 d`; `expired` once past. */
export function expiresText(expiresMs: number, now: number = Date.now()): string {
  const left = expiresMs - now
  if (left <= 0) return 'expired'
  const min = Math.ceil(left / 60_000)
  if (min < 60) return `in ${min} min`
  const h = Math.round(min / 60)
  return h < 48 ? `in ${h} h` : `in ${Math.round(h / 24)} d`
}

/** A refusal the owner fixes in Settings › Sharing (`share_publish`'s `SWITCH_OFF` / `NO_SHARING_EDGE` / terms). */
export function setupRefusal(message: string): boolean {
  return /public sharing is off|no sharing edge|sharing edge|terms/i.test(message)
}

/** A `ChatGuest` read off the wire: every field a string, else `null`. */
function chatGuest(v: unknown): ChatGuest | null {
  if (!v || typeof v !== 'object' || !('share' in v) || !('guest' in v) || !('name' in v)) return null
  const { share, guest, name } = v
  return typeof share === 'string' && typeof guest === 'string' && typeof name === 'string' ? { share, guest, name } : null
}

/** `PeerOrigin.guest` of a stored or live peer row (§5); absent on every other peer row. */
export const guestOf = (origin: unknown): ChatGuest | null => (origin && typeof origin === 'object' && 'guest' in origin ? chatGuest(origin.guest) : null)

/** `ApprovalRequested.requested_by` (§5 Approvals). */
export const requestedBy = (approval: unknown): ChatGuest | null =>
  approval && typeof approval === 'object' && 'requested_by' in approval ? chatGuest(approval.requested_by) : null
