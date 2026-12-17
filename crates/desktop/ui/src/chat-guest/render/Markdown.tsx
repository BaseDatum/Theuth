// Design 251 §7 lane 3: the owner's markdown pipeline without its owner coupling. `MessageAssistant` reaches the
// sessions store and the owner RPC, so the guest renders through this pure body instead: the same Streamdown sanitising
// pipeline (no raw HTML), the same json-render / mermaid / openui fence renderers, the json-render table cell, and the
// guest link rules (§6 T4): only https/mailto links, new tab, no opener, no referrer; images only from `/c/f/`.

import { type ComponentProps, memo, useMemo, useState } from 'react'
import { type Components, type PluginConfig, Streamdown, defaultRehypePlugins } from 'streamdown'
import type { PluggableList } from 'unified'
import { MermaidFence } from '@/components/chat/Mermaid'
import { FenceContext, LazyJsonRenderFence, LazyOpenUIFence } from '@/components/chat/surface/FenceContext'
import { MarkdownTd } from '@/components/chat/surface/registry'
import { holdFenceOpener } from '@/components/chat/surface/streaming'
import { safeHref } from '../shims/open-link'

const plugins: PluginConfig = {
  renderers: [
    { language: 'json-render', component: LazyJsonRenderFence },
    { language: 'mermaid', component: MermaidFence },
    { language: 'openui', component: LazyOpenUIFence },
  ],
}

/** Streamdown's default sanitize + harden, unchanged: the guest adds no scheme to the allow-list. */
const rehypePlugins = Object.values(defaultRehypePlugins ?? {}) as PluggableList

/** §4: files the projection exposed are served at `/c/f/<handle>`; nothing else may load. */
export const isGuestFile = (src: unknown): src is string => typeof src === 'string' && /^\/c\/f\/[A-Za-z0-9_-]{16,}$/.test(src)

function Link({ node: _node, href, children }: ComponentProps<'a'> & { node?: unknown }) {
  const safe = safeHref(href)
  if (!safe) return <span>{children}</span>
  return (
    <a href={safe} target="_blank" rel="noopener noreferrer" referrerPolicy="no-referrer">
      {children}
    </a>
  )
}

function Img({ node: _node, src, alt }: ComponentProps<'img'> & { node?: unknown }) {
  if (isGuestFile(src)) return <img src={src} alt={alt ?? ''} loading="lazy" className="my-3 max-w-full rounded-lg" />
  // CSP blocks remote images on the guest origin; show where the image is instead of a broken frame.
  const safe = safeHref(src)
  return safe ? (
    <a href={safe} target="_blank" rel="noopener noreferrer" referrerPolicy="no-referrer">
      {alt || 'image'}
    </a>
  ) : null
}

const components: Components = { a: Link, img: Img, td: MarkdownTd }

const PROSE =
  'text-[15px] sm:text-base [&_h1]:outside-openui:mb-2 [&_h1]:outside-openui:text-2xl [&_h1]:outside-openui:font-semibold [&_h2]:outside-openui:mt-6 [&_h2]:outside-openui:mb-2 [&_h2]:outside-openui:text-xl [&_h2]:outside-openui:font-semibold [&_h3]:outside-openui:mt-4 [&_h3]:outside-openui:font-semibold [&_p]:outside-openui:my-1 [&_p]:outside-openui:leading-[26px] [&_li]:outside-openui:leading-[26px] [&_a]:outside-openui:underline [&_a]:outside-openui:underline-offset-2 [&_a]:outside-openui:text-fg-accent [&_pre]:outside-openui:rounded-2xl [&_table]:outside-openui:w-max [&_table]:outside-openui:min-w-full [&_table_th]:outside-openui:font-semibold'

/** One markdown body. `streaming` while the reply is still arriving (fences hold until their opener is complete). */
export const MarkdownBody = memo(function MarkdownBody({ id, text, streaming }: { id: string; text: string; streaming: boolean }) {
  // As in the owner's transcript: a body mounted while it streams stays in streaming mode, so closing the stream never
  // remounts its fences; one mounted settled renders static.
  const [mode] = useState(streaming ? undefined : ('static' as const))
  const fence = useMemo<FenceContext>(() => ({ running: streaming, hasLaterAssistant: false, entry: id, readOnly: true }), [streaming, id])
  const shown = useMemo(() => (streaming ? holdFenceOpener(text) : text), [streaming, text])
  return (
    <FenceContext value={fence}>
      <Streamdown mode={mode} isAnimating={streaming} plugins={plugins} rehypePlugins={rehypePlugins} components={components} className={PROSE}>
        {shown}
      </Streamdown>
    </FenceContext>
  )
})
