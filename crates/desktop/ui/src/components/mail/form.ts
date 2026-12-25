// Settings › Mail (T-83): the account form's model — presets, validation and the `mail_account_put` payload.
// Mirrors `AccountConfig::validate` in crates/mail/src/config.rs so mistakes show inline before the round trip.
// Over the RPC `password` is the bare vault secret NAME; the password itself goes to the vault via `set_secret`.

import type { Api } from '@/rpc/bindings/client'
import type { AccountConfig } from '@/rpc/bindings/method.mail.output'

// `NonNullable`: serde-defaulted fields may be optional in the generated output types.
export type AccountKind = NonNullable<AccountConfig['kind']>
export type TlsMode = NonNullable<NonNullable<AccountConfig['imap']>['tls']>
export type AuthKind = NonNullable<AccountConfig['auth']>

/** `watch:` of an account (mail-inbound): absent = watching INBOX every 300 s for `mail.new` routines (no Inbox alerts). */
export type MailWatch = { enabled: boolean; mailboxes: string[]; interval_secs: number }
/** An account as `mail_account_list` returns it, with the inbound lane's `watch` (absent = on). */
export type MailAccount = AccountConfig & { watch?: MailWatch | null }
/** What `mail_account_put` takes. */
export type MailAccountInput = Parameters<Api['mail_account_put']>[0] & { watch?: MailWatch | null }

export const DEFAULT_WATCH: MailWatch = { enabled: true, mailboxes: ['INBOX'], interval_secs: 300 }

export type PresetId = 'fastmail' | 'jmap' | 'gmail' | 'icloud' | 'outlook' | 'proton' | 'imap'

export type ServerForm = { host: string; port: string; tls: TlsMode; insecure: boolean }

export type Preset = {
  id: PresetId
  label: string
  kind: AccountKind
  /** JMAP session URL the preset fills (Fastmail); `null` = the user types it (or the default `https://<domain>`). */
  sessionUrl?: string
  imap?: ServerForm
  smtp?: ServerForm
  auth: AuthKind
  /** What the secret field asks for. */
  secretLabel: string
  /** Where the user gets it. */
  hint: string
}

const server = (host: string, port: number, tls: TlsMode, insecure = false): ServerForm => ({ host, port: String(port), tls, insecure })

export const PRESETS: readonly Preset[] = [
  {
    id: 'fastmail',
    label: 'Fastmail',
    kind: 'jmap',
    sessionUrl: 'https://api.fastmail.com/jmap/session',
    auth: 'bearer',
    secretLabel: 'API token',
    hint: 'Fastmail → Settings → Privacy & Security → Integrations → API tokens: a token with Email access (add Email submission to send).',
  },
  {
    id: 'jmap',
    label: 'Stalwart / other JMAP',
    kind: 'jmap',
    auth: 'basic',
    secretLabel: 'Password',
    hint: 'Any JMAP server (Stalwart, Cyrus). Leave the session URL empty to use https://<your domain>/.well-known/jmap.',
  },
  {
    id: 'gmail',
    label: 'Gmail',
    kind: 'imap',
    imap: server('imap.gmail.com', 993, 'tls'),
    smtp: server('smtp.gmail.com', 465, 'tls'),
    auth: 'basic',
    secretLabel: 'App password',
    hint: 'Google Account → Security → 2-Step Verification → App passwords. Your normal Google password does not work over IMAP.',
  },
  {
    id: 'icloud',
    label: 'iCloud Mail',
    kind: 'imap',
    imap: server('imap.mail.me.com', 993, 'tls'),
    smtp: server('smtp.mail.me.com', 587, 'starttls'),
    auth: 'basic',
    secretLabel: 'App-specific password',
    hint: 'account.apple.com → Sign-In and Security → App-Specific Passwords.',
  },
  {
    id: 'outlook',
    label: 'Outlook.com',
    kind: 'imap',
    imap: server('outlook.office365.com', 993, 'tls'),
    smtp: server('smtp-mail.outlook.com', 587, 'starttls'),
    auth: 'basic',
    secretLabel: 'App password',
    hint: 'Microsoft account → Security → Advanced security options → App passwords (needs two-step verification).',
  },
  {
    id: 'proton',
    label: 'Proton Mail Bridge',
    kind: 'imap',
    imap: server('127.0.0.1', 1143, 'starttls', true),
    smtp: server('127.0.0.1', 1025, 'starttls', true),
    auth: 'basic',
    secretLabel: 'Bridge password',
    hint: 'Proton Mail Bridge must run on this machine. Use the username and password Bridge shows for the account, not your Proton password.',
  },
  {
    id: 'imap',
    label: 'Other IMAP / SMTP',
    kind: 'imap',
    imap: server('', 993, 'tls'),
    smtp: server('', 465, 'tls'),
    auth: 'basic',
    secretLabel: 'Password',
    hint: 'Your provider’s IMAP (reading) and SMTP submission (sending) servers.',
  },
]

