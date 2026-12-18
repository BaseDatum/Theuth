import { expect, test } from 'vitest'
import { omitSurfaceFences, surfaceFences, surfaceFenceSpans } from './surface-fences'

// Ported from the engine's `surface_fence_scanner_rule` (crates/agent/src/context.rs) and its `reply()` fixture: the
// desktop and the engine must agree on every fence index.
const langs = (text: string) => surfaceFences(text).map((f) => f.language)

test('surface_fence_scanner_rule', () => {
  const t =
    '```not``` a fence\n  ```mermaid\nindented: content\n``` mermaid\nspaced: other fence\n```\na\n~~~~mermaid\ngraph TD\n~~~\nstill inside\n~~~~~\nb\n```json-render \r\n{}\r\n```\r\nc\n```bash\n```openui\n```\n```openui\nroot = X()\n'
  expect(surfaceFences(t)).toEqual([
    // A shorter run of the same character is content.
    { language: 'mermaid', body: 'graph TD\n~~~\nstill inside\n' },
    // Trailing whitespace after the info string and `\r\n` line ends.
    { language: 'json-render', body: '{}\r\n' },
    // Unclosed: to the end of the text.
    { language: 'openui', body: 'root = X()\n' },
  ])
})

test('two in one reply; none in plain text or inside other fences', () => {
  const reply =
    'The branch is in.\n```json-render\n{"root":"a"}\n```\nTwo things:\n```mermaid\nsequenceDiagram\n  A->>B: hi\n```\n````rust\n```mermaid\nnot a fence\n```\n````\nDone.'
  expect(langs(reply)).toEqual(['json-render', 'mermaid'])
  expect(surfaceFences('```rust\n```mermaid\n```\n')).toEqual([])
  expect(surfaceFences('no fences')).toEqual([])
})

test('only the exact surface languages count; any other opener is tracked and skipped whole', () => {
  expect(langs('```\n```mermaid\n```\n```mermaid\nx\n```')).toEqual(['mermaid'])
  expect(langs('~~~~md\n```mermaid\nx\n```\n~~~~\n```openui\ny\n```')).toEqual(['openui'])
  expect(langs('```JSON-RENDER\n{}\n```')).toEqual([])
  expect(langs('``mermaid\nx\n``')).toEqual([])
  // A closer with text after it is content.
  expect(surfaceFences('```mermaid\n``` x\n```')).toEqual([{ language: 'mermaid', body: '``` x\n' }])
})

test('surfaceFenceSpans reports exact start/end indices and closed status', () => {
  const closed = 'Intro\n```json-render\n{"root":"a"}\n```\nOutro'
  const spans = surfaceFenceSpans(closed)
  expect(spans).toEqual([
    {
      language: 'json-render',
      body: '{"root":"a"}\n',
      start: 6,
      end: closed.indexOf('Outro'),
      closed: true,
    },
  ])
  expect(closed.slice(spans[0]!.start, spans[0]!.end)).toBe('```json-render\n{"root":"a"}\n```\n')

  const unclosed = 'Before\n~~~openui\nroot = Card()\n'
  expect(surfaceFenceSpans(unclosed)).toEqual([
    {
      language: 'openui',
      body: 'root = Card()\n',
      start: 7,
      end: unclosed.length,
      closed: false,
    },
  ])
})

test('typst fences count (250 §4); `typ` and `typst-x` do not', () => {
  const reply = 'Formula:\n```typst\n$ x = (-b plus.minus sqrt(b^2 - 4 a c)) / (2 a) $\n```\nand a chart:\n```mermaid\ngraph TD\n```\n```typ\nx\n```\n```typst-x\ny\n```\n~~~typst\n#table(columns: 2)[a][b]\n'
  expect(surfaceFences(reply)).toEqual([
    { language: 'typst', body: '$ x = (-b plus.minus sqrt(b^2 - 4 a c)) / (2 a) $\n' },
    { language: 'mermaid', body: 'graph TD\n' },
    { language: 'typst', body: '#table(columns: 2)[a][b]\n' },
  ])
  expect(surfaceFenceSpans(reply).map((s) => s.closed)).toEqual([true, true, false])
})

