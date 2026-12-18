// 197 §3: the engine's surface-fence scanner (`surface_fences`, `crates/agent/src/context.rs`), ported line for line so a
// fence index the engine issues names the fence the transcript draws. A fence opens on a line that starts (no indent)
// with three or more backticks or tildes immediately followed by its info string (a backtick opener's info holds no
// backtick). It closes at the next line made of the same character, at least as many, then only whitespace; an unclosed
// fence runs to the end of the text. Only info strings exactly `json-render`, `openui`, `mermaid` or `typst` (trailing
// whitespace aside) are surface fences and counted. Every other fence (```rust, a bare ```) is skipped whole: a
// surface-looking line inside it is content. `\r\n` line ends are accepted.

export type SurfaceLanguage = 'json-render' | 'openui' | 'mermaid' | 'typst'

/** One surface fence: its language and its body (the text between the fence lines, as the engine slices it). */
export type SurfaceFence = { language: SurfaceLanguage; body: string }

/** One surface fence with its span in the source text (`start` = opening fence line start, `end` = after closing fence line or `text.length`). */
export type SurfaceFenceSpan = SurfaceFence & { start: number; end: number; closed: boolean }

const SURFACE: readonly SurfaceLanguage[] = ['json-render', 'openui', 'mermaid', 'typst']

const PLACEHOLDER: Record<SurfaceLanguage, string> = {
  'json-render': '◌ diagram omitted',
  mermaid: '◌ diagram omitted',
  openui: '◌ interactive view omitted',
  typst: '◌ typeset block omitted',
}

const isSurface = (info: string): info is SurfaceLanguage => (SURFACE as readonly string[]).includes(info)

type OpenFence = { c: string; run: number; info: string; rawInfo: string; start: number; body: number }

function scanSurfaceFences(text: string): { spans: SurfaceFenceSpan[]; trailingOpenerStart: number | null } {
  const spans: SurfaceFenceSpan[] = []
  let open: OpenFence | null = null
  let at = 0
  for (const line of text.split(/(?<=\n)/)) {
    const start = at
    at += line.length
    const bare = line.replace(/[\r\n]+$/, '')
    const lead = (c: string) => {
      let n = 0
      while (bare[n] === c) n++
      return n
    }
    if (!open) {
      const c = bare[0]
      if (c !== '`' && c !== '~') continue
      const run = lead(c)
      const rawInfo = bare.slice(run)
      const info = rawInfo.trimEnd()
      if (run >= 3 && !(c === '`' && info.includes('`'))) open = { c, run, info, rawInfo, start, body: at }
      continue
    }
    const n = lead(open.c)
    if (n >= open.run && bare.slice(n).trim() === '') {
      if (isSurface(open.info)) {
        spans.push({
          language: open.info,
          body: text.slice(open.body, start),
          start: open.start,
          end: at,
          closed: true,
        })
      }
      open = null
    }
  }
  let trailingOpenerStart: number | null = null
  if (open) {
    if (isSurface(open.info)) {
      spans.push({
        language: open.info,
        body: text.slice(open.body),
        start: open.start,
        end: text.length,
        closed: false,
      })
    } else if (
      open.body === text.length &&
      !text.endsWith('\n') &&
      !text.endsWith('\r') &&
      SURFACE.some((lang) => lang.startsWith(open.rawInfo))
    ) {
      trailingOpenerStart = open.start
    }
  }
  return { spans, trailingOpenerStart }
}

/** The surface fences of one text with their `[start, end)` spans in `text`, in order. */
export function surfaceFenceSpans(text: string): SurfaceFenceSpan[] {
  return scanSurfaceFences(text).spans
}

/** The surface fences of one text, in order; `index` in a `fence` target is the position in this list. */
export function surfaceFences(text: string): SurfaceFence[] {
  return surfaceFenceSpans(text).map(({ language, body }) => ({ language, body }))
}

/**
 * Replace each surface fence (`json-render`, `mermaid`, `openui`, `typst`) with a short single-line placeholder,
 * collapse 3+ consecutive newlines around replacements to a blank line, drop a trailing incomplete surface
 * fence opener at EOF (with no newline after it), and trim the result. Non-surface fences stay untouched.
 */
export function omitSurfaceFences(text: string): string {
  const { spans, trailingOpenerStart } = scanSurfaceFences(text)
  const end = trailingOpenerStart ?? text.length
  if (spans.length === 0) return text.slice(0, end).trim()

  let out = ''
  let cursor = 0
  let afterReplacement = false

  const appendChunk = (chunk: string) => {
    if (!afterReplacement) {
      out += chunk
      return
    }
    const trailing = out.match(/(?:\r?\n)+$/)?.[0] ?? ''
    const leading = chunk.match(/^(?:\r?\n)+/)?.[0] ?? ''
    const breaks = (trailing.match(/\n/g)?.length ?? 0) + (leading.match(/\n/g)?.length ?? 0)
    if (breaks >= 3) {
      out = out.slice(0, out.length - trailing.length) + '\n\n' + chunk.slice(leading.length)
    } else {
      out += chunk
    }
    afterReplacement = false
  }

  for (const span of spans) {
    appendChunk(text.slice(cursor, span.start))
    const trailing = out.match(/(?:\r?\n)+$/)?.[0] ?? ''
    if ((trailing.match(/\n/g)?.length ?? 0) >= 3) {
      out = out.slice(0, out.length - trailing.length) + '\n\n'
    }
    out += `${PLACEHOLDER[span.language]}\n`
    cursor = span.end
    afterReplacement = true
  }

  appendChunk(text.slice(cursor, end))
  return out.trim()
}
