import { history, undo } from 'prosemirror-history'
import { type Node as PmNode, Schema } from 'prosemirror-model'
import { EditorState } from 'prosemirror-state'
import { describe, expect, test } from 'vitest'
import {
  type FindPluginMeta,
  createFindPlugin,
  findMatchesInDoc,
  findMatchesInText,
  findPluginKey,
  nearestMatchIndex,
  replaceActiveMatch,
  replaceAllMatches,
  wrapIndex,
} from './findPlugin'

const schema = new Schema({
  nodes: {
    doc: { content: 'block+' },
    paragraph: {
      content: 'inline*',
      group: 'block',
      toDOM: () => ['p', 0],
    },
    heading: {
      attrs: { level: { default: 1 } },
      content: 'inline*',
      group: 'block',
      toDOM: (node) => [`h${node.attrs.level}`, 0],
    },
    code_block: {
      content: 'text*',
      group: 'block',
      code: true,
      toDOM: () => ['pre', ['code', 0]],
    },
    blockquote: {
      content: 'block+',
      group: 'block',
      toDOM: () => ['blockquote', 0],
    },
    horizontal_rule: {
      group: 'block',
      toDOM: () => ['hr'],
    },
    text: { group: 'inline' },
    hard_break: {
      inline: true,
      group: 'inline',
      selectable: false,
      toDOM: () => ['br'],
    },
  },
  marks: {
    bold: { toDOM: () => ['strong', 0] },
    italic: { toDOM: () => ['em', 0] },
    link: {
      attrs: { href: { default: '' } },
      toDOM: (mark) => ['a', { href: mark.attrs.href }, 0],
    },
  },
})

const p = (...children: PmNode[]) => schema.nodes.paragraph.create(null, children)
const h1 = (text: string) => schema.nodes.heading.create({ level: 1 }, schema.text(text))
const code = (text: string) => schema.nodes.code_block.create(null, schema.text(text))
const bq = (...blocks: PmNode[]) => schema.nodes.blockquote.create(null, blocks)
const hr = () => schema.nodes.horizontal_rule.create()
const br = () => schema.nodes.hard_break.create()
const t = (text: string, marks: ReturnType<typeof schema.mark>[] = []) => schema.text(text, marks)

