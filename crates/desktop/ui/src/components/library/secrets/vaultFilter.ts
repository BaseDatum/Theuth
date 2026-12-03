// Pure filtering, namespace grouping, validation, health and time helpers for the Vault split view.
// No React, no RPC, no secret values.

import type { ConnInfo, ExtEntry, SecretInfo, SendRecord } from '@/rpc/bindings/method.secrets.output'
import { bytesLabel } from './labels'

export const DAY_MS = 86_400_000
export const EXPIRING_WINDOW_MS = 7 * DAY_MS
export const RECENT_WINDOW_MS = 7 * DAY_MS

/** Local secret names: 1–64 chars of `[A-Za-z0-9_.-]`, never `/`. */
export const SECRET_NAME_RE = /^[A-Za-z0-9_.-]{1,64}$/

export type SecretNameValidation =
  | { ok: true; name: string; exists: boolean }
  | { ok: false; error: string }

/** Validate a local secret name against `[A-Za-z0-9_.-]{1,64}` (no `/`). */
export function validateSecretName(raw: string, existingNames: readonly string[] = []): SecretNameValidation {
  const name = raw.trim()
  if (!name) return { ok: false, error: 'Enter a secret name.' }
  if (name.includes('/')) return { ok: false, error: 'Secret names cannot contain "/".' }
  if (name.length > 64) return { ok: false, error: 'Secret names can be at most 64 characters.' }
  if (!SECRET_NAME_RE.test(name)) {
    return { ok: false, error: 'Use only letters, digits, ".", "_" and "-".' }
  }
  return { ok: true, name, exists: existingNames.includes(name) }
}

/** Health status derived strictly from real expiry data (`SecretInfo.expires`). Returns `null` when no expiry warning applies. */
export type SecretHealth = 'expiring' | 'expired' | null

export function secretHealth(secret: Pick<SecretInfo, 'expires'>, now = Date.now()): SecretHealth {
  if (!secret.expires) return null
  const at = Date.parse(secret.expires)
  if (Number.isNaN(at)) return null
  const left = at - now
  if (left <= 0) return 'expired'
  if (left <= EXPIRING_WINDOW_MS) return 'expiring'
  return null
}

/** True when any local secret carries an expiry timestamp (`expires != null`). */
export function hasExpiryData(secrets: readonly Pick<SecretInfo, 'expires'>[]): boolean {
  return secrets.some((s) => s.expires !== null && s.expires !== undefined)
}

/** True when `updated` (RFC 3339) is within the last 7 days of `now`. */
export function isRecentlyChanged(updatedIso: string, now = Date.now()): boolean {
  const at = Date.parse(updatedIso)
  if (Number.isNaN(at)) return false
  const age = now - at
  return age >= -60_000 && age <= RECENT_WINDOW_MS
}

/** Namespace prefix before the first `.` (e.g. `porkbun.tunzip.api_key` -> `porkbun`), or `null` when unprefixed or leading dot. */
export function namespaceOf(name: string): string | null {
  const dot = name.indexOf('.')
  if (dot <= 0) return null
  return name.slice(0, dot)
}

export interface SecretGroup {
  /** Stable key: e.g. `porkbun.*` or `Other`. */
  id: string
  /** Display label: `porkbun.*` or `Other`. */
  label: string
  /** Whether this is the folded catch-all group. */
  isOther: boolean
  secrets: SecretInfo[]
}

/**
 * Group local secrets by namespace prefix (`<prefix>.*`, part before first `.`).
 * Any namespace with only 1 item (and any unprefixed secret) folds into `"Other"`.
 * Named groups are sorted alphabetically; `"Other"` is placed last when non-empty.
 */