export const presetOf = (id: PresetId): Preset => PRESETS.find((p) => p.id === id)!

export type MailForm = {
  preset: PresetId
  /** The account being edited (its `name` is the key and cannot change); `null` = a new one. */
  original: MailAccount | null
  name: string
  address: string
  displayName: string
  username: string
  kind: AccountKind
  sessionUrl: string
  jmapInsecure: boolean
  imap: ServerForm
  smtp: ServerForm
  /** Optional `tls.pin_sha256` (leaf cert DER SHA-256, hex or base64) for IMAP/SMTP. */
  tlsPinSha256: string
  auth: AuthKind
  /** The vault secret the account names. */
  secretName: string
  /** A new password to store under `secretName`; empty = keep the stored one (edit only). */
  password: string
  watch: boolean
}

/** The usual port of each TLS mode, for IMAP and SMTP. */
const PORTS: Record<'imap' | 'smtp', Record<TlsMode, number>> = {
  imap: { tls: 993, starttls: 143, none: 143 },
  smtp: { tls: 465, starttls: 587, none: 587 },
}

/** Switch `s` to `tls`, moving the port along when it was the old mode's usual one. */
export function withTls(which: 'imap' | 'smtp', s: ServerForm, tls: TlsMode): ServerForm {
  const port = s.port === String(PORTS[which][s.tls]) ? String(PORTS[which][tls]) : s.port
  return { ...s, tls, port, insecure: tls === 'none' ? false : s.insecure }
}

const NAME_RE = /^[A-Za-z0-9._-]{1,64}$/
const SECRET_RE = /^[A-Za-z0-9_./-]{1,128}$/

/** The vault secret name for account `name` (CONTRACT §5 suggests `mail_<account>`). */
export function secretNameFor(name: string): string {
  const n = name.trim().replace(/[^A-Za-z0-9_.-]/g, '_')
  return `mail_${n || 'account'}`
}

/** A free account name starting from `base`: `base`, `base-2`, … */
export function freeName(base: string, taken: readonly string[]): string {
  const clean = base.toLowerCase().replace(/[^a-z0-9._-]/g, '-').replace(/^-+|-+$/g, '').slice(0, 60) || 'mail'
  if (!taken.includes(clean)) return clean
  for (let i = 2; ; i++) if (!taken.includes(`${clean}-${i}`)) return `${clean}-${i}`
}

/** A blank form for a new account of `preset`. */
export function newForm(preset: PresetId, taken: readonly string[]): MailForm {
  const name = freeName(baseName(preset), taken)
  return applyPreset(
    {
      preset,
      original: null,
      name,
      address: '',
      displayName: '',
      username: '',
      kind: 'jmap',
      sessionUrl: '',
      jmapInsecure: false,
      imap: server('', 993, 'tls'),
      smtp: server('', 465, 'tls'),
      tlsPinSha256: '',
      auth: 'basic',
      secretName: secretNameFor(name),
      password: '',
      watch: true,
    },
    preset,
  )
}

/** Fill the protocol fields of `preset`; what the user typed about themselves (name, address, password) stays. */
export function applyPreset(form: MailForm, id: PresetId): MailForm {
  const p = presetOf(id)
  return {
    ...form,
    preset: id,
    kind: p.kind,
    auth: p.auth,
    sessionUrl: p.sessionUrl ?? (p.kind === 'jmap' && form.kind === 'jmap' && form.preset !== 'fastmail' ? form.sessionUrl : ''),
    jmapInsecure: false,
    imap: p.imap ? { ...p.imap } : form.imap,
    smtp: p.smtp ? { ...p.smtp } : form.smtp,
    tlsPinSha256: p.kind === 'imap' ? form.tlsPinSha256 : '',
  }
}

/** The name a new account of `id` starts from. */
const baseName = (id: PresetId) => (id === 'jmap' || id === 'imap' ? 'mail' : id)

