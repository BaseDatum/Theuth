// 234-TEMP(wire): Temporary TypeScript shims mirroring docs/design/234-terminal-history-contract.md
// (§1, §4, §5, §7) until the Integrator runs `just wire-schema-accept` and `just ts-desktop-from-fixtures`.
// At integration, replace imports of these types with `@/rpc/bindings/*` and delete this file.

import type { Key } from '@/rpc/bindings/method.agent.input'
import type { CiteKind, JobView } from '@/rpc/bindings/method.agent.output'
import type { MatchRange } from '@/rpc/bindings/method.artifact.output'
import type { SearchCategory } from '@/rpc/bindings/method.rpc_2dcompose.input'
import type { Coverage, PageState, SearchGroup, SearchNotice } from '@/rpc/bindings/method.rpc_2dcompose.output'

// ---- §1 Core Domain Types (`crates/tools/src/terminal_history.rs`) ----

/** 26-char uppercase Crockford Base32 ULID: `^[0-9A-HJKMNP-TV-Z]{26}$`. */
export type TerminalRecordId = string

/** Which kind of non-cell terminal this record represents. */
export type TerminalKind = 'agent_pty' | 'owner_pty' | 'shell_job'

/** Lifecycle state of a recorded terminal. */
export type TerminalState = 'running' | 'settled' | 'lost'

/** Who produced an input event in `events.jsonl`. */
export type Actor =
  | { kind: 'owner' }
  | {
      kind: 'session'
      id: string
      /** Engine hosting that session (`""` on a lone engine). */
      engine: string
    }

/** OSC 133 mark kind mirrored on `TerminalEvent::Mark`. */
export type OscMarkKind = 'ready' | 'prompt_end' | 'start' | 'end'

/** One append-only event line in `<data_dir>/terminals/<ulid>/events.jsonl`. */
export type TerminalEvent =
  | {
      type: 'input'
      at_ms: number
      actor: Actor
      /** Scrubbed text sent; ALWAYS omitted/null when `suppressed_echo_off == true`. */
      text?: string | null
      /** Special keys sent; ALWAYS empty when `suppressed_echo_off == true`. */
      keys?: Key[]
      /** True when termios ECHO was off (or password prompt heuristic triggered); input omitted. */
      suppressed_echo_off?: boolean
      /** Logical byte offset in `raw.log` at the moment input was written. */
      raw_offset: number
    }
  | {
      type: 'resize'
      at_ms: number
      rows: number
      cols: number
      raw_offset: number
    }
  | {
      type: 'cwd'
      at_ms: number
      cwd: string
      raw_offset: number
    }
  | {
      type: 'mark'
      at_ms: number
      kind: OscMarkKind
      exit_code?: number | null
      raw_offset: number
    }
  | {
      type: 'exit'
      at_ms: number
      /** Same spelling as `JobExit::to_string()` (`exited <n>` | `timeout` | `killed` | `lost`). */
      exit: string
      raw_offset: number
    }

/** Canonical durable metadata row (`terminal_records` table). */
export interface TerminalRecord {
  id: TerminalRecordId
  kind: TerminalKind
  /** Mesh engine id where the process ran and where `<data_dir>/terminals/<id>/` lives (`""` on lone engine). */
  engine: string
  /** Who opened this terminal. */
  opener: Actor
  /** Owning session for `agent_pty` / `shell_job`; `null` for `owner_pty`. */
  session_id: string | null
  /** Live job/shell id on the owning engine (`"j3"`, `"main"`, etc.). */
  job_id: string | null
  /** Tool call id (`shell` / `start`) when started by a tool. */
  call_id: string | null
  /** Optional label (`start.name` or owner terminal name). */
  name: string | null
  /** Command line or login shell program. */
  command: string
  /** Initial working directory. */
  cwd: string
  /** Most recently observed working directory (updated via OSC 7 or `shell_cwd`). */
  last_cwd: string | null
  state: TerminalState
  /** Settlement outcome string (`exited 0`, `killed`, `timeout`, `lost`); `null` while running. */
  exit: string | null
  /** Parsed numeric exit code when `exit` is `exited <n>`. */
  exit_code: number | null
  started_ms: number
  ended_ms: number | null
  rows: number | null
  cols: number | null
  /** Privacy flag: always `true` for `agent_pty`/`shell_job`; `false` for `owner_pty` until touched by a session. */
  agent_visible: boolean
  /** Ordered, deduplicated sessions that created or made this terminal agent-visible. */
  visible_sessions: string[]
  /** Exempt from global retention eviction when `true`. */
  pinned: boolean
  /** True once at least one OSC 133 `C` mark segmented a command. */
  has_shell_integration: boolean
  /** Total logical raw bytes observed before truncation. */
  total_raw_bytes: number
  /** Total logical plain-text bytes observed before truncation. */
  total_plain_bytes: number
  /** Cumulative bytes dropped from the middle of `raw.log`. */
  raw_truncated_bytes: number
  /** Head bytes preserved before the middle-truncation sentinel. */
  raw_head_bytes: number
  /** True once `raw.log` was compressed to `raw.log.zst`. */
  raw_compressed: boolean
  /** Total on-disk bytes of `<data_dir>/terminals/<id>/` (used by global retention GC). */
  disk_bytes: number
  /** Bounded scrubbed plain-text summary (<= `summary_bytes`, default 32 KiB), replicated across the mesh. */
  plain_summary: string
  /** Updated unix ms (monotonic). */
  updated_ms: number
}

