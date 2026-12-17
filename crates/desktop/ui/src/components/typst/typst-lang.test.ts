import { StringStream } from '@codemirror/language'
import { describe, expect, test } from 'vitest'
import { typstParser } from './typst-lang'

/** `[text, style]` per token, whitespace-only tokens dropped, across lines. */
function tokens(src: string): [string, string | null][] {
  const state = typstParser.startState!(2)
  const out: [string, string | null][] = []
  for (const line of src.split('\n')) {
    const stream = new StringStream(line, 2, 2)
    while (!stream.eol()) {
      const style = typstParser.token(stream, state)
      const text = line.slice(stream.start, stream.pos)
      if (stream.pos === stream.start) throw new Error(`no progress at ${stream.pos} in ${line}`)
      stream.start = stream.pos
      if (text.trim()) out.push([text, style])
    }
  }
  return out
}

const styleOf = (src: string, text: string) => tokens(src).find(([t]) => t === text)?.[1]

describe('typst-lang', () => {
  test('headings, strong, emphasis, labels and links in markup', () => {
    expect(tokens('= Results')).toEqual([['= Results', 'heading']])
    expect(tokens('  == Deeper')).toEqual([['  == Deeper', 'heading']])
    expect(styleOf('a *bold* b', '*bold*')).toBe('strong')
    expect(styleOf('a _soft_ b', '_soft_')).toBe('emphasis')
    expect(styleOf('see @fig-1 and <intro>', '@fig-1')).toBe('labelName')
    expect(styleOf('see @fig-1 and <intro>', '<intro>')).toBe('labelName')
    expect(styleOf('at https://typst.app/docs now', 'https://typst.app/docs')).toBe('link')
    // An underscore inside a word is text, not emphasis.
    expect(tokens('snake_case_name').every(([, s]) => s !== 'emphasis')).toBe(true)
  })

  test('comments: line, nested block, in code', () => {
    expect(tokens('text // note')).toContainEqual(['// note', 'comment'])
    const nested = tokens('/* a /* b */ still\nmore */ after')
    expect(nested.slice(0, 2).map(([, s]) => s)).toEqual(['comment', 'comment'])
    expect(nested.at(-1)).toEqual(['after', null])
    expect(styleOf('#let x = 1 // why', '// why')).toBe('comment')
  })

  test('# code: statements to the end of the line, calls, strings, numbers with units', () => {
    const t = tokens('#set text(size: 11pt, font: "Inter")\nplain')
    expect(t[0]).toEqual(['#set', 'keyword'])
    expect(t).toContainEqual(['text', 'variableName.function'])
    expect(t).toContainEqual(['size', 'propertyName'])
    expect(t).toContainEqual(['11pt', 'number'])
    expect(t).toContainEqual(['"Inter"', 'string'])
    // The statement ended with its line: the next line is markup again.
    expect(t.at(-1)).toEqual(['plain', null])
  })

  test('an expression chain ends where it stops continuing', () => {
    const t = tokens('Call #emph[soft].body then more')
    expect(t).toContainEqual(['#emph', 'variableName.function'])
    expect(t).toContainEqual(['soft', null])
    expect(t).toContainEqual(['.body', 'propertyName'])
    expect(t.at(-1)).toEqual(['more', null])
    expect(tokens('#none here')).toEqual([['#none', 'atom'], ['here', null]])
  })

  test('code blocks span lines until their brace closes; content blocks are markup', () => {
    const t = tokens('#let f(x) = {\n  if x > 1 { [*big*] } else { none }\n}\nafter')
    expect(t).toContainEqual(['if', 'keyword'])
    expect(t).toContainEqual(['else', 'keyword'])
    expect(t).toContainEqual(['*big*', 'strong'])
    expect(t).toContainEqual(['none', 'atom'])
    expect(t.at(-1)).toEqual(['after', null])
  })

  test('math: delimiters, symbols, variables, embedded strings, multi-line display', () => {
    const t = tokens('$ sum_(i=1)^n x_i = "total" $ done')
    expect(t[0]).toEqual(['$', 'meta'])
    expect(t).toContainEqual(['sum', 'string.special'])
    expect(t).toContainEqual(['x', 'variableName.special'])
    expect(t).toContainEqual(['"total"', 'string'])
    expect(t.at(-1)).toEqual(['done', null])
    const display = tokens('$\n  alpha + 1\n$\ntext')
    expect(display).toContainEqual(['alpha', 'string.special'])
    expect(display.at(-1)).toEqual(['text', null])
  })

  test('raw: inline and fenced blocks stay monospace until closed', () => {
    expect(styleOf('use `let x` here', '`let x`')).toBe('monospace')
    const t = tokens('```rust\nfn main() { /* no */ }\n```\n= After')
    expect(t.slice(0, 3).every(([, s]) => s === 'monospace')).toBe(true)
    expect(t.at(-1)).toEqual(['= After', 'heading'])
  })

  test('escapes and list markers', () => {
    expect(styleOf('price \\$5', '\\$')).toBe('escape')
    expect(tokens('- item')[0]).toEqual(['-', 'list'])
    expect(tokens('+ step')[0]).toEqual(['+', 'list'])
  })
})
