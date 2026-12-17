// Design 251 §3/§6 T5, T7: what the page keeps between reloads. The grant lives in `sessionStorage` (per tab, never
// shared with another tab or share); the link token is never stored anywhere — it stays in memory for re-joining and
// leaves the address bar once a grant exists. The display name is not a secret and is remembered for next time.

import type { ChatShareMode } from './types'

export type StoredGrant = { share: string; grant: string; guest: string; name: string; mode: ChatShareMode; title: string; key: boolean }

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
    return v && typeof v.grant === 'string' && typeof v.share === 'string' ? v : null
  } catch {
    return null
  }
}

export const saveGrant = (g: StoredGrant): void => void storage('session')?.setItem(GRANT, JSON.stringify(g))
export const dropGrant = (): void => void storage('session')?.removeItem(GRANT)

export const loadName = (): string => storage('local')?.getItem(NAME) ?? ''
export const saveName = (name: string): void => void storage('local')?.setItem(NAME, name)

/** T7: drop the `#<token>` fragment from the address bar and this history entry. */
export function forgetFragment(): void {
  if (location.hash) history.replaceState(null, '', `${location.pathname}${location.search}`)
}