describe('findMatchesInText (pure string matching)', () => {
  test('empty query or empty text returns no matches', () => {
    expect(findMatchesInText('hello world', '')).toEqual([])
    expect(findMatchesInText('', 'hello')).toEqual([])
    expect(findMatchesInText('', '')).toEqual([])
  })

  test('case-insensitive by default, case-sensitive when enabled', () => {
    expect(findMatchesInText('Hello hello HELLO', 'hello')).toEqual([
      { start: 0, end: 5 },
      { start: 6, end: 11 },
      { start: 12, end: 17 },
    ])
    expect(findMatchesInText('Hello hello HELLO', 'hello', { caseSensitive: true })).toEqual([
      { start: 6, end: 11 },
    ])
  })

  test('overlapping patterns match non-overlapping left-to-right', () => {
    expect(findMatchesInText('aaaa', 'aa')).toEqual([
      { start: 0, end: 2 },
      { start: 2, end: 4 },
    ])
    expect(findMatchesInText('aaaaa', 'aa')).toEqual([
      { start: 0, end: 2 },
      { start: 2, end: 4 },
    ])
    expect(findMatchesInText('ababa', 'aba')).toEqual([{ start: 0, end: 3 }])
    expect(findMatchesInText('abababa', 'aba')).toEqual([
      { start: 0, end: 3 },
      { start: 4, end: 7 },
    ])
  })

  test('unicode: accented Latin, Greek, Cyrillic, CJK, and astral surrogate pairs', () => {
    expect(findMatchesInText('Café and CAFÉ and café', 'café')).toEqual([
      { start: 0, end: 4 },
      { start: 9, end: 13 },
      { start: 18, end: 22 },
    ])
    expect(findMatchesInText('Привет привет', 'привет')).toEqual([
      { start: 0, end: 6 },
      { start: 7, end: 13 },
    ])
    expect(findMatchesInText('日本語のテストとテスト', 'テスト')).toEqual([
      { start: 4, end: 7 },
      { start: 8, end: 11 },
    ])
    // Astral non-emoji surrogate pairs (UTF-16 length 2 each)
    const astral = '\u{1D400}\u{1D401}'
    const astralText = `a ${astral} b ${astral} c`
    const hits = findMatchesInText(astralText, astral)
    expect(hits.map((h) => astralText.slice(h.start, h.end))).toEqual([astral, astral])
    expect(hits).toEqual([
      { start: 2, end: 6 },
      { start: 9, end: 13 },
    ])
  })

  test('unicode length-changing case fold (Turkish İ -> i\\u0307) keeps original offsets accurate', () => {
    // '\u0130' (İ) has length 1, '\u0130'.toLowerCase() is 'i\u0307' (length 2).
    const text = '\u0130stanbul and cat'
    const hits = findMatchesInText(text, 'cat')
    expect(hits).toHaveLength(1)
    expect(text.slice(hits[0]!.start, hits[0]!.end)).toBe('cat')

    const istHits = findMatchesInText(text, '\u0130stanbul')
    expect(istHits).toHaveLength(1)
    expect(text.slice(istHits[0]!.start, istHits[0]!.end)).toBe('\u0130stanbul')
  })

  test('wholeWord respects ASCII and Unicode word boundaries and punctuation', () => {
    const text = 'cat catalog scatter (cat) cat_1 2cat "cat." cat-dog'
    const hits = findMatchesInText(text, 'cat', { wholeWord: true })
    expect(hits.map((h) => [h.start, h.end, text.slice(h.start, h.end)])).toEqual([
      [0, 3, 'cat'],
      [21, 24, 'cat'],
      [38, 41, 'cat'],
      [44, 47, 'cat'],
    ])

    // Unicode word boundary: 'café' must not match inside 'cafés'
    const fr = 'le café et les cafés, café!'
    const frHits = findMatchesInText(fr, 'café', { wholeWord: true })
    expect(frHits.map((h) => fr.slice(h.start, h.end))).toEqual(['café', 'café'])
    expect(frHits.map((h) => h.start)).toEqual([3, 22])

    // Query with trailing punctuation (e.g. c++): left word boundary still checked
    const cpp = 'use c++ not xc++'
    const cppHits = findMatchesInText(cpp, 'c++', { wholeWord: true })
    expect(cppHits).toEqual([{ start: 4, end: 7 }])
  })
})

describe('findMatchesInDoc (ProseMirror document traversal)', () => {
  test('matches across marks within the same block', () => {
    const doc = schema.nodes.doc.create(null, [
      p(
        t('he'),
        t('ll', [schema.mark('bold')]),
        t('o ', [schema.mark('italic')]),
        t('world', [schema.mark('link', { href: 'https://example.com' })]),
      ),
    ])
    const matches = findMatchesInDoc(doc, { query: 'hello world' })
    expect(matches).toHaveLength(1)
    expect(doc.textBetween(matches[0]!.from, matches[0]!.to)).toBe('hello world')
  })

  test('never matches across separate blocks', () => {
    const doc = schema.nodes.doc.create(null, [
      p(t('foo')),
      p(t('bar')),
      h1('baz'),
      hr(),
      code('qux'),
    ])
    expect(findMatchesInDoc(doc, { query: 'foobar' })).toEqual([])
    expect(findMatchesInDoc(doc, { query: 'foo bar' })).toEqual([])
    expect(findMatchesInDoc(doc, { query: 'barbaz' })).toEqual([])
    expect(findMatchesInDoc(doc, { query: 'bazqux' })).toEqual([])

    const single = findMatchesInDoc(doc, { query: 'bar' })
    expect(single).toHaveLength(1)
    expect(doc.textBetween(single[0]!.from, single[0]!.to)).toBe('bar')
  })

  test('never matches across hardBreak inline atom inside a block', () => {
    const doc = schema.nodes.doc.create(null, [
      p(t('hello'), br(), t('world')),
    ])
    expect(findMatchesInDoc(doc, { query: 'helloworld' })).toEqual([])
    expect(findMatchesInDoc(doc, { query: 'hello' })).toHaveLength(1)
    expect(findMatchesInDoc(doc, { query: 'world' })).toHaveLength(1)
  })

  test('searches inside nested blocks (blockquotes, headings, code blocks) in document order', () => {
    const doc = schema.nodes.doc.create(null, [
      h1('Alpha title'),
      bq(p(t('First alpha')), p(t('Second '), t('ALPHA', [schema.mark('bold')]))),
      code('const alpha = 1'),
    ])
    const matches = findMatchesInDoc(doc, { query: 'alpha' })
    expect(matches).toHaveLength(4)
    expect(matches.map((m) => doc.textBetween(m.from, m.to))).toEqual([
      'Alpha',
      'alpha',
      'ALPHA',
      'alpha',
    ])
    // Strictly increasing positions
    for (let i = 1; i < matches.length; i++) {
      expect(matches[i]!.from).toBeGreaterThan(matches[i - 1]!.to)
    }
  })

  test('handles overlapping patterns within a block with mixed marks', () => {
    const doc = schema.nodes.doc.create(null, [
      p(t('a'), t('aa', [schema.mark('bold')]), t('a')),
    ])
    const matches = findMatchesInDoc(doc, { query: 'aa' })
    expect(matches).toHaveLength(2)
    expect(matches.map((m) => doc.textBetween(m.from, m.to))).toEqual(['aa', 'aa'])
    expect(matches[0]!.to).toBe(matches[1]!.from)
  })
})

