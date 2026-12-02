import type { Node as PmNode } from 'prosemirror-model'
import { type EditorState, Plugin, PluginKey, type Transaction } from 'prosemirror-state'
import { Decoration, DecorationSet } from 'prosemirror-view'

/** A single match span in ProseMirror document coordinates `[from, to)`. */
export interface FindMatch {
  readonly from: number
  readonly to: number
}

/** Search options for finding text in a ProseMirror document. */
export interface FindOptions {
  readonly query: string
  readonly caseSensitive?: boolean
  readonly wholeWord?: boolean
}

/** Live state held by the ProseMirror find plugin. */
export interface FindPluginState {
  readonly query: string
  readonly caseSensitive: boolean
  readonly wholeWord: boolean
  readonly matches: readonly FindMatch[]
  /** 0-based index into `matches`, or `-1` when there are no matches. */
  readonly activeIndex: number
  readonly decorations: DecorationSet
}

/** Transaction metadata actions accepted by `findPluginKey`. */
export type FindPluginMeta =
  | {
      readonly type: 'set'
      readonly query: string
      readonly caseSensitive: boolean
      readonly wholeWord: boolean
      /** Explicit active match index; overrides `anchorPos` when provided. */
      readonly activeIndex?: number
      /** Preferred document position to jump to the nearest match at or after. */
      readonly anchorPos?: number
    }
  | { readonly type: 'setActive'; readonly activeIndex: number }
  | { readonly type: 'next' }
  | { readonly type: 'prev' }
  | { readonly type: 'clear' }

export const FIND_EXTENSION_KEY = 'theuthFind'
export const findPluginKey = new PluginKey<FindPluginState>('theuth-find')

const WORD_CHAR = /[\p{L}\p{N}_]/u

function isWordChar(ch: string | undefined): boolean {
  return ch !== undefined && WORD_CHAR.test(ch)
}

/** Extract the Unicode code point starting at UTF-16 index `index` in `text`. */
function codePointAtStr(text: string, index: number): string | undefined {
  if (index < 0 || index >= text.length) return undefined
  const cp = text.codePointAt(index)
  return cp === undefined ? undefined : String.fromCodePoint(cp)
}

/** Extract the Unicode code point ending immediately before UTF-16 index `index` in `text`. */
function codePointBeforeStr(text: string, index: number): string | undefined {
  if (index <= 0 || index > text.length) return undefined
  const lo = text.charCodeAt(index - 1)
  // If this is a low surrogate preceded by a high surrogate, read the full surrogate pair.
  if (lo >= 0xdc00 && lo <= 0xdfff && index >= 2) {
    const hi = text.charCodeAt(index - 2)
    if (hi >= 0xd800 && hi <= 0xdbff) {
      return text.slice(index - 2, index)
    }
  }
  return text.slice(index - 1, index)
}

/**
 * Pure string matcher returning non-overlapping UTF-16 `[start, end)` ranges within `text`.
 *
 * - Non-overlapping left-to-right scan: searching `"aa"` in `"aaaa"` yields `[0,2]` and `[2,4]`.
 * - Handles length-changing Unicode case folding (e.g. `İ` → `i\u0307`) without drifting offsets.
 * - `wholeWord` uses Unicode letter/number/underscore boundaries (`\p{L}\p{N}_`) on edges that
 *   are themselves word characters.
 */
export function findMatchesInText(
  text: string,
  query: string,
  options: { caseSensitive?: boolean; wholeWord?: boolean } = {},
): Array<{ start: number; end: number }> {
  if (!query || !text) return []
  const caseSensitive = options.caseSensitive === true
  const wholeWord = options.wholeWord === true

  let haystack: string
  let needle: string
  let startMap: number[] | null = null
  let endMap: number[] | null = null

  if (caseSensitive) {
    haystack = text
    needle = query
  } else {
    needle = query.toLowerCase()
    if (!needle) return []
    const chunks: string[] = []
    startMap = []
    endMap = []
    let origPos = 0
    for (const cp of text) {
      const origLen = cp.length
      const folded = cp.toLowerCase()
      chunks.push(folded)
      for (let k = 0; k < folded.length; k++) {
        startMap.push(origPos)
        endMap.push(origPos + origLen)
      }
      origPos += origLen
    }
    haystack = chunks.join('')
  }

  const out: Array<{ start: number; end: number }> = []
  let searchFrom = 0
  let lastOrigEnd = 0

  while (searchFrom <= haystack.length - needle.length) {
    const found = haystack.indexOf(needle, searchFrom)
    if (found === -1) break

    const matchEnd = found + needle.length
    const origStart = startMap ? startMap[found]! : found
    const origEnd = endMap ? endMap[matchEnd - 1]! : matchEnd

    // Guard against overlapping in original coordinates (possible with multi-code-unit folds).
    if (origStart < lastOrigEnd) {
      searchFrom = found + 1
      continue
    }

    if (wholeWord) {
      const firstCp = codePointAtStr(text, origStart)
      const lastCp = codePointBeforeStr(text, origEnd)
      const prevCp = codePointBeforeStr(text, origStart)
      const nextCp = codePointAtStr(text, origEnd)
      const leftOk = !isWordChar(firstCp) || !isWordChar(prevCp)
      const rightOk = !isWordChar(lastCp) || !isWordChar(nextCp)
      if (!leftOk || !rightOk) {
        searchFrom = found + 1
        continue
      }
    }

    out.push({ start: origStart, end: origEnd })
    lastOrigEnd = origEnd
    searchFrom = matchEnd
  }

  return out
}