export function groupLocalSecrets(secrets: readonly SecretInfo[]): SecretGroup[] {
  const buckets = new Map<string, SecretInfo[]>()
  const ungrouped: SecretInfo[] = []

  for (const s of secrets) {
    const ns = namespaceOf(s.name)
    if (!ns) {
      ungrouped.push(s)
    } else {
      const list = buckets.get(ns)
      if (list) list.push(s)
      else buckets.set(ns, [s])
    }
  }

  const groups: SecretGroup[] = []
  const other: SecretInfo[] = [...ungrouped]

  for (const [ns, items] of buckets) {
    if (items.length <= 1) {
      other.push(...items)
    } else {
      groups.push({
        id: `${ns}.*`,
        label: `${ns}.*`,
        isOther: false,
        secrets: [...items].sort((a, b) => a.name.localeCompare(b.name)),
      })
    }
  }

  groups.sort((a, b) => a.label.localeCompare(b.label))

  if (other.length > 0) {
    groups.push({
      id: 'Other',
      label: 'Other',
      isOther: true,
      secrets: other.sort((a, b) => a.name.localeCompare(b.name)),
    })
  }

  return groups
}

/** Active filter chip in the Vault left pane. */
export type VaultFilter =
  | { kind: 'all' }
  | { kind: 'local' }
  | { kind: 'conn'; conn: string }
  | { kind: 'expiring' }
  | { kind: 'recent' }

/** Active selection in the Vault split view. */
export type VaultSelection =
  | { kind: 'local'; name: string }
  | { kind: 'external'; conn: string; ref: string; deleted: boolean; entry: ExtEntry }
  | { kind: 'connection'; conn: string }
  | { kind: 'send'; conn: string; id: string }
  | null

/** Filter local secrets by active chip and search query (matches name, note, and namespace). */
export function filterLocalSecrets(
  secrets: readonly SecretInfo[],
  filter: VaultFilter,
  query: string,
  now = Date.now(),
): SecretInfo[] {
  if (filter.kind === 'conn') return []
  const q = query.trim().toLowerCase()
  return secrets.filter((s) => {
    if (filter.kind === 'expiring' && secretHealth(s, now) === null) return false
    if (filter.kind === 'recent' && !isRecentlyChanged(s.updated, now)) return false
    if (!q) return true
    const ns = namespaceOf(s.name)
    return (
      s.name.toLowerCase().includes(q) ||
      s.note.toLowerCase().includes(q) ||
      (ns !== null && `${ns}.*`.toLowerCase().includes(q))
    )
  })
}

/** Filter external connections by active chip. */
export function filterConnections(conns: readonly ConnInfo[], filter: VaultFilter): ConnInfo[] {
  if (filter.kind === 'all') return [...conns]
  if (filter.kind === 'conn') return conns.filter((c) => c.conn === filter.conn)
  return []
}

/** Filter external items within a connection by search query (matches name, location, kind, keys, ref). */
export function filterExternalEntries(entries: readonly ExtEntry[], query: string): ExtEntry[] {
  const q = query.trim().toLowerCase()
  if (!q) return [...entries]
  return entries.filter(
    (e) =>
      e.name.toLowerCase().includes(q) ||
      e.location.toLowerCase().includes(q) ||
      e.kind.toLowerCase().includes(q) ||
      e.ref.toLowerCase().includes(q) ||
      e.keys.some((k) => k.toLowerCase().includes(q)),
  )
}

/** True if a connection's own metadata matches the search query. */
export function connectionMatchesQuery(conn: Pick<ConnInfo, 'conn' | 'backend' | 'summary'>, query: string): boolean {
  const q = query.trim().toLowerCase()
  if (!q) return true
  return (
    conn.conn.toLowerCase().includes(q) ||
    conn.backend.toLowerCase().includes(q) ||
    conn.summary.toLowerCase().includes(q)
  )
}

