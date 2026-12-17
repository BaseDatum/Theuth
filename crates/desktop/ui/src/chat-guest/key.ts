// Design 251 §1/§3: the access key, the display name and the link token as the guest page handles them.

import { LIMITS } from './types'

/** §1: the engine's key alphabet (no 0/O/1/I). */
export const KEY_ALPHABET = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789'
const KEY_LEN = 8

/** The key characters in `input` (any case, any separators), capped at 8. Characters outside the alphabet are dropped:
 * the key never contains them, so mapping 0→O or 1→I would only turn a typo into a wrong try. */
export function keyChars(input: string): string {
  let out = ''
  for (const c of input.toUpperCase()) {
    if (KEY_ALPHABET.includes(c)) out += c
    if (out.length === KEY_LEN) break
  }
  return out
}

const IN_TEXT = /(?:^|[^A-Z0-9])([A-HJ-NP-Z2-9]{4})[\s\u2010-\u2015-]?([A-HJ-NP-Z2-9]{4})(?![A-Z0-9])/

/** A paste: the first `ABCD-EFGH`-shaped run in the text (a forwarded message with the key in it), else `keyChars`. */
export function keyFromPaste(text: string): string {
  const m = IN_TEXT.exec(text.toUpperCase())
  return m ? `${m[1]}${m[2]}` : keyChars(text)
}

/** `ABCD-EFGH`; the dash appears once a fifth character exists. */
export const displayKey = (chars: string): string => (chars.length > 4 ? `${chars.slice(0, 4)}-${chars.slice(4)}` : chars)

export const keyComplete = (chars: string): boolean => chars.length === KEY_LEN

/** C0/C1 controls, bidi embeddings/overrides/isolates and marks, zero-width joiners: none belong in a display name. */
const STRIP = /[\u0000-\u001F\u007F-\u009F\u061C\u200B-\u200F\u202A-\u202E\u2066-\u2069\uFEFF]/g

/** §3: trimmed, 1–40 Unicode scalars, control and bidi-override characters stripped. Empty means invalid. */
export function cleanName(input: string): string {
  return [...input.replace(STRIP, '').trim()].slice(0, LIMITS.nameChars).join('').trim()
}

/** The share token from `location.hash`: 16 bytes as unpadded base64url (22 chars), else `null`. */
export function tokenFromHash(hash: string): string | null {
  const t = hash.startsWith('#') ? hash.slice(1) : hash
  return /^[A-Za-z0-9_-]{22}$/.test(t) ? t : null
}