/** The preset picker: `applyPreset`, and a new account's untouched default name (and its secret name) follow the preset. */
export function switchPreset(f: MailForm, id: PresetId, taken: readonly string[]): MailForm {
  const next = applyPreset(f, id)
  if (f.original || f.name !== freeName(baseName(f.preset), taken)) return next
  const name = freeName(baseName(id), taken)
  return { ...next, name, secretName: f.secretName === secretNameFor(f.name) ? secretNameFor(name) : f.secretName }
}

/** Which preset an existing account looks like. */
export function presetFor(a: MailAccount): PresetId {
  if ((a.kind ?? 'jmap') === 'jmap') return /(^|\.)fastmail\.com/i.test(a.jmap?.session_url ?? '') || /@fastmail\./i.test(a.address) ? 'fastmail' : 'jmap'
  const host = a.imap?.host.toLowerCase() ?? ''
  if (host === 'imap.gmail.com') return 'gmail'
  if (host === 'imap.mail.me.com') return 'icloud'
  if (host === 'outlook.office365.com') return 'outlook'
  if (isLoopback(host) && a.imap?.port === 1143) return 'proton'
  return 'imap'
}

const toServerForm = (s: { host: string; port: number; tls?: TlsMode; accept_invalid_certs?: boolean } | null | undefined, fallback: ServerForm): ServerForm =>
  s ? { host: s.host, port: String(s.port), tls: s.tls ?? 'tls', insecure: s.accept_invalid_certs ?? false } : { ...fallback }

/** The form that edits `a`. */
export function formFor(a: MailAccount): MailForm {
  return {
    preset: presetFor(a),
    original: a,
    name: a.name,
    address: a.address,
    displayName: a.display_name ?? '',
    username: a.username ?? '',
    kind: a.kind ?? 'jmap',
    sessionUrl: a.jmap?.session_url ?? '',
    jmapInsecure: a.jmap?.accept_invalid_certs ?? false,
    imap: toServerForm(a.imap, server('', 993, 'tls')),
    smtp: toServerForm(a.smtp, server('', 465, 'tls')),
    tlsPinSha256: a.tls?.pin_sha256 ?? '',
    auth: a.auth ?? 'basic',
    secretName: a.password,
    password: '',
    watch: a.watch?.enabled ?? true,
  }
}

/** `localhost`, `127.0.0.0/8`, `::1` (as `config::is_loopback`). */
export function isLoopback(host: string): boolean {
  const h = host.trim().replace(/^\[|\]$/g, '').toLowerCase()
  if (h === 'localhost' || h === '::1' || h === '0:0:0:0:0:0:0:1') return true
  const m = /^127\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(h)
  return !!m && m.slice(1).every((o) => Number(o) <= 255)
}

export type FormErrors = Partial<
  Record<'name' | 'address' | 'sessionUrl' | 'imapHost' | 'imapPort' | 'imapTls' | 'smtpHost' | 'smtpPort' | 'smtpTls' | 'tlsPinSha256' | 'secretName' | 'password', string>
>

const PIN_PREFIX_RE = /^(?:sha-?256\s+fingerprint=|sha-?256[:/=])\s*/i

/** Mirrors `PinSha256::parse` in `crates/mail/src/tls.rs`: 64 hex chars (optional `:`, `-`, spaces) or 32-byte base64. */
export function isValidPinSha256(raw: string): boolean {
  const s = raw.trim().replace(PIN_PREFIX_RE, '').trim()
  if (!s) return false
  const hexOnly = s.replace(/[:\-\s]/g, '')
  if (/^[0-9a-fA-F]{64}$/.test(hexOnly)) return true
  const compact = s.replace(/\s+/g, '')
  if (!/^[A-Za-z0-9+/_-]+={0,2}$/.test(compact) || (compact.length !== 43 && compact.length !== 44)) return false
  try {
    const std = compact.replace(/-/g, '+').replace(/_/g, '/')
    const padded = std.length % 4 === 0 ? std : std + '='.repeat(4 - (std.length % 4))
    return atob(padded).length === 32
  } catch {
    return false
  }
}

