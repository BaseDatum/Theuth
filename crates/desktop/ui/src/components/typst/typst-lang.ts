// Design 250 §7: Typst highlighting for the document pane's CodeMirror (`@codemirror/language-data` has none). A stream
// tokenizer over a mode stack: markup (the root, or a `[…]` content block), code (`#let …` to the end of its line,
// `#{…}`/`#(…)` to the matching closer, `#name…` while a call/field/content chain continues) and `$…$` math.
// Token names are `@lezer/highlight` tag names (`variableName.function` = `tags.function(tags.variableName)`).
import { HighlightStyle, StreamLanguage, type StreamParser, type StringStream, syntaxHighlighting } from '@codemirror/language'
import { tags } from '@lezer/highlight'

type Frame =
  | { m: 'markup'; close: boolean }
  | { m: 'code'; depth: number; end: 'line' | 'block' | 'expr' }
  | { m: 'math' }

export type TypstState = {
  stack: Frame[]
  /** Open block-comment nesting (Typst block comments nest). */
  comment: number
  /** Backticks of the open raw block's fence; 0 outside one. */
  raw: number
}

const KEYWORD = /^(let|set|show|import|include|if|else|for|in|while|break|continue|return|context|as|not|and|or)$/
const STATEMENTS = /^(let|set|show|import|include|if|for|while|return|context|break|continue)\b/
const ATOM = /^(none|auto|true|false)$/
const IDENT = /^[A-Za-z_][\w-]*/
const NUMBER = /^(\d+\.?\d*|\.\d+)(e[+-]?\d+)?(pt|mm|cm|in|em|fr|deg|rad|%)?/
const OPERATOR = /^(=>|==|!=|<=|>=|\+=|-=|\*=|\/=|\.\.|[-+*/=<>!])/

const top = (s: TypstState): Frame => s.stack[s.stack.length - 1]!
const pop = (s: TypstState) => {
  if (s.stack.length > 1) s.stack.pop()
}

function blockComment(stream: StringStream, state: TypstState): string {
  while (!stream.eol()) {
    if (stream.match('/*')) state.comment++
    else if (stream.match('*/')) {
      if (--state.comment === 0) break
    } else stream.next()
  }
  return 'comment'
}

/** `//` and `/*`, shared by every mode. */
function comment(stream: StringStream, state: TypstState): string | null {
  if (stream.match('//')) {
    stream.skipToEnd()
    return 'comment'
  }
  if (stream.match('/*')) {
    state.comment = 1
    return blockComment(stream, state)
  }
  return null
}

function string(stream: StringStream): string {
  stream.next()
  let escaped = false
  while (!stream.eol()) {
    const ch = stream.next()
    if (ch === '"' && !escaped) break
    escaped = !escaped && ch === '\\'
  }
  return 'string'
}

/** `#` in markup or math: a statement, a block, or an expression chain. */
function hash(stream: StringStream, state: TypstState): string {
  stream.next()
  if (stream.match(STATEMENTS)) {
    state.stack.push({ m: 'code', depth: 0, end: 'line' })
    return 'keyword'
  }
  const ch = stream.peek()
  if (ch === '{' || ch === '(') {
    state.stack.push({ m: 'code', depth: 0, end: 'block' })
    return 'meta'
  }
  const ident = stream.match(IDENT) as RegExpMatchArray | null
  if (!ident) return 'meta'
  state.stack.push({ m: 'code', depth: 0, end: 'expr' })
  if (ATOM.test(ident[0])) return 'atom'
  const next = stream.peek()
  return next === '(' || next === '[' ? 'variableName.function' : 'variableName'
}

function markup(stream: StringStream, state: TypstState, f: Extract<Frame, { m: 'markup' }>): string | null {
  if (stream.sol()) {
    if (stream.match(/^\s*=+(?=\s|$)/)) {
      stream.skipToEnd()
      return 'heading'
    }
    if (stream.match(/^\s*([-+]|\d+\.)(?=\s)/)) return 'list'
  }
  if (stream.eatSpace()) return null
  const ch = stream.peek()!
  if (ch === ']' && f.close) {
    stream.next()
    pop(state)
    return 'squareBracket'
  }
  if (ch === '[') {
    // Brackets balance inside content: `[a [b] c]` closes at the last `]`.
    stream.next()
    state.stack.push({ m: 'markup', close: true })
    return null
  }
  if (stream.match(/^https?:\/\/[^\s\])>]+/)) return 'link'
  const c = comment(stream, state)
  if (c) return c
  if (ch === '\\') {
    stream.next()
    stream.next()
    return 'escape'
  }
  const fence = stream.match(/^`{3,}/) as RegExpMatchArray | null
  if (fence) {
    const n = fence[0].length
    const close = stream.string.indexOf('`'.repeat(n), stream.pos)
    if (close >= 0) stream.pos = close + n
    else {
      state.raw = n
      stream.skipToEnd()
    }
    return 'monospace'
  }
  if (ch === '`') {
    stream.next()
    const close = stream.string.indexOf('`', stream.pos)
    stream.pos = close >= 0 ? close + 1 : stream.string.length
    return 'monospace'
  }
  if (ch === '$') {
    stream.next()
    state.stack.push({ m: 'math' })
    return 'meta'
  }
  if (ch === '#') return hash(stream, state)
  if (stream.match(/^<[\w\-:.]+>/) || stream.match(/^@[\w\-:.]*\w/)) return 'labelName'
  const before = stream.string[stream.pos - 1] ?? ' '
  const boundary = !/[\p{L}\p{N}]/u.test(before)
  if (boundary && stream.match(/^\*[^*\n]+\*/)) return 'strong'
  if (boundary && stream.match(/^_[^_\n]+_/)) return 'emphasis'
  if (stream.match(/^[\p{L}\p{N}]+/u)) return null
  stream.next()
  return null
}

