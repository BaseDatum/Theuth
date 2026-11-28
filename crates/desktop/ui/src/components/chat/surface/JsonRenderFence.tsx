import { createContext, lazy, Suspense, useContext, useEffect } from 'react'
import type { CustomRendererProps } from 'streamdown'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { useSnapshot } from '@/lib/snapshot-mode'
import { useScopedDisclosure } from '../disclosure'

/**
 * What a fence renderer knows about its place in the transcript (30 §8), set by `MessageAssistant`: whether the turn
 * that wrote this message still runs (fence-skel D2: that turn, never a later one), whether a later assistant reply
 * follows this message before the next human one, the session an `Open as app` may publish into (`undefined` outside a
 * live transcript: artifact viewer, tool cards), and the assistant message id (135 §2: the first half of a surface's
 * remembered-height key). `readOnly`: an inspection page — no actions that change the transcript (220 Make runnable).
 * The default is the static, settled case.
 */
export type FenceContext = { running: boolean; hasLaterAssistant: boolean; session?: string; entry?: string; readOnly?: boolean }
export const FenceContext = createContext<FenceContext>({ running: false, hasLaterAssistant: false })

/**
 * The closed-fence failure state of every surface fence (mermaid, json-render, openui) — quiet, never a red card, never
 * a placeholder (30 §8, fence-skel D1): while the turn that wrote the fence still runs, or once a later reply of that
 * turn exists, nothing — the engine's correction note tells the model the user was shown nothing, and its fix streams
 * in below. Only a fence the turn ended on says so, in one dim line with the source behind a disclosure. `title` and
 * `error` survive as the tooltip for the curious.
 * Exported as `ErrorCard` too: `Mermaid.tsx` calls it by that name.
 */
export function FenceFallback({ error, source, title }: { error: string; source: string; title?: string }) {
  const { running, hasLaterAssistant } = useContext(FenceContext)
  const [open, setOpen] = useScopedDisclosure('source')
  // 164 D3: a channel picture of a broken fence is no picture; the snapshot answers `failed`.
  const snap = useSnapshot()
  useEffect(() => {
    snap?.fail(title ? `${title}: ${error}` : error)
  }, [snap, title, error])
  if (running || hasLaterAssistant) return null
  return (
    <div className="my-2 text-xs text-fg-tertiary" title={title ? `${title} · ${error}` : error}>
      ◌ diagram omitted ·{' '}
      <Collapsible open={open} onOpenChange={setOpen} className="inline">
        <CollapsibleTrigger className="inline cursor-pointer">show source</CollapsibleTrigger>
        <CollapsibleContent>
          <pre className="mt-2 max-h-56 overflow-auto rounded-lg bg-layer-2 p-3 font-mono text-xs leading-5 wrap-anywhere whitespace-pre-wrap">{source}</pre>
        </CollapsibleContent>
      </Collapsible>
    </div>
  )
}
export { FenceFallback as ErrorCard }

export type JsonRenderFenceProps = CustomRendererProps & {
  /** Optional stable disclosure scope (e.g. Deck section id) so live text updates do not collapse disclosures. */
  disclosureScope?: string
}

const LazyJsonRenderFence = lazy(() => import('./JsonRenderFenceImpl'))

/**
 * Streamdown custom renderer for ```` ```json-render ```` fences (design 30 §4 R3/R4, §8).
 * Open fence: repair + partial spec, progressive render; a prefix that parses to nothing keeps the last spec that did
 * (fence-skel D4), so a surface that appeared never blinks out before the fence closes. Closed fence: strict parse
 * (repair on failure, flagged in the tooltip), the quiet `FenceFallback` on failure. Disclosures inside are scoped by
 * the fence (`FenceScope`, 171F B13) or an explicit `disclosureScope` when hosted in a live Deck section.
 */
export function JsonRenderFence(props: JsonRenderFenceProps) {
  return (
    <Suspense fallback={null}>
      <LazyJsonRenderFence {...props} />
    </Suspense>
  )
}