function serverErrors(which: 'imap' | 'smtp', s: ServerForm, e: FormErrors): void {
  const host = s.host.trim()
  const label = which.toUpperCase()
  if (!host) e[`${which}Host`] = `${label} host is required`
  else if (/\s|\/|:\/\//.test(host)) e[`${which}Host`] = `${label} host is a name like mail.example.com, not a URL`
  const port = Number(s.port)
  if (!/^\d+$/.test(s.port.trim()) || port < 1 || port > 65535) e[`${which}Port`] = 'Port is 1–65535'
  if (host && !isLoopback(host)) {
    if (s.tls === 'none') e[`${which}Tls`] = 'No encryption is only allowed for this machine (localhost)'
    else if (s.insecure) e[`${which}Tls`] = 'Self-signed certificates are only allowed for this machine (localhost)'
  }
}

/** Everything wrong with `f`, by field; `taken` = the other accounts' names. Empty = savable. */
export function validate(f: MailForm, taken: readonly string[]): FormErrors {
  const e: FormErrors = {}
  const name = f.name.trim()
  if (!NAME_RE.test(name)) e.name = 'Letters, digits, ., _ or -, up to 64'
  else if (!f.original && taken.includes(name)) e.name = `An account named “${name}” exists`
  const address = f.address.trim()
  const at = address.lastIndexOf('@')
  if (at <= 0 || at === address.length - 1 || /\s/.test(address)) e.address = 'An email address like me@example.com'
  if (f.kind === 'jmap') {
    const u = f.sessionUrl.trim()
    if (u) {
      let url: URL | null = null
      try {
        url = new URL(u)
      } catch {
        e.sessionUrl = 'Not a URL'
      }
      if (url) {
        const host = url.hostname
        if (url.protocol !== 'https:' && !(url.protocol === 'http:' && isLoopback(host))) e.sessionUrl = 'Must be https (http only on localhost)'
        else if (f.jmapInsecure && !isLoopback(host)) e.sessionUrl = 'Self-signed certificates are only allowed for localhost'
      }
    } else if (f.jmapInsecure) e.sessionUrl = 'Self-signed certificates are only allowed for localhost'
  } else {
    serverErrors('imap', f.imap, e)
    serverErrors('smtp', f.smtp, e)
    const pin = f.tlsPinSha256.trim()
    if (pin && !isValidPinSha256(pin)) e.tlsPinSha256 = 'SHA-256 fingerprint as 64 hex chars (with or without colons) or base64'
  }
  if (!SECRET_RE.test(f.secretName.trim())) e.secretName = 'Letters, digits, _ . / or -'
  // A new account, or one pointed at another secret, needs the value stored now — unless it is the secret it already had.
  const keeps = f.original !== null && f.secretName.trim() === f.original.password
  if (!keeps && !f.password) e.password = 'Required'
  return e
}

const serverOut = (s: ServerForm) => ({ host: s.host.trim(), port: Number(s.port), tls: s.tls, accept_invalid_certs: s.tls !== 'none' && s.insecure })

/**
 * The `mail_account_put` payload: `password` is the secret NAME only, never the password. `watch` round-trips what the
 * list returned; a new or never-watched account omits it while on (the default) and sends it only to turn watching off.
 */
export function toAccount(f: MailForm): MailAccountInput {
  const out: MailAccountInput = {
    name: f.name.trim(),
    address: f.address.trim(),
    kind: f.kind,
    password: f.secretName.trim(),
    auth: f.auth,
  }
  const display = f.displayName.trim()
  if (display) out.display_name = display
  const user = f.username.trim()
  if (user) out.username = user
  if (f.kind === 'jmap') {
    const url = f.sessionUrl.trim()
    if (url || f.jmapInsecure) out.jmap = { session_url: url || null, accept_invalid_certs: f.jmapInsecure }
  } else {
    out.imap = serverOut(f.imap)
    out.smtp = serverOut(f.smtp)
    const pin = f.tlsPinSha256.trim()
    if (pin) out.tls = { pin_sha256: pin }
  }
  const watch = withWatch(f.original?.watch, f.watch)
  if (watch) out.watch = watch
  return out
}

/** The `watch` to send for `enabled`, keeping the account's mailboxes and interval; `undefined` = leave it absent (on). */
export function withWatch(current: MailWatch | null | undefined, enabled: boolean): MailWatch | undefined {
  if (current) return { ...current, enabled }
  return enabled ? undefined : { ...DEFAULT_WATCH, enabled: false }
}

/** `a` as returned by the list, with watching turned on or off — the payload of the list's toggle. */
export function toggledWatch(a: MailAccount, enabled: boolean): MailAccountInput {
  const { watch: _old, ...rest } = a
  const watch = withWatch(a.watch, enabled)
  return watch ? { ...rest, watch } : rest
}