test('omitSurfaceFences replaces closed backtick and tilde surface fences with placeholders', () => {
  expect(omitSurfaceFences('```json-render\n{"root":"a","elements":{}}\n```')).toBe('◌ diagram omitted')
  expect(omitSurfaceFences('~~~mermaid\ngraph TD\n  A-->B\n~~~')).toBe('◌ diagram omitted')
  expect(omitSurfaceFences('```openui\nroot = Stack()\n```')).toBe('◌ interactive view omitted')
  expect(omitSurfaceFences('~~~~openui\nroot = Stack()\n~~~~')).toBe('◌ interactive view omitted')
  expect(omitSurfaceFences('```typst\n$ x^2 $\n```')).toBe('◌ typeset block omitted')
})

test('omitSurfaceFences handles unclosed surface fences to EOF', () => {
  expect(omitSurfaceFences('Working on it:\n```json-render\n{"root":"a"')).toBe('Working on it:\n◌ diagram omitted')
  expect(omitSurfaceFences('~~~openui\nroot = Card(')).toBe('◌ interactive view omitted')
  expect(omitSurfaceFences('```mermaid\ngraph LR\n  A --> B')).toBe('◌ diagram omitted')
})

test('omitSurfaceFences drops partial trailing surface opener without newline', () => {
  expect(omitSurfaceFences('Here is the chart:\n```json-r')).toBe('Here is the chart:')
  expect(omitSurfaceFences('Here is the chart:\n```mer')).toBe('Here is the chart:')
  expect(omitSurfaceFences('Here is the view:\n~~~op')).toBe('Here is the view:')
  expect(omitSurfaceFences('Here is the view:\n```')).toBe('Here is the view:')
  expect(omitSurfaceFences('```json-r')).toBe('')
  // Non-surface opener or opener with newline stays untouched.
  expect(omitSurfaceFences('Code:\n```rust')).toBe('Code:\n```rust')
  expect(omitSurfaceFences('Code:\n```json-r\nbody')).toBe('Code:\n```json-r\nbody')
  // Inside an unclosed non-surface fence, a partial surface opener is content, not dropped.
  expect(omitSurfaceFences('```rust\n```json-r')).toBe('```rust\n```json-r')
})

test('omitSurfaceFences handles prose+diagram+prose and collapses excess blank lines around replacements', () => {
  const single = 'Summary:\n```mermaid\ngraph TD\n  A-->B\n```\nNext steps.'
  expect(omitSurfaceFences(single)).toBe('Summary:\n◌ diagram omitted\nNext steps.')

  const spaced = 'Summary:\n\n\n```json-render\n{"root":"a"}\n```\n\n\n```openui\nroot = X()\n```\n\n\nNext steps.'
  expect(omitSurfaceFences(spaced)).toBe('Summary:\n\n◌ diagram omitted\n\n◌ interactive view omitted\n\nNext steps.')

  const crlf = 'Before\r\n\r\n\r\n```json-render \r\n{}\r\n```\r\n\r\n\r\nAfter'
  expect(omitSurfaceFences(crlf)).toBe('Before\n\n◌ diagram omitted\n\nAfter')
})

test('omitSurfaceFences leaves non-surface fences and nested surface fences untouched', () => {
  const rust = 'Look at this:\n```rust\nfn main() {\n  println!("hi");\n}\n```'
  expect(omitSurfaceFences(rust)).toBe(rust)

  const nestedBacktick = 'Example:\n````markdown\n```json-render\n{"root":"a"}\n```\n````\nDone.'
  expect(omitSurfaceFences(nestedBacktick)).toBe(nestedBacktick)

  const nestedTilde = '~~~markdown\n```json-render\n{"root":"a"}\n```\n~~~'
  expect(omitSurfaceFences(nestedTilde)).toBe(nestedTilde)
})
