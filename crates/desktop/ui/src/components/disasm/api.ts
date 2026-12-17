// The disassembly tile's transport (docs/design/disasm-tile-contract.md): the engine's own `file_inspect` /
// `file_query` tools through `session_call_tool`, always with `format: "binary"`. Addresses and offsets stay the hex
// strings the engine sends (64-bit values do not survive a JS number); `big` compares them.

/** What `session_call_tool` answers (`ToolOutput`). */
export interface ToolReply {
  content: string
  is_error: boolean
  structured: unknown
}

/** `session_call_tool(session, name, args)` bound to a session. */
export type CallTool = (name: 'file_inspect' | 'file_query', args: Record<string, unknown>) => Promise<ToolReply>

/** The standard `file_*` envelope; `summary` is the op's own shape. */
export interface Envelope<S> {
  format: string
  op: string
  summary: S
  outputs: { path: string; mime?: string; role?: string | null }[]
  truncated: boolean
}

export type Flow = 'next' | 'jump' | 'cond_jump' | 'indirect_jump' | 'call' | 'indirect_call' | 'return' | 'interrupt' | 'stop'

export interface DisasmRow {
  addr: string
  offset: string | null
  bytes: string
  text: string
  flow: Flow
  target?: string
  note?: string
  invalid?: boolean
}

export interface DisasmPage {
  kind: 'disasm'
  arch: string
  syntax: string
  section?: string
  start?: string
  end?: string | null
  instructions?: number
  bounded_by?: 'symbol' | 'section' | 'count'
  symbol?: string
  symbol_size?: number
  more?: boolean
  next_address?: string | null
  warning?: string | null
  note?: string | null
  rows?: DisasmRow[]
  /** Text mode and wasm (`syntax: "wat"`). */
  listing?: string
  function_index?: number
}

export interface CfgBlock {
  id: number
  start: string
  end: string
  insns: number
  terminator: Flow
  rows?: DisasmRow[]
}

export interface CfgEdge {
  from: number
  to: number
  kind: 'taken' | 'not_taken' | 'jump' | 'fallthrough'
}

export interface Cfg {
  kind: 'cfg'
  arch: string
  start: string
  symbol: string | null
  bounded_by?: string
  blocks: CfgBlock[]
  edges: CfgEdge[]
  external_branches?: { from: number; target: string; name?: string | null }[]
  calls?: { target: string; name?: string | null }[]
  indirect_jumps?: number
}

/** `functions` / `symbols` rows (row values are strings). wasm rows: `{index, name, kind, offset, size}`. */
export interface FunctionRow {
  name: string
  raw_name?: string
  addr?: string
  size: string
  section?: string
  offset: string
  kind: string
  index?: string
}

export interface Table<R> {
  kind: string
  total: number
  rows: R[]
  note?: string
  capped_at?: number | null
}

export interface SectionRow {
  name: string
  addr: string
  size: string
  offset: string
  kind: string
}

/** Imports / exports rows differ per container; every value is a string. */
export type NamedRow = Record<string, string>

export interface HexRow {
  offset: string
  addr: string | null
  hex: string
  ascii: string
}

export interface HexDump {
  kind: 'hexdump'
  offset: string
  length: number
  file_size: number
  rows: HexRow[]
  note?: string
}

export interface StringRow {
  offset: string
  addr: string
  section: string
  encoding: 'ascii' | 'utf16le'
  text: string
}

export interface Resolved {
  kind: 'resolve'
  address?: string
  section: string | null
  offset: string | null
  symbol?: string | null
  symbol_offset?: number | null
  symbol_addr?: string | null
  import?: string | null
  mode?: string | null
}

export interface Inspect {
  container: string
  arch: string
  bits?: number
  endian?: string
  kind?: string
  entry?: string | null
  entry_symbol?: string | null
  sections?: { name: string; addr: string; size: number; kind: string; offset: string; entropy?: number }[]
  symbols?: { defined?: number; functions?: number }
  slices?: { arch: string; offset: string; size: number }[]
  slice?: string
  [key: string]: unknown
}

export type ErrorKind = 'unsupported' | 'bad arguments' | 'parse error' | 'too large' | 'timed out' | 'unavailable' | 'other'

/** A failed call: `kind` from the engine's message (`formats-tools::error_message`), `message` its text. */
export class BinaryError extends Error {
  constructor(
    readonly kind: ErrorKind,
    message: string,
  ) {
    super(message)
    this.name = 'BinaryError'
  }
}

/** The error class of one `file_*` failure text; the engine prefixes `<tool> <path> (format binary): `. */
export function classify(message: string): ErrorKind {
  if (/: unsupported: /.test(message)) return 'unsupported'
  if (/: bad arguments: /.test(message)) return 'bad arguments'
  if (/: the file could not be parsed: /.test(message)) return 'parse error'
  if (/: too large: /.test(message)) return 'too large'
  if (/: timed out after /.test(message)) return 'timed out'
  if (/unknown tool|unknown format|not offered|turned off/.test(message)) return 'unavailable'
  return 'other'
}

/** The part after the tool/path prefix and before the trailing schema hint: what the user should read. */
export function shortMessage(message: string): string {
  const m = /\(format binary\): (.*)$/s.exec(message)
  const body = (m ? m[1]! : message).trim()
  return body.replace(/\. Call file_formats.*$/s, '').replace(/^bad arguments: /, '').replace(/^unsupported: /, '').replace(/^the file could not be parsed: /, '')
}

/** Rows a call may return before the engine truncates; the tile sends `max_rows >= count`. */
export const MAX_ROWS = 100_000

export interface BinaryClient {
  readonly path: string
  readonly arch: string | undefined
  inspect(): Promise<Inspect>
  query<S>(args: Record<string, unknown>, maxRows?: number): Promise<Envelope<S>>
}

/** A client for one file (and one universal Mach-O slice, `arch`). Every call carries `path` and `format: "binary"`. */
export function binaryClient(call: CallTool, path: string, arch?: string): BinaryClient {
  const run = async <S>(tool: 'file_inspect' | 'file_query', args: Record<string, unknown>, maxRows?: number): Promise<Envelope<S>> => {
    const a = arch ? { ...args, arch } : args
    let reply: ToolReply
    try {
      reply = await call(tool, { path, format: 'binary', args: a, ...(maxRows ? { max_rows: Math.min(maxRows, MAX_ROWS) } : {}) })
    } catch (e) {
      const text = e instanceof Error ? e.message : String(e)
      throw new BinaryError(classify(text) === 'other' ? 'unavailable' : classify(text), text)
    }
    if (reply.is_error || !reply.structured) throw new BinaryError(classify(reply.content), reply.content)
    return reply.structured as Envelope<S>
  }
  return {
    path,
    arch,
    inspect: () => run<Inspect>('file_inspect', {}).then((e) => e.summary),
    query: (args, maxRows) => run('file_query', args, maxRows),
  }
}

/** `"0x1130"` → `0x1130n`; `null` for anything that is not a number. */
export function big(v: string | null | undefined): bigint | null {
  if (v == null) return null
  const s = v.trim().replace(/_/g, '')
  if (!s) return null
  try {
    if (/^0x[0-9a-f]+$/i.test(s)) return BigInt(s)
    if (/^[0-9]+$/.test(s)) return BigInt(s)
  } catch {
    return null
  }
  return null
}

/** `0x1130n` → `"0x1130"` (the engine's spelling). */
export const hex = (v: bigint): string => `0x${v.toString(16)}`
