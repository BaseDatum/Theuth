// 251 §2: the owner side of chat shares. Hand-written mirror of `crates/chatshare/src/model.rs` and the
// `ChatShareApi` methods until lane 1's wire fixtures land; then the types come from `@/rpc/bindings` (one import
// line) and `useChatShareApi` becomes `useApi`. Events follow `PublicShareHost.tsx`: listen, then seed.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useMemo } from 'react'
import { queryKeys } from '@/lib/rpc'
import type { MethodMap, TopicKey, TopicPayloads } from '@/rpc/bindings/client'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { onTopic } from '@/store/sessions'

// ------------------------------------------------------------------------------------------------ types (§2)

export type ChatShareMode = 'observe' | 'interact'
/** `tools::Risk`: the tool ceiling of an interact share's guest turns. */
export type ChatShareCeiling = 'read_only' | 'mutating' | 'destructive'
export type ChatShareExpiry = '1h' | '8h' | '24h' | '7d'
export type ChatShareCreatedBy = 'ui' | 'agent'
export type ChatShareEndedBy = 'user' | 'expiry' | 'switch_off' | 'stop_all' | 'session_deleted' | 'edge'
/** `locked`: the global wrong-key cap was hit; only a key rotation reopens it. */
export type ChatShareState = 'live' | 'locked' | 'ended'

export interface ChatShare {
  id: string
  session: string
  mode: ChatShareMode
  ceiling: ChatShareCeiling | null
  key_required: boolean
  label: string | null
  /** `chat.sky.tun.zip`: no token, safe to show anywhere. */
  host: string
  created_ms: number
  expires_ms: number
  ended_ms: number | null
  ended_by: ChatShareEndedBy | null
  created_by: ChatShareCreatedBy
  state: ChatShareState
  viewers: number
}

/** `chat_share_create` / `chat_share_rotate_key`: the URL and the key, shown once. */
export interface ChatShareCreated {
  share: ChatShare
  url: string
  /** `ABCD-EFGH`; `null` with the key off. Never retrievable again. */
  key: string | null
}

export interface ChatShareViewer {
  guest: string
  name: string
  since_ms: number
  sockets: number
}

/** `chatshare.changed@1`: the full record after any change. */
export interface ChatShareChanged {
  type: 'ChatShareChanged'
  share: ChatShare
}

/** `chatshare.presence@1` (≤ 1/s per share) and one row of `chat_share_presence`. */
export interface ChatSharePresence {
  type?: 'ChatSharePresence'
  share: string
  session: string
  viewers: ChatShareViewer[]
  count: number
}

/** `PeerOrigin.guest` (§5) and `ApprovalRequested.requested_by`. */
export interface ChatGuest {
  share: string
  guest: string
  name: string
}

// ------------------------------------------------------------------------------------------------ RPC (§2 table)

export interface ChatShareApi {
  chat_share_create(
    session: string,
    mode: ChatShareMode,
    expiry: ChatShareExpiry | null,
    key: boolean | null,
    ceiling: ChatShareCeiling | null,
    label: string | null,
  ): Promise<ChatShareCreated>
  chat_share_list(session: string | null, include_ended: boolean | null): Promise<ChatShare[]>
  /** A share id, or `session:<id>` for every share of one chat. */
  chat_share_revoke(id: string): Promise<ChatShare[]>
  chat_share_link(id: string): Promise<{ url: string }>
  chat_share_rotate_key(id: string, key: boolean): Promise<ChatShareCreated>
  chat_share_presence(session: string | null): Promise<ChatSharePresence[]>
}

type Call = <T>(method: string, params: unknown[]) => Promise<T>

/** Positional JSON-RPC over the connected client. */
export function chatShareApi(call: Call): ChatShareApi {
  return {
    chat_share_create: (...p) => call('chat_share_create', p),
    chat_share_list: (...p) => call('chat_share_list', p),
    chat_share_revoke: (...p) => call('chat_share_revoke', p),
    chat_share_link: (...p) => call('chat_share_link', p),
    chat_share_rotate_key: (...p) => call('chat_share_rotate_key', p),
    chat_share_presence: (...p) => call('chat_share_presence', p),
  }
}

