import * as Y from 'yjs'

/** Average adult silent reading speed used for reading-time estimates. */
export const WORDS_PER_MINUTE = 230

export type NoteStats = {
  readonly words: number
  readonly characters: number
  readonly charactersNoSpaces: number
  readonly readingMinutes: number
}

const CJK_RE = /[\u3040-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\uac00-\ud7af]/g
const HAS_ALNUM_RE = /\p{L}|\p{N}/u
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'] as const

/**
 * Plain, untagged text of a `Y.XmlText` node via `toDelta()`.
 * Unlike `toString()`, this strips inline formatting/link wrappers (`<bold>`, `<link …>`).
 */
export function xmlTextPlain(node: Y.XmlText): string {
  const delta = node.toDelta() as Array<{ insert?: unknown }>
  let out = ''
  for (const op of delta) {
    if (typeof op.insert === 'string') out += op.insert
  }
  return out
}

/** Collect plain text from a BlockNote `Y.XmlFragment`, separating blocks with newlines and skipping `frontmatter`. */
export function extractFragmentText(fragment: Y.XmlFragment): string {
  const chunks: string[] = []
  const walk = (container: Y.XmlFragment | Y.XmlElement) => {
    let inline = ''
    const flushInline = () => {
      if (inline.length > 0) {
        chunks.push(inline)
        inline = ''
      }
    }
    for (let i = 0; i < container.length; i++) {
      const child: unknown = container.get(i)
      if (child instanceof Y.XmlText) {
        inline += xmlTextPlain(child)
      } else if (child instanceof Y.XmlElement) {
        flushInline()
        if (child.nodeName === 'frontmatter') continue
        walk(child)
      } else if (child instanceof Y.XmlFragment) {
        flushInline()
        walk(child)
      }
    }
    flushInline()
  }
  walk(fragment)
  return chunks.join('\n')
}

/**
 * Count words in plain text: each CJK character counts as a word, and whitespace-separated tokens
 * containing at least one Unicode letter or digit count as a word (ignoring standalone punctuation).
 */
export function countWords(text: string): number {
  if (!text) return 0
  let count = 0
  const withoutCjk = text.replace(CJK_RE, () => {
    count++
    return ' '
  })
  const trimmed = withoutCjk.trim()
  if (!trimmed) return count
  for (const token of trimmed.split(/\s+/)) {
    if (HAS_ALNUM_RE.test(token)) count++
  }
  return count
}

/** Estimate reading time in whole minutes at `wpm` (0 when empty, at least 1 for non-empty text). */
export function estimateReadingMinutes(words: number, wpm: number = WORDS_PER_MINUTE): number {
  if (words <= 0 || wpm <= 0) return 0
  return Math.max(1, Math.ceil(words / wpm))
}

/** Compute word count, character counts, and reading time for plain text. */
export function computeNoteStats(text: string): NoteStats {
  const words = countWords(text)
  const characters = text.length
  const charactersNoSpaces = text.replace(/\s/g, '').length
  const readingMinutes = estimateReadingMinutes(words)
  return { words, characters, charactersNoSpaces, readingMinutes }
}

/** Compute live note stats directly from a BlockNote `Y.XmlFragment`. */
export function statsFromFragment(fragment: Y.XmlFragment): NoteStats {
  if (fragment.length === 0) return { words: 0, characters: 0, charactersNoSpaces: 0, readingMinutes: 0 }
  return computeNoteStats(extractFragmentText(fragment))
}

const NUM = new Intl.NumberFormat('en-US')

export const formatWordCount = (words: number): string => `${NUM.format(words)} ${words === 1 ? 'word' : 'words'}`

export const formatCharCount = (characters: number): string => `${NUM.format(characters)} ${characters === 1 ? 'char' : 'chars'}`

export const formatReadingTime = (minutes: number): string => (minutes <= 0 ? '0 min read' : `${NUM.format(minutes)} min read`)

export function formatStatsCompact(stats: NoteStats): string {
  if (stats.words === 0) return '0 words'
  return `${formatWordCount(stats.words)} · ${formatReadingTime(stats.readingMinutes)}`
}

export function formatStatsFull(stats: NoteStats): string {
  if (stats.words === 0) return '0 words · 0 chars'
  return `${formatWordCount(stats.words)} · ${formatCharCount(stats.characters)} · ${formatReadingTime(stats.readingMinutes)}`
}

/** Quiet relative edit label (`Edited just now`, `Edited 2m ago`, `Edited 3h ago`, `Edited 2d ago`, `Edited Sep 28`). */
export function formatRelativeEdited(ms: number, now = Date.now()): string {
  const diffSec = Math.max(0, Math.floor((now - ms) / 1000))
  if (diffSec < 60) return 'Edited just now'
  if (diffSec < 3600) return `Edited ${Math.floor(diffSec / 60)}m ago`
  if (diffSec < 86400) return `Edited ${Math.floor(diffSec / 3600)}h ago`
  if (diffSec < 7 * 86400) return `Edited ${Math.floor(diffSec / 86400)}d ago`
  const d = new Date(ms)
  const n = new Date(now)
  const md = `${MONTHS[d.getMonth()]} ${d.getDate()}`
  return d.getFullYear() === n.getFullYear() ? `Edited ${md}` : `Edited ${md}, ${d.getFullYear()}`
}