describe('createFindPlugin, navigation, decorations, and replace', () => {
  function makeState(texts: string[]) {
    const doc = schema.nodes.doc.create(
      null,
      texts.map((txt) => p(t(txt))),
    )
    return EditorState.create({ doc, plugins: [createFindPlugin()] })
  }

  function dispatch(state: EditorState, meta: FindPluginMeta) {
    return state.apply(state.tr.setMeta(findPluginKey, meta))
  }

  test('wraps navigation next/prev and updates active decoration class', () => {
    let state = makeState(['one two one', 'one'])
    state = dispatch(state, { type: 'set', query: 'one', caseSensitive: false, wholeWord: false })

    let fs = findPluginKey.getState(state)!
    expect(fs.matches).toHaveLength(3)
    expect(fs.activeIndex).toBe(0)

    const classes = (s: EditorState) =>
      findPluginKey
        .getState(s)!
        .decorations.find()
        .map((d) => (d.spec as unknown) && (d as unknown as { type: { attrs: { class: string } } }).type.attrs.class)

    expect(classes(state)).toEqual([
      'note-find-match note-find-match-active',
      'note-find-match',
      'note-find-match',
    ])

    state = dispatch(state, { type: 'next' })
    expect(findPluginKey.getState(state)!.activeIndex).toBe(1)

    state = dispatch(state, { type: 'next' })
    expect(findPluginKey.getState(state)!.activeIndex).toBe(2)

    // Wraps to 0
    state = dispatch(state, { type: 'next' })
    expect(findPluginKey.getState(state)!.activeIndex).toBe(0)

    // Prev wraps to last
    state = dispatch(state, { type: 'prev' })
    expect(findPluginKey.getState(state)!.activeIndex).toBe(2)

    // Clear removes all decorations
    state = dispatch(state, { type: 'clear' })
    fs = findPluginKey.getState(state)!
    expect(fs.matches).toEqual([])
    expect(fs.activeIndex).toBe(-1)
    expect(fs.decorations.find()).toEqual([])
  })

  test('anchorPos picks the first match at or after cursor and wraps to 0', () => {
    let state = makeState(['foo bar foo baz foo'])
    const matches = findMatchesInDoc(state.doc, { query: 'foo' })
    expect(matches).toHaveLength(3)

    state = dispatch(state, {
      type: 'set',
      query: 'foo',
      caseSensitive: false,
      wholeWord: false,
      anchorPos: matches[1]!.from,
    })
    expect(findPluginKey.getState(state)!.activeIndex).toBe(1)

    // Past the last match wraps to 0
    state = dispatch(state, {
      type: 'set',
      query: 'foo',
      caseSensitive: false,
      wholeWord: false,
      anchorPos: matches[2]!.to + 1,
    })
    expect(findPluginKey.getState(state)!.activeIndex).toBe(0)
  })

  test('recomputes matches automatically when document changes', () => {
    let state = makeState(['alpha beta'])
    state = dispatch(state, { type: 'set', query: 'alpha', caseSensitive: false, wholeWord: false })
    expect(findPluginKey.getState(state)!.matches).toHaveLength(1)

    // Insert another "alpha" at the end of the paragraph
    const endPos = state.doc.content.size - 1
    state = state.apply(state.tr.insertText(' alpha', endPos))
    expect(findPluginKey.getState(state)!.matches).toHaveLength(2)
  })

  test('replaceActiveMatch replaces active match and advances to next', () => {
    let state = makeState(['cat dog cat bird cat'])
    state = dispatch(state, { type: 'set', query: 'cat', caseSensitive: false, wholeWord: false })
    expect(findPluginKey.getState(state)!.matches).toHaveLength(3)

    // Move to second match (index 1) and replace with "fox"
    state = dispatch(state, { type: 'next' })
    const tr = replaceActiveMatch(state, 'fox')
    expect(tr).not.toBeNull()
    state = state.apply(tr!)

    expect(state.doc.textContent).toBe('cat dog fox bird cat')
    const fs = findPluginKey.getState(state)!
    expect(fs.matches).toHaveLength(2)
    // Active should now point to the match after "fox" (index 1)
    expect(fs.activeIndex).toBe(1)

    // Replace with empty string deletes the match
    const tr2 = replaceActiveMatch(state, '')
    state = state.apply(tr2!)
    expect(state.doc.textContent).toBe('cat dog fox bird ')
    expect(findPluginKey.getState(state)!.matches).toHaveLength(1)
    expect(findPluginKey.getState(state)!.activeIndex).toBe(0)
  })

  test('replaceAllMatches replaces every occurrence in a SINGLE transaction and undoes in one step', () => {
    const doc = schema.nodes.doc.create(null, [p(t('foo one foo')), p(t('FOO two foo'))])
    let state = EditorState.create({ doc, plugins: [history(), createFindPlugin()] })
    state = dispatch(state, { type: 'set', query: 'foo', caseSensitive: false, wholeWord: false })
    expect(findPluginKey.getState(state)!.matches).toHaveLength(4)

    const tr = replaceAllMatches(state, 'barbaz')
    expect(tr).not.toBeNull()
    // Single transaction with 4 steps (one per match, applied in reverse order) -> single undo step
    expect(tr!.steps).toHaveLength(4)
    state = state.apply(tr!)

    expect(state.doc.child(0).textContent).toBe('barbaz one barbaz')
    expect(state.doc.child(1).textContent).toBe('barbaz two barbaz')
    expect(findPluginKey.getState(state)!.matches).toHaveLength(0)
    expect(findPluginKey.getState(state)!.activeIndex).toBe(-1)

    // Single undo restores all 4 replacements at once
    let undone = false
    undo(state, (undoTr) => {
      state = state.apply(undoTr)
      undone = true
    })
    expect(undone).toBe(true)
    expect(state.doc.child(0).textContent).toBe('foo one foo')
    expect(state.doc.child(1).textContent).toBe('FOO two foo')
  })

  test('replaceActiveMatch works cleanly across mark boundaries', () => {
    const doc = schema.nodes.doc.create(null, [
      p(t('he'), t('llo', [schema.mark('bold')]), t(' world')),
    ])
    let state = EditorState.create({ doc, plugins: [createFindPlugin()] })
    state = dispatch(state, { type: 'set', query: 'hello', caseSensitive: false, wholeWord: false })
    const tr = replaceActiveMatch(state, 'hi')
    expect(tr).not.toBeNull()
    state = state.apply(tr!)
    expect(state.doc.textContent).toBe('hi world')
  })

  test('replaceAllMatches with replacement containing query does not infinite-loop', () => {
    let state = makeState(['a b a'])
    state = dispatch(state, { type: 'set', query: 'a', caseSensitive: false, wholeWord: false })
    const tr = replaceAllMatches(state, 'aa')
    state = state.apply(tr!)
    expect(state.doc.textContent).toBe('aa b aa')
    expect(findPluginKey.getState(state)!.matches).toHaveLength(4)
  })

  test('replace helpers return null when there are no matches', () => {
    const state = makeState(['hello'])
    expect(replaceActiveMatch(state, 'x')).toBeNull()
    expect(replaceAllMatches(state, 'x')).toBeNull()
  })

  test('pure index helpers behave cleanly on edge cases', () => {
    expect(wrapIndex(0, 0)).toBe(-1)
    expect(wrapIndex(-1, 3)).toBe(2)
    expect(wrapIndex(3, 3)).toBe(0)
    expect(nearestMatchIndex([], 5)).toBe(-1)
    expect(nearestMatchIndex([{ from: 2, to: 4 }, { from: 10, to: 12 }], 5)).toBe(1)
    expect(nearestMatchIndex([{ from: 2, to: 4 }, { from: 10, to: 12 }], 20)).toBe(0)
  })
})
