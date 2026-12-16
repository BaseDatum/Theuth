import type { MouseEvent } from 'react'
import { Streamdown } from 'streamdown'
import { markdownComponents, plugins, shikiTheme } from '@/components/chat/MessageAssistant'
import { FenceContext } from '@/components/chat/surface/FenceContext'
import { openLink } from '@/lib/open-link'

/** The settled, non-streaming case: a broken fence shows its one dim line, never a skeleton. */
const SETTLED: FenceContext = { running: false, hasLaterAssistant: false }

// Variant B editorial reading typography (Newsreader serif prose, sans headings, crisp inline code pills,
// and well-framed Mermaid diagrams that stay legible at every width including 390 px phone via horizontal scroll).
const MD_CLASS = [
  'font-serif text-[15.5px] leading-[1.72] text-foreground',
  '[&_h1]:mb-2 [&_h1]:font-sans [&_h1]:text-2xl [&_h1]:leading-8 [&_h1]:font-semibold',
  '[&_h2]:mt-6 [&_h2]:mb-2 [&_h2]:font-sans [&_h2]:text-lg [&_h2]:font-semibold',
  '[&_h3]:mt-4 [&_h3]:mb-1.5 [&_h3]:font-sans [&_h3]:text-base [&_h3]:font-semibold',
  '[&_p]:my-0 [&_p]:mb-3 [&_p:last-child]:mb-0',
  '[&_ul]:my-2 [&_ul]:list-disc [&_ul]:pl-5 [&_ol]:my-2 [&_ol]:list-decimal [&_ol]:pl-5 [&_li]:my-1',
  '[&_a]:underline [&_a]:underline-offset-2',
  '[&_:not(pre)>code]:rounded [&_:not(pre)>code]:bg-layer-2 [&_:not(pre)>code]:px-1.5 [&_:not(pre)>code]:py-0.5 [&_:not(pre)>code]:font-mono [&_:not(pre)>code]:text-[0.82em]',
  '[&_pre]:rounded-[9px] [&_pre]:font-mono [&_pre]:text-xs',
  '[&_table]:w-max [&_table]:min-w-full [&_table]:font-sans [&_table]:text-sm [&_table_th]:font-semibold [&_table_th]:wrap-normal',
  // Mermaid diagrams framed in a clean well; on narrow viewports keep SVG legible with horizontal scrolling from the left edge.
  '[&_[data-streamdown="mermaid-block"]]:my-3.5 [&_[data-streamdown="mermaid-block"]]:rounded-[9px] [&_[data-streamdown="mermaid-block"]]:border [&_[data-streamdown="mermaid-block"]]:border-border-default [&_[data-streamdown="mermaid-block"]]:bg-layer-1 [&_[data-streamdown="mermaid-block"]]:px-3.5 [&_[data-streamdown="mermaid-block"]]:pt-1 [&_[data-streamdown="mermaid-block"]]:pb-3 [&_[data-streamdown="mermaid-block"]]:font-sans',
  '[&_[data-streamdown="mermaid-block"]_[role="application"]]:overflow-x-auto [&_[data-streamdown="mermaid-block"]_[role="application"]>div]:justify-start sm:[&_[data-streamdown="mermaid-block"]_[role="application"]>div]:justify-center [&_[data-streamdown="mermaid-block"]_svg]:min-w-[500px] [&_[data-streamdown="mermaid-block"]_svg]:max-w-none sm:[&_[data-streamdown="mermaid-block"]_svg]:min-w-0 sm:[&_[data-streamdown="mermaid-block"]_svg]:max-w-full',
].join(' ')

/** A packet's `summary` (101 §3) through streamdown with the chat's renderers: ```mermaid, ```json-render and ```openui fences render. */
export function PacketMarkdown({ text }: { text: string }) {
  const onClick = (e: MouseEvent<HTMLDivElement>) => {
    const href = e.target instanceof Element ? e.target.closest('a')?.getAttribute('href') : null
    if (!href || href.startsWith('#')) return
    e.preventDefault()
    if (!/^https?:/.test(href)) return
    // Once: the chat's link component under this wrapper would open it again.
    e.stopPropagation()
    void openLink(href, { event: e })
  }
  return (
    <div onClickCapture={onClick} className="min-w-0">
      <FenceContext value={SETTLED}>
        <Streamdown mode="static" plugins={plugins} components={markdownComponents} shikiTheme={shikiTheme} linkSafety={{ enabled: false }} className={MD_CLASS}>
          {text}
        </Streamdown>
      </FenceContext>
    </div>
  )
}