/** One segmented command inside a terminal (`terminal_commands` table). */
export interface TerminalCommand {
  /** 26-char Crockford Base32 ULID primary key. */
  id: string
  terminal_id: TerminalRecordId
  /** 1-based command sequence number within this terminal. */
  seq: number
  /** Scrubbed command text (between OSC 133 B and C, or fallback input line); `null` if unavailable. */
  command_text: string | null
  /** Working directory when the command ran (from OSC 7 or terminal `last_cwd`). */
  cwd: string | null
  /** Exit code from `OSC 133 ; D ; <code>`; `null` while running or if interrupted without D. */
  exit_code: number | null
  started_ms: number
  ended_ms: number | null
  /** Byte span in `raw.log` (uncompressed logical offsets). */
  raw_start: number
  raw_end: number | null
  /** Byte span in `plain.txt`. */
  plain_start: number
  plain_end: number | null
  /** Bounded scrubbed output preview (<= 2048 bytes, head+tail), replicated across the mesh. */
  output_preview: string
}

// ---- §4 Store / Paging Types (`crates/agent/src/store/terminals.rs`) ----

export interface TerminalCursor {
  started_ms: number
  id: TerminalRecordId
}

export interface TerminalListFilter {
  kind?: TerminalKind | null
  engine?: string | null
  session_id?: string | null
  state?: TerminalState | null
  pinned_only?: boolean
  agent_visible_only?: boolean
  query?: string | null
  before?: TerminalCursor | null
  limit?: number | null
}

export interface TerminalListPage {
  records: TerminalRecord[]
  next_cursor: TerminalCursor | null
  has_more: boolean
}

export type ReadStream = 'plain' | 'raw'

export interface TerminalReadPageReq {
  stream?: ReadStream
  /** Byte offset; `null`/omitted returns the last page (tail). */
  offset?: number | null
  /** Max bytes to return (default 16 KiB, clamped to 1..=65536). */
  limit?: number | null
  /** Restrict to the byte span of segmented command `seq`. */
  command_seq?: number | null
  /** Optional line filter (case-insensitive substring or regex when wrapped in `/…/`). */
  grep?: string | null
}

export interface TerminalReadPage {
  text: string
  start: number
  end: number
  total_bytes: number
  eof: boolean
  truncated_middle_bytes: number
  /** True if served from replicated `plain_summary` because owning engine was offline. */
  partial_remote_offline: boolean
  notice?: string | null
}

// ---- §5 Search Category & Hit Shape ----

export interface TerminalSearchHit {
  id: TerminalRecordId
  /** `theuth://terminals/<id>[#cmd-<seq>]` */
  href: string
  kind: TerminalKind
  engine: string
  session_id: string | null
  name: string | null
  command: string
  cwd: string
  state: TerminalState
  exit: string | null
  started_ms: number
  ended_ms: number | null
  pinned: boolean
  agent_visible: boolean
  /** Matched command seq if the best match fell inside a segmented command. */
  command_seq: number | null
  /** True if full transcript files reside on this engine; false if replicated summary only. */
  is_local_transcript: boolean
  snippet: string
  ranges: MatchRange[]
}

/** 234-TEMP(wire): `SearchCategory` extended with `'terminals'` until wire bindings regenerate. */
export type ExtendedSearchCategory = SearchCategory | 'terminals'

/** 234-TEMP(wire): `SearchPage<TerminalSearchHit>` matching `SearchGroup['page']`. */
export interface TerminalSearchPage {
  state: PageState
  coverage: Coverage
  hits: TerminalSearchHit[]
  has_more: boolean
  notices: SearchNotice[]
}

/** 234-TEMP(wire): `SearchGroup::Terminals` variant. */
export interface TerminalSearchGroup {
  category: 'terminals'
  page: TerminalSearchPage
}

/** 234-TEMP(wire): `SearchGroup` extended with `TerminalSearchGroup` until wire bindings regenerate. */
export type ExtendedSearchGroup = SearchGroup | TerminalSearchGroup

/** 234-TEMP(wire): `SearchResponse` carrying `ExtendedSearchGroup[]`. */
export interface ExtendedSearchResponse {
  groups: ExtendedSearchGroup[]
}

/** 234-TEMP(wire): `CiteKind` extended with `'terminals'` until wire bindings regenerate. */
export type ExtendedCiteKind = CiteKind | 'terminals'

/** 234-TEMP(wire): `JobView` extended with `terminal_id` (populated by L2/L3). */
export type JobViewWithTerminal = JobView & {
  terminal_id?: TerminalRecordId | null
}

// ---- §7 Owner RPCs (`crates/agent/src/rpc_terminals.rs`) ----

export interface TerminalHistoryReadReq extends TerminalReadPageReq {
  id: TerminalRecordId
  /** Internal mesh forwarding flag; owner clients leave false/omitted. */
  agent_scope?: boolean
}

export interface TerminalHistoryEventsResp {
  id: TerminalRecordId
  events: TerminalEvent[]
  next_index: number
  eof: boolean
  partial_remote_offline: boolean
}

/** 234-TEMP(wire): Owner RPC surface from contract §7 (`TerminalHistoryApi`). */
export interface TerminalHistoryApi {
  terminal_history_list(filter: TerminalListFilter): Promise<TerminalListPage>
  terminal_history_get(id: TerminalRecordId): Promise<TerminalRecord>
  terminal_history_read(req: TerminalHistoryReadReq): Promise<TerminalReadPage>
  terminal_history_events(
    id: TerminalRecordId,
    after_index?: number | null,
    limit?: number | null,
    agent_scope?: boolean | null,
  ): Promise<TerminalHistoryEventsResp>
  terminal_history_commands(id: TerminalRecordId): Promise<TerminalCommand[]>
  terminal_history_pin(id: TerminalRecordId, pinned: boolean): Promise<TerminalRecord>
  terminal_history_delete(id: TerminalRecordId): Promise<boolean>
}
