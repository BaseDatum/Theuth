import type { useNavigate } from '@tanstack/react-router'
import {
  chatLeaves,
  isDraft,
  setSpaceNavigator,
  type SpaceSwitchOpts,
  usePanes,
  workspacePreferredChatLeaves,
  type WorkspaceRecord,
} from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import { active } from '@/store/engine-scope'

type SpaceNavigateCall = (
  opts: { to: '/c/$session'; params: { session: string } } | { to: '/workspace' } | { href: string },
) => unknown

/** Router navigate a Space switch moves the view with (the app's `useNavigate()`, or a fake in tests). */
export type SpaceNavigate = ReturnType<typeof useNavigate> | SpaceNavigateCall

/** The view of Space `record`: its saved full-screen route when set (unless `opts.ignoreRoute`), else `/c/<focused or
 * first valid chat>`, else `/workspace` (the empty state). Returns what `navigate` returned. */
function navigateToSpace(go: SpaceNavigateCall, record: WorkspaceRecord, opts?: SpaceSwitchOpts): unknown {
  const { ws, leaves, focused, activeWorkspaceId } = usePanes.getState()

  if (!opts?.ignoreRoute && record.route && record.route.startsWith('/')) return go({ href: record.route })

  const sessions = active().qc.getQueryData<SessionSummary[]>(queryKeys.sessions) ?? []
  const listed = new Set(sessions.map((s) => s.id))
  const ok = (s: string): boolean => !isDraft(s) && (listed.size === 0 || listed.has(s))

  let chat: string | null
  if (ws !== null && record.id === activeWorkspaceId) {
    const laid = chatLeaves(leaves).filter(ok)
    chat = (focused !== null && laid.includes(focused) ? focused : null) ?? workspacePreferredChatLeaves(record).find(ok) ?? laid[0] ?? null
  } else {
    chat = workspacePreferredChatLeaves(record).find(ok) ?? null
  }

  return chat ? go({ to: '/c/$session', params: { session: chat } }) : go({ to: '/workspace' })
}

/**
 * Register the router navigate that every Space switch moves the view with: the picker, ⌘1…⌘9, swipe, create, the
 * archive/delete fallbacks, remote deletion and a cross-Space link's Back all end in `usePanes.switchWorkspace`, which
 * navigates through this. Called once at the app root; returns the unregister.
 */
export function registerSpaceNavigate(navigate: SpaceNavigate): () => void {
  const go = navigate as SpaceNavigateCall
  const navigator = (record: WorkspaceRecord, opts?: SpaceSwitchOpts) => navigateToSpace(go, record, opts)
  setSpaceNavigator(navigator)
  return () => setSpaceNavigator(null)
}