function code(stream: StringStream, state: TypstState, f: Extract<Frame, { m: 'code' }>): string | null {
  // An expression chain (`#f(x)[y].z`) ends at the first character that does not continue it.
  if (f.end === 'expr' && f.depth === 0) {
    const ch = stream.peek()
    if (ch !== '(' && ch !== '[' && !stream.match(/^\.[A-Za-z_]/, false)) {
      pop(state)
      return token(stream, state)
    }
  }
  if (stream.eatSpace()) return null
  const c = comment(stream, state)
  if (c) return c
  const ch = stream.peek()!
  if (ch === '"') return string(stream)
  if (ch === '[') {
    stream.next()
    state.stack.push({ m: 'markup', close: true })
    return 'squareBracket'
  }
  if (ch === '{' || ch === '(') {
    stream.next()
    f.depth++
    return ch === '{' ? 'brace' : 'paren'
  }
  if (ch === '}' || ch === ')') {
    stream.next()
    f.depth = Math.max(0, f.depth - 1)
    if (f.end === 'block' && f.depth === 0) pop(state)
    return ch === '}' ? 'brace' : 'paren'
  }
  if (ch === '$') {
    stream.next()
    state.stack.push({ m: 'math' })
    return 'meta'
  }
  // A field or method of the value before it: `.body`, `.map(…)`.
  if (stream.match(/^\.[A-Za-z_][\w-]*/)) {
    const next = stream.peek()
    return next === '(' || next === '[' ? 'variableName.function' : 'propertyName'
  }
  if (stream.match(NUMBER)) return 'number'
  const ident = stream.match(IDENT) as RegExpMatchArray | null
  if (ident) {
    const word = ident[0]
    if (KEYWORD.test(word)) return 'keyword'
    if (ATOM.test(word)) return 'atom'
    const next = stream.peek()
    if (next === '(' || next === '[') return 'variableName.function'
    if (stream.match(/^\s*:(?!:)/, false)) return 'propertyName'
    return 'variableName'
  }
  if (stream.match(OPERATOR)) return 'operator'
  stream.next()
  return 'punctuation'
}

function math(stream: StringStream, state: TypstState): string | null {
  if (stream.eatSpace()) return null
  const ch = stream.peek()!
  if (ch === '$') {
    stream.next()
    pop(state)
    return 'meta'
  }
  const c = comment(stream, state)
  if (c) return c
  if (ch === '"') return string(stream)
  if (ch === '#') return hash(stream, state)
  if (ch === '\\') {
    stream.next()
    stream.next()
    return 'escape'
  }
  if (stream.match(/^\d+(\.\d+)?/)) return 'number'
  // Single letters are variables; longer names are symbols and functions (`alpha`, `sum`, `frac`).
  if (stream.match(/^[A-Za-z][A-Za-z.]+/)) return 'string.special'
  if (stream.match(/^[A-Za-z]/)) return 'variableName.special'
  if (stream.match(/^[-+*/=<>^_&|!']+/)) return 'operator'
  stream.next()
  return null
}

function token(stream: StringStream, state: TypstState): string | null {
  if (stream.sol()) {
    // A `#let …` statement ends with its line unless a bracket is still open.
    for (let f = top(state); f.m === 'code' && f.end === 'line' && f.depth === 0; f = top(state)) {
      if (state.stack.length === 1) break
      pop(state)
    }
  }
  if (state.comment > 0) return blockComment(stream, state)
  if (state.raw > 0) {
    const fence = '`'.repeat(state.raw)
    const close = stream.string.indexOf(fence, stream.pos)
    if (close < 0) stream.skipToEnd()
    else {
      stream.pos = close + state.raw
      state.raw = 0
    }
    return 'monospace'
  }
  const f = top(state)
  if (f.m === 'code') return code(stream, state, f)
  if (f.m === 'math') return math(stream, state)
  return markup(stream, state, f)
}

export const typstParser: StreamParser<TypstState> = {
  name: 'typst',
  startState: () => ({ stack: [{ m: 'markup', close: false }], comment: 0, raw: 0 }),
  copyState: (s) => ({ stack: s.stack.map((f) => ({ ...f })), comment: s.comment, raw: s.raw }),
  token,
  languageData: {
    commentTokens: { line: '//', block: { open: '/*', close: '*/' } },
    closeBrackets: { brackets: ['(', '[', '{', '"', '$'] },
  },
}

/** The language extension for CodeMirror. */
export const typstLanguage = StreamLanguage.define(typstParser)

/** Colours for the tags the shared editor theme leaves plain: calls, labels, math, escapes. */
export const typstHighlight = syntaxHighlighting(
  HighlightStyle.define([
    { tag: tags.function(tags.variableName), color: 'var(--chart-3)' },
    { tag: tags.labelName, color: 'var(--fg-accent)' },
    { tag: [tags.special(tags.string), tags.special(tags.variableName)], color: 'var(--chart-5)' },
    { tag: tags.escape, color: 'var(--fg-tertiary)' },
    { tag: tags.list, color: 'var(--fg-accent)' },
  ]),
)
