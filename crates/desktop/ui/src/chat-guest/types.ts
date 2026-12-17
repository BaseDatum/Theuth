// Design 251 §2–§4: the hand-written mirror of the guest protocol. It stays hand-written on purpose (§7): the guest
// bundle must not import the owner RPC bindings, and the frame protocol is not JSON-RPC. Change it only together with
// the contract.

// ── §2 (the subset a guest ever sees) ──────────────────────────────────────────────────────────────────────────────

export type ChatShareMode = 'observe' | 'interact'

// ── §3 HTTP: POST /c/api/open, POST /c/api/join ────────────────────────────────────────────────────────────────────

export type OpenRequest = { token: string }
/** §6 T1: a share with a key answers only `{key, mode}` until the key is accepted (the chat host cuts the answer):
 * no title, no id, nothing about the chat. The welcome frame brings the title after the join. */
export type OpenOk =
  | { key: true; mode: ChatShareMode }
  | { key: false; share: string; mode: ChatShareMode; title: string; expires_ms: number }

export type JoinRequest = { token: string; key: string | null; name: string }
export type JoinOk = { grant: string; guest: string; expires_ms: number }

/** Every non-200 body of `/c/api/*`. `left` rides on `bad_key`, `retry_ms` on `locked`. */
export type ApiError =
  | { error: 'gone' }
  | { error: 'bad_key'; left: number }
  | { error: 'locked'; retry_ms: number }
  | { error: 'rate_limited'; retry_ms?: number }

// ── §4 projection ──────────────────────────────────────────────────────────────────────────────────────────────────

export type FileRef = { handle: string; name: string; mime: string; bytes: number }

export type Author =
  | { kind: 'owner' }
  | { kind: 'guest'; guest: string; name: string }
  | { kind: 'external'; label: string }

export type ToolStatus = 'ok' | 'error' | 'running'

export type GuestTool = {
  kind: 'tool'
  call_id: string
  name: string
  title: string
  status: ToolStatus
  /** Redacted JSON, truncated to 4 KiB engine-side. */
  args: unknown
  /** Redacted text, truncated to 8 KiB engine-side. */
  result: string | null
  files: FileRef[]
}

/** History entries (`GuestEntry`, tagged by `kind`). */
export type GuestEntry =
  | { kind: 'user'; id: string; at: number; text: string; author: Author; files: FileRef[] }
  | { kind: 'assistant'; id: string; at: number; text: string }
  | GuestTool
  | { kind: 'redacted'; call_id: string; label: string }
  /** §4 / §10 Q4: an MCP app (`what: "app"`) or HTML page (`"page"`) the guest view does not render in v1. */
  | { kind: 'placeholder'; what: string; call_id?: string }
  | { kind: 'compacted'; at: number }
  | { kind: 'error'; at: number; text: string }
  | { kind: 'interrupted'; at: number }

/** Live events (`GuestEvent`, tagged by `kind`). */
export type GuestEvent =
  | { kind: 'turn_started'; author: Author }
  | { kind: 'assistant_text'; id: string; text: string }
  | { kind: 'status'; status: 'thinking' }
  | GuestTool
  | { kind: 'redacted'; call_id: string; label: string }
  | { kind: 'turn_finished' }
  | { kind: 'error'; text: string }
  | { kind: 'queue'; count: number }
  | { kind: 'title'; title: string }
  | { kind: 'subagent'; name: string }
  | { kind: 'approval_wait'; call_id: string; tool: string }
  | { kind: 'approval_done'; call_id: string; allowed: boolean }
  /** History-shaped rows the engine may also stream live (a user turn, a finished reply). */
  | Extract<GuestEntry, { kind: 'user' | 'assistant' | 'placeholder' | 'compacted' | 'interrupted' }>

// ── §3 WebSocket frames ────────────────────────────────────────────────────────────────────────────────────────────

export type ClientFrame =
  | { t: 'hello'; grant: string; after: number | null }
  | { t: 'history'; before: string | null; limit: number }
  | { t: 'send'; id: string; text: string }
  | { t: 'name'; name: string }
  | { t: 'ping' }

export type PresenceViewer = { guest: string; name: string; me: boolean }

export type ErrorCode = 'bad_frame' | 'not_allowed' | 'rate_limited' | 'too_large' | 'busy'

export type ClosedReason = 'revoked' | 'expired' | 'locked' | 'switch_off' | 'stopped' | 'session_deleted' | 'replaced'

export type SentState = 'queued' | 'started' | 'rejected'

export type ServerFrame =
  | {
      t: 'welcome'
      guest: string
      mode: ChatShareMode
      title: string
      expires_ms: number
      running: boolean
      seq: number
      viewers: number
    }
  | { t: 'history'; entries: GuestEntry[]; before: string | null }
  | { t: 'event'; seq: number; ev: GuestEvent }
  | { t: 'presence'; count: number; viewers: PresenceViewer[] }
  | { t: 'sent'; id: string; state: SentState; reason: string | null }
  | { t: 'error'; code: ErrorCode; msg: string }
  | { t: 'closed'; reason: ClosedReason }
  | { t: 'pong' }

/** §3 close codes after `closed`, plus the protocol refusals. */
export const CLOSE = {
  revoked: 4001,
  expired: 4002,
  locked: 4003,
  stopped: 4004,
  session_deleted: 4005,
  refused: 4400,
  no_hello: 4401,
  idle: 4408,
  slow: 4409,
  flood: 4429,
} as const

/** The close code → reason for a socket that closed without (or before we read) a `closed` frame. */
export function reasonForClose(code: number): ClosedReason | null {
  switch (code) {
    case CLOSE.revoked:
      return 'revoked'
    case CLOSE.expired:
      return 'expired'
    case CLOSE.locked:
      return 'locked'
    case CLOSE.stopped:
      return 'stopped'
    case CLOSE.session_deleted:
      return 'session_deleted'
    default:
      return null
  }
}

/** §3 limits the client honours before the engine has to refuse. */
export const LIMITS = {
  historyPage: 50,
  sendBytes: 16_384,
  nameChars: 40,
  pingMs: 25_000,
} as const
