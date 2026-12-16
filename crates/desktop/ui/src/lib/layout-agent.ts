// Agent layout control listener (Pattern A, alongside `lib/page-preview.ts` and `lib/fence-snapshot.ts`):
// subscribes to `artifact.layout-command-requested@1` and `artifact.layout-command-resolved@1`, executes the requested
// `LayoutOp` against `lib/panes.ts`, and replies via `answer_layout_command`.

import {
  isSessionInActiveSpace,
  openAcrossLenses,
  resolveSessionRootProject,
  spaceLabelForProject,
} from '@/lib/cross-space'
import { parseDeepLink } from '@/lib/deep-links'
import { notify } from '@/lib/notify'
import {
  applyLayoutOp,
  IGNORED_WORKSPACE_ROUTE_PREFIXES,
  type LayoutCommandAnswer,
  type LayoutOp,
} from '@/lib/panes'
import { viewTitle } from '@/lib/view-title'
import { useConnection } from '@/store/connection'
import { on } from '@/store/sessions'

export type LayoutCommandRequestedEvent = {
  type: 'LayoutCommandRequested'
  id: string
  session: string
  op: LayoutOp
}

export type LayoutCommandResolvedEvent = {
  type: 'LayoutCommandResolved'
  id: string
}

type RawOn = (topic: string, type: string, cb: (event: unknown) => void) => () => void
type LayoutApi = {
  answer_layout_command?: (id: string, answer: LayoutCommandAnswer, session?: string | null) => Promise<boolean>
}

export const LAYOUT_REQUESTED_TOPIC = 'artifact.layout-command-requested@1'
export const LAYOUT_RESOLVED_TOPIC = 'artifact.layout-command-resolved@1'

