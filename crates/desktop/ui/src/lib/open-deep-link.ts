// Runtime deep-link opener: parses `theuth://` URLs and app-relative `/...` routes via the
// single canonical parser (`lib/deep-links.ts`), respects Space boundaries via `openAcrossLenses`
// (switching to the sole matching Space or opening Peek instead of failing), and opens targets
// in a pane beside the current one via `openViewFromCard` (or navigates on mobile / pops out from paneless windows).
import { openRoute, openViewFromCard } from '@/components/tiles/open'
import { type CrossSpaceDecision, openAcrossLenses } from '@/lib/cross-space'
import { parseDeepLink, type ParsedDeepLink } from '@/lib/deep-links'
import { notify } from '@/lib/notify'
import type { PanePlacement } from '@/lib/panes'

export type DeepLinkNavigate = (href: string) => unknown

let registeredNavigate: DeepLinkNavigate | null = null

/** Register the app's outer router navigator (called once from `App.tsx` via `installLinks`). */
export function registerDeepLinkNavigator(navigate: DeepLinkNavigate | null): () => void {
  registeredNavigate = navigate
  return () => {
    if (registeredNavigate === navigate) registeredNavigate = null
  }
}

export type OpenDeepLinkOptions = {
  navigate?: DeepLinkNavigate
  title?: string
  placement?: PanePlacement
  target?: string
  session?: string
  /** Explicit project override (for callers/tests that already know the target's project). */
  project?: string | null
}

export type OpenDeepLinkResult = {
  opened: boolean
  parsed: ParsedDeepLink | null
  decision?: CrossSpaceDecision
  pane?: string | null
}

/**
 * Open a `theuth://...` deep link or app-relative `/...` route.
 * - Opens in a pane beside the current one (`openViewFromCard`) on desktop/iPad when in the active Space or harness-wide.
 * - Switches to the target's Space (when uniquely owned) or opens a temporary Peek overlay (when Unfiled/ambiguous)
 *   rather than failing with `not_in_active_space`.
 * - Navigates cleanly on phones (`isMobileLayout`) and opens a standalone window from popped-out windows (`paneless`).
 */
export function openDeepLinkWithResult(raw: unknown, opts: OpenDeepLinkOptions = {}): OpenDeepLinkResult {
  const parsed = parseDeepLink(raw)
  if (!parsed) return { opened: false, parsed: null }

  const nav = opts.navigate ?? registeredNavigate ?? undefined
  const navVoid = nav ? (href: string) => { void nav(href) } : undefined

  let pane: string | null = null
  const openInPane = (): string | null => {
    if (parsed.path === '/new' || parsed.path.startsWith('/new?')) {
      if (nav) openRoute(parsed.path, nav)
      return null
    }
    pane = openViewFromCard(
      { path: parsed.path, ...(opts.title ? { title: opts.title } : {}) },
      {
        placement: opts.placement,
        target: opts.target,
        session: opts.session,
        navigate: navVoid,
      },
    )
    return pane
  }

  if (parsed.crossSpace) {
    const decision = openAcrossLenses(
      {
        kind: parsed.crossSpace.kind,
        id: parsed.crossSpace.id,
        project: opts.project,
        title: opts.title,
        href: parsed.path,
        open: openInPane,
      },
      { navigate: nav },
    )
    return { opened: true, parsed, decision, pane }
  }

  openInPane()
  return { opened: true, parsed, decision: { action: 'open' }, pane }
}

/** Open a `theuth://...` deep link or app-relative `/...` route; returns `true` if accepted. */
export function openDeepLink(raw: unknown, opts: OpenDeepLinkOptions = {}): boolean {
  return openDeepLinkWithResult(raw, opts).opened
}

/** Copy a `theuth://` deep link to the clipboard and confirm via the status bar. */
export async function copyDeepLink(url: string, label = 'link'): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(url)
    notify(`Copied ${label}`)
    return true
  } catch {
    notify.error(`Could not copy ${label}`)
    return false
  }
}
