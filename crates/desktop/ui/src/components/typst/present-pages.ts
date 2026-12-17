// Design 250 §5: page helpers for present mode.
import type { CompileOutput, Page } from '@/lib/typst-types'

/** What present mode needs of a compile: a `CompileOutput`, or lane 3's `DocView` (which keeps the last good pages). */
export type PresentDeck = Pick<CompileOutput, 'pages' | 'notes' | 'slides'>

/**
 * The page's background colour: typst's SVG paints the page fill as its first shape, so the first `fill` is it.
 * Present mode letterboxes with it, so a slide's edges never show. Black when the page has no solid fill.
 */
export function pageBackground(svg: string): string {
  const m = /\bfill="(#[0-9a-fA-F]{3,8})"/.exec(svg)
  return m?.[1] ?? '#000000'
}

/**
 * The page as an `<img>` source. An SVG drawn through `<img>` runs no script and loads nothing external, so the
 * engine's markup needs no sanitising here; `''` while the client has no markup for the page yet.
 */
export function pageSrc(page: Page | undefined): string {
  return page?.svg ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(page.svg)}` : ''
}

/** The presenter notes of page `index` (0-based, as `Note.page`), in source order. */
export function notesFor(output: Pick<CompileOutput, 'notes'>, index: number): string[] {
  return output.notes.filter((n) => n.page === index).map((n) => n.text)
}