function isHarnessWidePath(path: string): boolean {
  const pathname = path.split(/[?#]/, 1)[0] ?? ''
  return IGNORED_WORKSPACE_ROUTE_PREFIXES.some((p) => pathname === p || pathname.startsWith(`${p}/`))
}

/**
 * Execute an `open_view` layout op respecting Space boundaries:
 * - Target in active Space (or Main, or harness-wide) → opens in a pane in the active Space.
 * - Target uniquely owned by another active Space → switches to that Space (with "← Back" notice) and opens it there.
 * - Target Unfiled or in multiple Spaces → opens in the temporary Peek overlay without touching the current layout.
 */
function executeOpenView(
  op: Extract<LayoutOp, { op: 'open_view' }>,
  session: string,
  navigate: (href: string) => unknown,
  activeRoute: string,
): LayoutCommandAnswer {
  const parsed = parseDeepLink(op.path)
  if (!parsed) {
    return applyLayoutOp(op, session, navigate, activeRoute)
  }

  const normalizedOp: Extract<LayoutOp, { op: 'open_view' }> = { ...op, path: parsed.path }
  const title = viewTitle(parsed.path, op.title)
  const navVoid = (href: string) => {
    void navigate(href)
  }

  // Harness-wide routes (settings, attention, costs, agents, routines, knowledge, …) open directly in the active Space
  // even if the calling agent session lives in another Space.
  if (parsed.crossSpace === null && isHarnessWidePath(parsed.path)) {
    const anchorSession = session && isSessionInActiveSpace(session) ? session : ''
    return applyLayoutOp(normalizedOp, anchorSession, navVoid, activeRoute)
  }

  // Project-scoped target (entity route like `/c/<id>`, `/tasks/<id>`, `/notes/<id>`, `/decks/<id>`), or a space-scoped
  // list route (`/tasks`, `/notes`, `/decks`) requested by an out-of-Space session: delegate to `openAcrossLenses`.
  const callerInActive = !session || isSessionInActiveSpace(session)
  if (parsed.crossSpace === null && callerInActive) {
    return applyLayoutOp(normalizedOp, session, navVoid, activeRoute)
  }

  const crossTarget =
    parsed.crossSpace !== null
      ? {
          kind: parsed.crossSpace.kind,
          id: parsed.crossSpace.id,
          project: undefined as string | null | undefined,
        }
      : {
          // Non-entity list route requested by an out-of-Space session: follow the caller session's project,
          // using a non-session Peek kind so PeekBody renders the route via PeekRouteBody rather than LiveSession.
          kind: 'task' as const,
          id: parsed.path,
          project: resolveSessionRootProject(session) ?? null,
        }

  const box: { reply: LayoutCommandAnswer | null } = { reply: null }
  const decision = openAcrossLenses(
    {
      kind: crossTarget.kind,
      id: crossTarget.id,
      ...(crossTarget.project !== undefined ? { project: crossTarget.project } : {}),
      title,
      href: parsed.path,
      open: () => {
        const anchor = session && isSessionInActiveSpace(session) ? session : ''
        box.reply = applyLayoutOp(normalizedOp, anchor, navVoid, activeRoute)
      },
    },
    { navigate },
  )

  if (decision.action === 'peek') {
    return {
      kind: 'done',
      result: { pane: 'peek', path: parsed.path, title, reused: false, peeked: true },
    }
  }

  const finalReply = box.reply
  if (!finalReply) {
    return { kind: 'failed', reason: 'failed to open view' }
  }
  if (decision.action === 'switch' && finalReply.kind === 'done' && finalReply.result && typeof finalReply.result === 'object') {
    return {
      kind: 'done',
      result: { ...(finalReply.result as Record<string, unknown>), switched_space: decision.space.id },
    }
  }
  return finalReply
}

/**
 * Wire the two layout command events in the main window (never a popout, island, or overlay).
 * Returns the unsubscribe cleanup function.
 */
export function installLayoutAgent(
  navigate: (href: string) => unknown,
  getActiveRoute?: () => string,
): () => void {
  const handled = new Set<string>()
  const subscribe = on as unknown as RawOn

  const answer = (id: string, session: string, reply: LayoutCommandAnswer) => {
    const api = useConnection.getState().api as unknown as LayoutApi | null
    void api?.answer_layout_command?.(id, reply, session)?.catch(() => {})
  }

  const offs = [
    subscribe(LAYOUT_REQUESTED_TOPIC, 'LayoutCommandRequested', (raw) => {
      const e = raw as LayoutCommandRequestedEvent
      if (!e?.id || handled.has(e.id)) return
      if (!useConnection.getState().api) return
      handled.add(e.id)
      const activeRoute =
        getActiveRoute?.() ??
        (typeof window !== 'undefined' ? `${window.location.pathname}${window.location.search}` : '/')
      let reply: LayoutCommandAnswer
      if (e.op.op === 'open_view') {
        try {
          reply = executeOpenView(e.op, e.session, navigate, activeRoute)
        } catch (err) {
          reply = { kind: 'failed', reason: err instanceof Error ? err.message : String(err) }
        }
      } else if (e.op.op !== 'list' && e.session && !isSessionInActiveSpace(e.session)) {
        const project = resolveSessionRootProject(e.session) ?? null
        const { label } = spaceLabelForProject(project)
        notify.info(`Agent layout request in ${label}`, {
          id: `layout-agent:${e.session}`,
          action: {
            label: `Open in ${label}`,
            onClick: () => openAcrossLenses({ kind: 'session', id: e.session, project }, { navigate }),
          },
        })
        reply = { kind: 'failed', reason: 'not_in_active_space' }
      } else {
        try {
          reply = applyLayoutOp(e.op, e.session, navigate, activeRoute)
        } catch (err) {
          reply = { kind: 'failed', reason: err instanceof Error ? err.message : String(err) }
        }
      }
      answer(e.id, e.session, reply)
    }),
    subscribe(LAYOUT_RESOLVED_TOPIC, 'LayoutCommandResolved', (raw) => {
      const e = raw as LayoutCommandResolvedEvent
      if (e?.id) handled.delete(e.id)
    }),
  ]

  return () => {
    for (const off of offs) off()
    handled.clear()
  }
}