/** Filter Bitwarden Sends by active chip and search query. */
export function filterSends(sends: readonly SendRecord[], filter: VaultFilter, query: string): SendRecord[] {
  if (filter.kind !== 'all' && filter.kind !== 'conn') return []
  const q = query.trim().toLowerCase()
  return sends.filter((s) => {
    if (filter.kind === 'conn' && s.conn !== filter.conn) return false
    if (!q) return true
    return (
      s.name.toLowerCase().includes(q) ||
      (s.file_name?.toLowerCase().includes(q) ?? false) ||
      s.source_ref.toLowerCase().includes(q) ||
      s.status.toLowerCase().includes(q) ||
      s.conn.toLowerCase().includes(q)
    )
  })
}

/** Compact relative timestamp (`Just now`, `14m ago`, `3h ago`, `4d ago`, or medium date). */
export function formatRelativeTime(isoOrMs: string | number, now = Date.now()): string {
  const ms = typeof isoOrMs === 'number' ? isoOrMs : Date.parse(isoOrMs)
  if (Number.isNaN(ms)) return String(isoOrMs)
  const diff = now - ms
  if (diff < 0) return 'Just now'
  const mins = Math.floor(diff / 60_000)
  if (mins < 1) return 'Just now'
  if (mins < 60) return `${mins}m ago`
  const hours = Math.floor(diff / 3_600_000)
  if (hours < 24) return `${hours}h ago`
  const days = Math.floor(diff / DAY_MS)
  if (days < 365) return `${days}d ago`
  return new Date(ms).toLocaleDateString(undefined, { dateStyle: 'medium' })
}

/** Full locale date-time string for tooltips and detail metadata. */
export function formatDateTime(isoOrMs: string | number): string {
  const d = new Date(isoOrMs)
  return Number.isNaN(d.getTime()) ? String(isoOrMs) : d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })
}

/** Short countdown for a Send's expiry or deletion timestamp (`19h 14m`, `4d 2h`, `12m`, or `Expired`). */
export function formatSendCountdown(targetMs: number | null, now = Date.now()): string | null {
  if (targetMs === null) return null
  const left = targetMs - now
  if (left <= 0) return 'Expired'
  const totalMins = Math.ceil(left / 60_000)
  if (totalMins < 60) return `${totalMins}m`
  const totalHours = Math.floor(totalMins / 60)
  const remMins = totalMins % 60
  if (totalHours < 24) return remMins > 0 ? `${totalHours}h ${remMins}m` : `${totalHours}h`
  const days = Math.floor(totalHours / 24)
  const remHours = totalHours % 24
  return remHours > 0 ? `${days}d ${remHours}h` : `${days}d`
}

/**
 * §12.5 Send title: a file Send (including text sent as a file) shows its `file_name`; size is shown only when
 * `file_bytes` is non-null (null for text sent as a file).
 */
export function sendDisplayTitle(s: Pick<SendRecord, 'kind' | 'file_name' | 'file_bytes' | 'name'>): {
  title: string
  size: string | null
} {
  if (s.kind === 'file' && s.file_name) {
    return {
      title: s.file_name,
      size: s.file_bytes != null ? bytesLabel(s.file_bytes) : null,
    }
  }
  return { title: s.name, size: null }
}

/** Key-store label for the Vault status pill (`keychain` -> `OS Keychain`, `file` -> `Key file`). */
export function keyStoreLabel(keyStore: string | undefined): string {
  if (!keyStore) return 'Local vault'
  if (keyStore === 'keychain') return 'OS Keychain'
  if (keyStore === 'file') return 'Key file'
  return keyStore
}

/** Suggested local vault name when importing an external entry. */
export function suggestImportName(entryName: string): string {
  return entryName
    .toLowerCase()
    .replace(/[^a-z0-9_.-]+/g, '.')
    .replace(/\.{2,}/g, '.')
    .replace(/^\.+|\.+$/g, '')
    .slice(0, 64)
}

/** Default field key for external Copy reference / Send actions: login's password, else first field; AWS whole secret. */
export function defaultExternalKey(entry: Pick<ExtEntry, 'keys'>, backend: string): string | null {
  if (backend === 'aws') return null
  return entry.keys.includes('password') ? 'password' : (entry.keys[0] ?? null)
}