interface TextSegment {
  readonly pmStart: number
  readonly strStart: number
  readonly strEnd: number
}

/** Map a UTF-16 offset `[start, end)` inside a contiguous run of text nodes to ProseMirror `[from, to)`. */
function mapRunRangeToPm(segments: readonly TextSegment[], start: number, end: number): FindMatch {
  let from = segments[0]!.pmStart
  let to = from
  // Binary search or linear scan; runs inside a single block are typically tiny (1–20 segments).
  for (let i = 0; i < segments.length; i++) {
    const seg = segments[i]!
    if (start >= seg.strStart && start < seg.strEnd) {
      from = seg.pmStart + (start - seg.strStart)
    }
    if (end > seg.strStart && end <= seg.strEnd) {
      to = seg.pmStart + (end - seg.strStart)
      break
    }
  }
  return { from, to }
}

/**
 * Find all non-overlapping matches of `options.query` in a ProseMirror document.
 *
 * - Matches span across inline marks (bold, italic, code, links) within the same textblock.
 * - Matches never cross block boundaries or inline non-text atom nodes (e.g. hard breaks).
 */
export function findMatchesInDoc(doc: PmNode, options: FindOptions): FindMatch[] {
  if (!options.query) return []
  const matches: FindMatch[] = []

  const flushRun = (parts: string[], segments: TextSegment[]) => {
    if (segments.length === 0) return
    const runText = parts.join('')
    const hits = findMatchesInText(runText, options.query, options)
    for (const hit of hits) {
      matches.push(mapRunRangeToPm(segments, hit.start, hit.end))
    }
  }

  doc.descendants((node, pos) => {
    if (!node.isTextblock) return true

    let parts: string[] = []
    let segments: TextSegment[] = []
    let strOffset = 0

    node.forEach((child, childOffset) => {
      if (child.isText && child.text) {
        const len = child.text.length
        parts.push(child.text)
        segments.push({
          pmStart: pos + 1 + childOffset,
          strStart: strOffset,
          strEnd: strOffset + len,
        })
        strOffset += len
      } else {
        // Inline non-text leaf (e.g. hardBreak or custom inline atom): flush current run so matches don't cross it.
        flushRun(parts, segments)
        parts = []
        segments = []
        strOffset = 0
      }
    })

    flushRun(parts, segments)
    return false
  })

  return matches
}

/** Wrap an arbitrary integer index modulo `length`, returning `-1` when `length <= 0`. */
export function wrapIndex(index: number, length: number): number {
  if (length <= 0) return -1
  return ((index % length) + length) % length
}

/** Pick the first match at or after `anchorPos`, wrapping to `0` if all matches precede `anchorPos`. */
export function nearestMatchIndex(matches: readonly FindMatch[], anchorPos: number): number {
  if (matches.length === 0) return -1
  const idx = matches.findIndex((m) => m.from >= anchorPos)
  return idx === -1 ? 0 : idx
}

/** Build inline highlight decorations for all matches, marking `activeIndex` as active. */
export function buildFindDecorations(doc: PmNode, matches: readonly FindMatch[], activeIndex: number): DecorationSet {
  if (matches.length === 0) return DecorationSet.empty
  const decos: Decoration[] = matches.map((m, i) =>
    Decoration.inline(m.from, m.to, {
      class: i === activeIndex ? 'note-find-match note-find-match-active' : 'note-find-match',
    }),
  )
  return DecorationSet.create(doc, decos)
}

const EMPTY_STATE: FindPluginState = {
  query: '',
  caseSensitive: false,
  wholeWord: false,
  matches: [],
  activeIndex: -1,
  decorations: DecorationSet.empty,
}