/** Calls reject while no client is connected (a mounted banner before the socket opens). */
export function useChatShareApi(): ChatShareApi {
  const client = useConnection((s) => s.client)
  return useMemo(() => chatShareApi((m, p) => (client ? client.call(m, p) : Promise.reject(new Error('not connected')))), [client])
}

/** The engine offers chat shares: `supports(discovery, {methods: ['chat_share_create']})`. */
export const CHAT_SHARE_REQUIREMENTS = { methods: ['chat_share_create'] as unknown as readonly (keyof MethodMap)[] }

export function useChatShareSupported(): boolean {
  return useConnection((s) => supports(s.discovery, CHAT_SHARE_REQUIREMENTS))
}

// ------------------------------------------------------------------------------------------------ queries + events

export const chatShareKeys = {
  all: ['chatshare'] as const,
  list: (session: string | null) => ['chatshare', 'list', session] as const,
  presence: ['chatshare', 'presence'] as const,
}

const CHANGED = 'chatshare.changed@1' as TopicKey
const PRESENCE = 'chatshare.presence@1' as TopicKey

/** Follow `chatshare.changed@1` / `chatshare.presence@1` while mounted. Every consumer installs its own pair: the
 * cache writes are idempotent, so two mounted at once cost one extra refetch, never a wrong state. */
export function useChatShareEvents(): void {
  const qc = useQueryClient()
  const supported = useChatShareSupported()
  useEffect(() => {
    if (!supported) return
    const offs = [
      onTopic(CHANGED, (e: TopicPayloads[TopicKey]) => {
        // The engine's payload for this topic (§2); the mirror has no generated receiver yet.
        const changed = e as unknown as ChatShareChanged
        const share = changed.share
        void qc.invalidateQueries({ queryKey: chatShareKeys.all })
        void qc.invalidateQueries({ queryKey: queryKeys.sharing })
        if (share.state === 'ended') qc.setQueryData<ChatSharePresence[]>(chatShareKeys.presence, (rows) => rows?.filter((r) => r.share !== share.id))
      }),
      onTopic(PRESENCE, (e: TopicPayloads[TopicKey]) => {
        const p = e as unknown as ChatSharePresence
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
  const api = useChatShareApi()
  useChatShareEvents()
  return useQuery({ enabled: supported && open, queryKey: chatShareKeys.list(session), queryFn: () => api.chat_share_list(session, false) })
}

/** Every share's viewers; a chat reads its own with `presenceOf`. Events keep it live. */
export function useChatPresence() {
  const supported = useChatShareSupported()
  const open = useConnection((s) => s.client !== null)
  const api = useChatShareApi()
  useChatShareEvents()
  return useQuery({ enabled: supported && open, queryKey: chatShareKeys.presence, queryFn: () => api.chat_share_presence(null) })
}

// ------------------------------------------------------------------------------------------------ pure helpers

export const EXPIRIES: readonly ChatShareExpiry[] = ['1h', '8h', '24h', '7d']
export const DEFAULT_EXPIRY: ChatShareExpiry = '24h'

export const CEILING_LABEL: Record<ChatShareCeiling, string> = {
  read_only: 'Read only',
  mutating: 'Can make changes',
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

/** `PeerOrigin.guest` of a stored or live peer row; the field is wire-additive (§5), so older bindings lack it. */
export const guestOf = (origin: unknown): ChatGuest | null => (origin && typeof origin === 'object' && 'guest' in origin ? chatGuest(origin.guest) : null)

/** `ApprovalRequested.requested_by` (§5 Approvals). */
export const requestedBy = (approval: unknown): ChatGuest | null =>
  approval && typeof approval === 'object' && 'requested_by' in approval ? chatGuest(approval.requested_by) : null

/** Settings › Sharing's label for `SharingKind::ChatShare` rows (§2); spread into `KIND_LABEL`. */
export const CHAT_SHARE_KIND_LABEL = { chat_share: 'Chat link' } as const
