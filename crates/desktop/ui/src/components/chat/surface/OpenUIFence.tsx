/**
 * Streamdown custom renderer for ```` ```openui ```` fences (30 §8, 46 §8): the apps renderer inline in a reply.
 * Open fence: progressive render (`isStreaming`). Closed fence: the static program — `$state`, `@Set`/`@Reset`/`@OpenUrl`
 * and inputs work; `Query`/`Mutation`/`@ToAssistant` are inert and say so. `Open as app` commits the source through
 * `publish_app` (no model turn) and opens the record in the artifact tile (the panel on a phone).
 * 2026-09-25 ruling: a fence merges into the message flow like a json-render block — no card, no title bar, only a
 * hover-revealed `Open as app` / `Show source` toolbar. An app (the published record) stays an app card.
 */
import type { AppRendererProps } from '@theuth/apps/renderer'
import { lazy, Suspense } from 'react'
import { notify as toast } from '@/lib/notify'
import type { CustomRendererProps } from 'streamdown'
import type { Api } from '@/rpc/bindings/client'
import { showArtifact } from '@/components/tiles/open'
import { useSessions } from '@/store/sessions'

export const INERT = 'Open as app to run queries and actions'

/** Every tool call fails the same way: the transcript has no app record to bind to. */
export const staticProvider: AppRendererProps['provider'] = () => Promise.reject(new Error(INERT))

/** The artifact name: the first `TextContent("## …")` heading slugged, else `reply-<short id>`. */
export function appName(source: string): string {
  const heading = /TextContent\(\s*"##\s*([^"\n]+?)\s*"/.exec(source)?.[1]
  const slug = heading
    ?.toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 40)
  return slug || `reply-${crypto.randomUUID().slice(0, 8)}`
}

/** `publish_app`, then the record shown (`showArtifact`); the doc's artifact enters the store first so the tile/panel has it even before `ArtifactShown`. */
export async function openAsApp(api: Pick<Api, 'publish_app'>, session: string, source: string): Promise<void> {
  try {
    const doc = await api.publish_app(session, appName(source), source)
    // The generated binding types u64s as bigint; on the wire they are JSON numbers, as `Artifact` in `rpc/extra` says.
    const artifact = { ...doc.artifact, bytes: Number(doc.artifact.bytes), created_at: Number(doc.artifact.created_at) }
    useSessions.getState().applyEvents([{ type: 'ArtifactShown', session, call_id: artifact.call_id, artifact }])
    showArtifact(session, artifact.call_id)
    toast.success('Published as app')
  } catch (e) {
    toast.error(e instanceof Error ? e.message : String(e))
  }
}

const LazyOpenUIFence = lazy(() => import('./OpenUIFenceImpl'))

/**
 * The fence's disclosures (`Show source`) are scoped by the fence (`FenceScope`, 171F B13). A render failure stays
 * inside the block (`RenderBoundary`); the next source delta retries it.
 */
export function OpenUIFence(props: CustomRendererProps) {
  return (
    <Suspense fallback={null}>
      <LazyOpenUIFence {...props} />
    </Suspense>
  )
}