/** ProseMirror plugin maintaining find state and `note-find-match` / `note-find-match-active` decorations. */
export function createFindPlugin(): Plugin<FindPluginState> {
  return new Plugin<FindPluginState>({
    key: findPluginKey,
    state: {
      init: () => EMPTY_STATE,
      apply(tr, prev): FindPluginState {
        const meta = tr.getMeta(findPluginKey) as FindPluginMeta | undefined

        if (meta?.type === 'clear') {
          return prev === EMPTY_STATE ? prev : EMPTY_STATE
        }

        if (meta?.type === 'set') {
          if (!meta.query) {
            return {
              query: '',
              caseSensitive: meta.caseSensitive,
              wholeWord: meta.wholeWord,
              matches: [],
              activeIndex: -1,
              decorations: DecorationSet.empty,
            }
          }
          const matches = findMatchesInDoc(tr.doc, meta)
          let activeIndex: number
          if (matches.length === 0) {
            activeIndex = -1
          } else if (meta.activeIndex !== undefined) {
            activeIndex = wrapIndex(meta.activeIndex, matches.length)
          } else if (meta.anchorPos !== undefined) {
            activeIndex = nearestMatchIndex(matches, meta.anchorPos)
          } else if (prev.activeIndex >= 0 && prev.activeIndex < matches.length) {
            activeIndex = prev.activeIndex
          } else {
            activeIndex = 0
          }
          return {
            query: meta.query,
            caseSensitive: meta.caseSensitive,
            wholeWord: meta.wholeWord,
            matches,
            activeIndex,
            decorations: buildFindDecorations(tr.doc, matches, activeIndex),
          }
        }

        if (meta?.type === 'next' || meta?.type === 'prev' || meta?.type === 'setActive') {
          const matches = tr.docChanged
            ? findMatchesInDoc(tr.doc, prev)
            : prev.matches
          if (matches.length === 0) {
            return {
              ...prev,
              matches: [],
              activeIndex: -1,
              decorations: DecorationSet.empty,
            }
          }
          const activeIndex =
            meta.type === 'setActive'
              ? wrapIndex(meta.activeIndex, matches.length)
              : meta.type === 'next'
                ? wrapIndex(prev.activeIndex < 0 ? 0 : prev.activeIndex + 1, matches.length)
                : wrapIndex(prev.activeIndex < 0 ? matches.length - 1 : prev.activeIndex - 1, matches.length)
          return {
            ...prev,
            matches,
            activeIndex,
            decorations: buildFindDecorations(tr.doc, matches, activeIndex),
          }
        }

        if (tr.docChanged && prev.query) {
          const prevActive = prev.activeIndex >= 0 ? prev.matches[prev.activeIndex] : undefined
          const mappedAnchor = prevActive ? tr.mapping.map(prevActive.from) : 0
          const matches = findMatchesInDoc(tr.doc, prev)
          const activeIndex = matches.length === 0 ? -1 : nearestMatchIndex(matches, mappedAnchor)
          return {
            ...prev,
            matches,
            activeIndex,
            decorations: buildFindDecorations(tr.doc, matches, activeIndex),
          }
        }

        return prev
      },
    },
    props: {
      decorations(state) {
        return findPluginKey.getState(state)?.decorations ?? DecorationSet.empty
      },
    },
  })
}

/** BlockNote extension descriptor for registering `createFindPlugin()` via `editor.registerExtension`. */
export function createFindExtension() {
  return {
    key: FIND_EXTENSION_KEY,
    prosemirrorPlugins: [createFindPlugin()],
  }
}

/**
 * Create a transaction that replaces the currently active match with `replacement` and
 * advances the active match to the next occurrence after the replacement.
 * Returns `null` when there is no active match.
 */
export function replaceActiveMatch(state: EditorState, replacement: string): Transaction | null {
  const findState = findPluginKey.getState(state)
  if (!findState || findState.activeIndex < 0) return null
  const match = findState.matches[findState.activeIndex]
  if (!match) return null

  const tr = state.tr
  if (replacement.length > 0) {
    tr.insertText(replacement, match.from, match.to)
  } else {
    tr.delete(match.from, match.to)
  }
  tr.setMeta(findPluginKey, {
    type: 'set',
    query: findState.query,
    caseSensitive: findState.caseSensitive,
    wholeWord: findState.wholeWord,
    anchorPos: match.from + replacement.length,
  } satisfies FindPluginMeta)
  return tr
}

/**
 * Create a single transaction that replaces every current match with `replacement`.
 * Applying all replacements in reverse document order inside one transaction keeps
 * earlier positions valid and makes Replace All a single undo step.
 * Returns `null` when there are no matches.
 */
export function replaceAllMatches(state: EditorState, replacement: string): Transaction | null {
  const findState = findPluginKey.getState(state)
  if (!findState || findState.matches.length === 0) return null

  const tr = state.tr
  for (let i = findState.matches.length - 1; i >= 0; i--) {
    const match = findState.matches[i]!
    if (replacement.length > 0) {
      tr.insertText(replacement, match.from, match.to)
    } else {
      tr.delete(match.from, match.to)
    }
  }
  tr.setMeta(findPluginKey, {
    type: 'set',
    query: findState.query,
    caseSensitive: findState.caseSensitive,
    wholeWord: findState.wholeWord,
    activeIndex: 0,
  } satisfies FindPluginMeta)
  return tr
}
