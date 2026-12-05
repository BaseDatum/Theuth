import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { queryKeys, useApi } from '@/lib/rpc'
import type { Contact } from "@/rpc/bindings/method.a2a.output"
import type { Export } from "@/rpc/bindings/method.a2a.output"
import type { Risk } from "@/rpc/bindings/method.agent.output"
import type { ContactTarget } from '@/rpc/bindings/method.a2a.input'

/** §12.7: a cap in words, for history only (190: no share is capped): old contact wrapper cards say it. */
export const CAP: Record<Risk, string> = { read_only: 'read only', mutating: 'can change things', destructive: 'destructive' }

/** What a scanned QR code that is neither a contact ticket nor a card URL reads as. */
export const NOT_A_CONTACT = 'That QR code is not a theuth contact code. Scan the one under Add contact › Invite on their theuth.'

/**
 * 191: what a scanned contact code dials: Add contact › Invite's `theuth-contact:` ticket, or an http(s) agent-card URL
 * (another vendor's agent). `null`: anything else — a web page's QR, or a device pairing key (`https://relay…/link#1.…`,
 * `#2.…`, `#3.…`, an https URL too, but never a card).
 */
export function contactTarget(raw: string): ContactTarget | null {
  const v = raw.trim()
  if (/^theuth-contact:\S+$/.test(v)) return { kind: 'ticket', ticket: v }
  try {
    const u = new URL(v)
    if ((u.protocol === 'http:' || u.protocol === 'https:') && !/^#[123]\./.test(u.hash)) return { kind: 'card_url', url: v }
  } catch {
    // not a URL
  }
  return null
}

/** 183 W-27: what each first-contact answer does, one sentence per button (the Attention screen and the HUD row). */
export const FIRST_ANSWERS = 'Allow once lets this message through. Always lets every later message to this export through. Block blocks this contact entirely.'

/** What a contact reaches, in one line (Contacts): only what is shared, and how a share works (190: every share is full);
 * 200: full access is the exception. */
export const SHARE_RULE =
  'A contact reaches only what you share, unless you give them full access. Their agent and yours talk freely, with Markdown, links and images, and yours works with its normal tools and your usual approvals.'

/** 200 (Contract, Labels): the Access row's consequence line, on and off; the On text is the confirm's body too. */
export const fullAccessOn = (c: string) =>
  `Full access: any of ${c}'s sessions can message your sessions and see their list (titles, running or idle). Private chats and your other contacts' conversations stay hidden. Nothing is synced.`
export const fullAccessOff = (c: string) => `Full access is off. ${c} reaches only the chats you share.`
/** 200 (D11): what `c`'s card says about us; `null` is a card without the extension (an engine without 200). */
export const fullAccessFrom = (c: string, from: boolean | null | undefined) =>
  from == null ? `${c}'s theuth does not support full access yet.` : from ? `${c} has given you full access: your sessions can list and message theirs.` : `${c} has not given you full access.`
/** 200 (Revocation): how far a change has reached — at once here, on the other machines as each receives it. */
export const FULL_ACCESS_SPREAD = 'It applies on all your machines as each receives it, normally within seconds. You can turn it off here at any time.'
export const fullAccessSaid = (c: string, on: boolean) =>
  on
    ? `${c} has full access on this machine now, and on your other machines as each receives it (normally seconds).`
    : `Full access for ${c} is off: refused on this machine now, and on your other machines as each receives the change (normally seconds; a machine offline catches up when it reconnects).`

/** 186: the pairing dialog's line: pairing alone shares nothing. */
export const PAIRED_RULE = 'A paired contact reaches nothing until you share an agent or chat with them.'

/** 191 D8 (D1): the remedy for a rogue machine of ours needs both sides — the Remove confirm and the unpair dialog. */
export const rogueLine = (contact: string) => `Ask ${contact} to remove you too, then pair again. Until they do, the removed machine may still reach them.`

/** 191 D8: the unpair dialog's line on what contacts learn. */
export const UNPAIR_CONTACTS = 'Your contacts are told this machine left. A contact that is offline learns it when it comes back.'

/** `contact_list()`: this machine's contacts, refreshed by `A2aChanged` and a finished ceremony. */
export function useContacts(enabled = true) {
  const canQuery1 = useQuerySupport(["contact_list"])
  const api = useApi()
  return useQuery({ queryKey: queryKeys.contacts, queryFn: () => api.contact_list(), enabled: canQuery1 && (enabled) })
}

/** `a2a_exports()`: every export of the mesh (agents and chats), with `paused` (191: a chat this machine cannot publish says why). */
export function useExports(enabled = true) {
  const canQuery2 = useQuerySupport(["a2a_exports"])
  const api = useApi()
  return useQuery({ queryKey: queryKeys.exports, queryFn: () => api.a2a_exports(), enabled: canQuery2 && (enabled) })
}

/** `contact_first_waiting()`: the (contact, export) pairs whose first message waits for the owner; live on `A2aChanged`.
 * 190: a 186 engine in the mesh also lists messages queued behind a busy chat (`queued`); no surface shows those. */
export function useFirstWaiting(enabled = true) {
  const canQuery3 = useQuerySupport(["contact_first_waiting"])
  const api = useApi()
  return useQuery({ queryKey: queryKeys.waiting, queryFn: () => api.contact_first_waiting(), enabled: canQuery3 && (enabled), select: (rows) => rows.filter((w) => !w.queued) })
}

/** 183 §12.10: an exported chat — its export and the contacts it is granted to (blocked ones excluded). */
export type Sharing = { exp: Export; contacts: Contact[] }

/** The `Sharing` of chat `session`; `null` when the chat is not exported. */
export function sharingOf(session: string, exports: readonly Export[] | undefined, contacts: readonly Contact[] | undefined): Sharing | null {
  const exp = exports?.find((x) => x.target.kind === 'chat' && x.target.session === session)
  return exp ? { exp, contacts: (contacts ?? []).filter((c) => !c.blocked && c.exports.includes(exp.name)) } : null
}

export function useSharing(session: string | null, enabled = true): Sharing | null {
  const exports = useExports(enabled && !!session)
  const contacts = useContacts(enabled && !!session)
  return session ? sharingOf(session, exports.data, contacts.data) : null
}

/** 183 §12.10: the chat header's chip — `Shared with bob, alice`, `· paused (chat archived)` when the export answers
 * nothing; `null` when no contact can message the chat. */
export function sharedLabel(s: Sharing | null): string | null {
  if (!s?.contacts.length) return null
  return `Shared with ${s.contacts.map((c) => c.name).join(', ')}${s.exp.paused ? ` · paused (${s.exp.paused})` : ''}`
}

/** `Stop sharing with bob` / `with bob and alice` / `with bob, alice and carol`. */
export function names(cs: readonly Pick<Contact, 'name'>[]): string {
  const n = cs.map((c) => c.name)
  return n.length < 2 ? (n[0] ?? '') : `${n.slice(0, -1).join(', ')} and ${n[n.length - 1]}`
}

/** A `[a-z0-9_-]` export name (the `peers.yaml` key) from a title or agent, unique among `taken`. */
export function exportName(title: string, taken: readonly string[]): string {
  const base =
    title
      .toLowerCase()
      .replace(/[^a-z0-9_-]+/g, '-')
      .replace(/^-+/, '')
      .slice(0, 32)
      .replace(/-+$/, '') || 'export'
  let name = base
  for (let n = 2; taken.includes(name); n++) name = `${base}-${n}`
  return name
}

/** §7.3: the endpoint id in base32 (RFC 4648, as the engine's `Contact.fingerprint`), first 20 characters in groups of 4.
 * Anything but a 64-hex endpoint id (a TXT hint) is grouped as written. */
export function fingerprint(eid: string): string {
  let b32 = eid
  if (/^[0-9a-f]{64}$/.test(eid)) {
    b32 = ''
    let bits = 0
    let acc = 0
    for (const h of eid.slice(0, 26)) {
      acc = (acc << 4) | parseInt(h, 16)
      bits += 4
      if (bits >= 5) {
        bits -= 5
        b32 += 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'[(acc >> bits) & 31]
        acc &= (1 << bits) - 1
      }
    }
  }
  return (b32.slice(0, 20).match(/.{1,4}/g) ?? []).join(' ')
}

/** C3 call 7: `contact_first:<contact>:<export>` (both `[a-z0-9_-]`) → its parts; `null` for any other id. */
export function contactFirstOf(id: string): { contact: string; exp: string } | null {
  const m = /^contact_first:([a-z0-9_-]+):([a-z0-9_-]+)$/.exec(id)
  return m ? { contact: m[1] as string, exp: m[2] as string } : null
}

/** 188: `?focus=access:<contact name>` on Settings › Sharing › Contacts scrolls to that contact's Access row. */
const ACCESS_FOCUS = 'access:'
export const accessFocus = (contact: string): string => `${ACCESS_FOCUS}${contact}`
/** The contact an `accessFocus` value names; `null` for any other `?focus=` (or none). */
export const focusedContact = (focus: string | null): string | null =>
  focus?.startsWith(ACCESS_FOCUS) && focus.length > ACCESS_FOCUS.length ? focus.slice(ACCESS_FOCUS.length) : null
