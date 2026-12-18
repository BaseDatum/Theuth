/** The code block's language table (59 §9.2 as-built), React-free so vitest can run it in node. */
import { codeBlockOptions } from '@blocknote/code-block'
import type { SyntaxHighlightingOptions } from '@blocknote/core/extensions'
import { loadHighlighter } from '@/lib/shiki'

/** A language the editor renders as a live surface instead of code (`CodeBlock.tsx`). */
export type Diagram = 'mermaid' | 'json-render' | 'typst'

/**
 * `@blocknote/code-block`'s table (the usual languages, `mermaid` with alias `mmd`) plus `json-render` (30 §4) and
 * `typst` (250 §4, alias `typ`; both without a grammar here, so they stay unhighlighted). Default `text`. The
 * ```` ```lang ```` input rule resolves aliases through this;
 * markdown/HTML import keeps the fence's info string verbatim. `createHighlighter` is the app's shiki (`lib/shiki.ts`,
 * the chat cells' and message fences' grammars and github themes), for `SyntaxHighlightingExtension` (`Editor.tsx`).
 */
type Extra = { name: string; aliases: string[] }
let languages: (typeof codeBlockOptions.supportedLanguages & { 'json-render': Extra; typst: Extra }) | undefined
export const CODE_BLOCK_OPTIONS = {
  defaultLanguage: 'text',
  // A memoised getter, not a value: `codeBlockOptions` is an import from the BlockNote vendor chunk and may not be
  // bound yet while this module evaluates in the release chunk graph.
  get supportedLanguages() {
    languages ??= {
      ...codeBlockOptions.supportedLanguages,
      'json-render': { name: 'json-render', aliases: ['json-render', 'jsonrender'] },
      typst: { name: 'Typst', aliases: ['typst', 'typ'] },
    }
    return languages
  },
  // BlockNote types it with shiki 4's types; it calls only `getLoadedLanguages`/`loadLanguage`/`getLoadedThemes`/
  // `codeToTokens`, which shiki 3 has alike.
  createHighlighter: (() => loadHighlighter()) as SyntaxHighlightingOptions['createHighlighter'], // called later: `loadHighlighter` is an imported const (release chunk order)
}

/** The diagram a language tag names, aliases included (`mmd`, `jsonrender`); `null` for code. */
export function diagramOf(language: string): Diagram | null {
  const l = language.trim().toLowerCase()
  for (const id of ['mermaid', 'json-render', 'typst'] as const) {
    const { aliases } = CODE_BLOCK_OPTIONS.supportedLanguages[id]
    if (l === id || aliases.includes(l)) return id
  }
  return null
}
