// Design 251 §3/§6 T5, T7: what the page keeps between reloads. The grant lives in `sessionStorage` (per tab, never
// shared with another tab or share); the link token is never stored anywhere — it stays in memory for re-joining and
// leaves the address bar once a grant exists (only a one-way tag of it is kept, to recognise the link on reopening).
// The display name is not a secret and is remembered for next time.

import type { ChatShareMode, OpenOk } from './types'

/** `share` is null for a share with a key (its id is not told before the key, T1); `link` is `linkTag(token)`. */
export type StoredGrant = {
  share: string | null
  link?: string | null
  grant: string
  guest: string
  name: string
  mode: ChatShareMode
  title: string
  key: boolean
}

const GRANT = 'theuth.chat-guest.grant'
const NAME = 'theuth.chat-guest.name'

function storage(kind: 'session' | 'local'): Storage | null {
  try {
    return kind === 'session' ? sessionStorage : localStorage
  } catch {
    return null
  }
}

export function loadGrant(): StoredGrant | null {
  try {
    const raw = storage('session')?.getItem(GRANT)
    const v = raw ? (JSON.parse(raw) as StoredGrant) : null
    return v && typeof v.grant === 'string' ? v : null
  } catch {
    return null
  }
}

/** A one-way tag of the link token (SHA-256, 128 bits, hex); null where WebCrypto is unavailable. */
export async function linkTag(token: string): Promise<string | null> {
  try {
    const d = new Uint8Array(await crypto.subtle.digest('SHA-256', new TextEncoder().encode(token)))
    return Array.from(d.subarray(0, 16), (b) => b.toString(16).padStart(2, '0')).join('')
  } catch {
    return null
  }
}

/** Whether `stored` was granted for the share `open` answered: by share id when the answer names it, else (a share
 * with a key) by the link tag. */
export const sameShare = (stored: StoredGrant, open: OpenOk, link: string | null): boolean =>
  open.key ? link !== null && stored.link === link : stored.share === open.share

export const saveGrant = (g: StoredGrant): void => void storage('session')?.setItem(GRANT, JSON.stringify(g))
export const dropGrant = (): void => void storage('session')?.removeItem(GRANT)

export const loadName = (): string => storage('local')?.getItem(NAME) ?? ''
export const saveName = (name: string): void => void storage('local')?.setItem(NAME, name)

/** T7: drop the `#<token>` fragment from the address bar and this history entry. */
export function forgetFragment(): void {
  if (location.hash) history.replaceState(null, '', `${location.pathname}${location.search}`)
}
