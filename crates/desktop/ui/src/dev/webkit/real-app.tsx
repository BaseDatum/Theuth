// Shared boot for the WebKit fixtures (`dev/tab-close-fixture.tsx`, `dev/session-menu-child-fixture.tsx`): what qa runs, minus the engine.
// The real `routeTree` under `MainShell` (sidebar, status bar, `c.$session` → `Panes` → `LiveSession` header → `SessionMenu`), view tiles
// that render `/terminal/$engine/$shell` through their own nested router into the real xterm `Terminal`; only the engine is faked:
// `api` answers from `answers`, `client.stream` plays a prompt and records into `window.__shell` what the shell would receive.
// `window.__events` lists what the page saw (trusted flag, targets, focus); drive it with `dev/webkit/wk.swift`.
import '@fontsource-variable/inter'
import '@/styles.css'
import { RouterProvider, createMemoryHistory, createRouter } from '@tanstack/react-router'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { LOCAL, useEngines } from '@/link/engines'
import { initTheme, setTheme } from '@/lib/theme'
import { installTrace } from '@/lib/trace'
import { routeTree } from '@/routeTree.gen'
import type { Api } from '@/rpc/bindings/client'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { EngineProvider, active } from '@/store/engine-scope'
import { useSessions } from '@/store/sessions'

export const query = new URLSearchParams(location.search)

/** Every page-level event qa's clicks produce, in order, with the facts that differ between engines. */
function record(events: string[]): void {
  const t0 = performance.now()
  const desc = (n: EventTarget | null): string => {
    if (!(n instanceof Element)) return n === window ? 'window' : n === document ? 'document' : 'null'
    const part = n.closest('[data-trellis-part]')?.getAttribute('data-trellis-part')
    const role = n.closest('[role]')?.getAttribute('role')
    const cls = typeof n.className === 'string' ? n.className.split(/\s+/).find((c) => /^xterm/.test(c)) : undefined
    return `${n.tagName.toLowerCase()}${part ? `[${part}]` : ''}${role ? `{${role}}` : ''}${cls ? `.${cls}` : ''}`
  }
  for (const type of ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click']) {
    document.addEventListener(
      type,
      (e) => {
        const view = (e.target as Element).closest?.('[data-view]')?.getAttribute('data-view')
        events.push(`${Math.round(performance.now() - t0)} ${type} trusted=${e.isTrusted} target=${desc(e.target)}${view ? ` view=${view}` : ''} defaultPrevented=${e.defaultPrevented}`)
      },
      true,
    )
    window.addEventListener(type, (e) => events.length && e.defaultPrevented && events.push(`${Math.round(performance.now() - t0)} ${type} bubbled-defaultPrevented`), false)
  }
  for (const type of ['focusin', 'focusout']) document.addEventListener(type, (e) => events.push(`${Math.round(performance.now() - t0)} ${type} ${desc(e.target)}`), true)
  for (const type of ['blur', 'focus']) window.addEventListener(type, () => events.push(`${Math.round(performance.now() - t0)} window-${type} hasFocus=${document.hasFocus()}`))
  document.addEventListener('visibilitychange', () => events.push(`${Math.round(performance.now() - t0)} visibility=${document.visibilityState}`))
}

/** A whole `SessionSummary` (the sidebar reads every field); `over` names what differs. */
export function sessionRow(id: string, over: Partial<SessionSummary> = {}): SessionSummary {
  const at = new Date(Date.now() - 60_000).toISOString()
  return {
    agent: null, archived: false, created_at: at, cwd: null, desk: null, effort: null, environments: [], epoch: 1, finished_at: at,
    harness_model: null, here: true, id, kind: 'chat', memory: 'on', model: 'qa-model', name: null, notebook: null, observed: null,
    owner: 'me', parent: null, pinned: false, project: null, retention: 'keep', running: false, tags: [], title: id, updated_at: at,
    ...over,
  } as SessionSummary
}

export type Boot = {
  /** The chat the route opens (`/c/<chat>`). */
  chat: string
  /** Another route to open instead (`/settings/app`). */
  path?: string
  /** Sidebar rows (`sessionRow`). */
  rows: SessionSummary[]
  /** Engine answers added to (or replacing) the built-in ones, by method name. */
  answers?: Record<string, (...a: unknown[]) => unknown>
}

/** Mount the real app at `/c/<chat>` with a fake engine; resolves with the router. */
export function bootRealApp({ chat, path, rows, answers: extra }: Boot) {
  initTheme()
  installTrace()
  setTheme(query.has('light') ? 'light' : 'dark')
  const events: string[] = []
  const shell: string[] = []
  const errors: string[] = []
  const calls: string[] = []
  Object.assign(window, { __events: events, __shell: shell, __errors: errors, __calls: calls })
  window.addEventListener('error', (e) => errors.push(`error ${e.message}`))
  window.addEventListener('unhandledrejection', (e) => errors.push(`rejection ${String(e.reason)}`))
  record(events)

  // The desktop shell's webview: `isTauri()`, `isDesktop()` (macOS UA). `invoke` answers the few commands this path reaches.
  Object.assign(window, {
    __TAURI_INTERNALS__: {
      invoke: async (cmd: string) => {
        calls.push(`invoke ${cmd}`)
        return cmd === 'cli_path' ? '/Applications/theuth.app/Contents/MacOS/t' : cmd === 'plugin:event|listen' ? 1 : null
      },
      transformCallback: () => 0,
      metadata: { currentWindow: { label: 'main' }, currentWebview: { label: 'main' } },
    },
    __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener: () => {} },
  })

  const bucket = { calls: 0, dispatched: 0, returned: [], estimated_for_unavailable: [], tokens: { input: 0, output: 0, cache_read: 0, cache_write: 0, unknown_calls: 0 }, unavailable: 0, unresolved: 0 }
  const answers: Record<string, (...a: unknown[]) => unknown> = {
    list_sessions: () => rows,
    mesh_status: () => ({ self_id: 'me', self_name: 'This Mac', joined: false, nodes: [], peers: [], lease: { holder: null } }),
    get_approvals: () => ({ global: true, session: true }),
    get_communication: () => ({ global: true, effective: true, scope: 'owner', alias: null }),
    get_always_ask: () => ({ global: [], session: [], inherited: [] }),
    list_jobs: () => [],
    a2a_status: () => ({ exports: [] }),
    plugin_surfaces: () => [],
    a2a_exports: () => [],
    session_cost: () => ({ direct: bucket, descendants: bucket, total: bucket, history_coverage: 'complete', scope: 'direct', remote_meter_gaps: 0, delta_suspected: false, remote_tokens: [], children: [] }),
    get_todos: () => ({ items: [], revision: 0 }),
    list_peer_messages: () => ({ awaiting_answer: [], awaiting_reply: [], cursor: null, messages: [] }),
    get_advisor: () => ({ state: 'off', notes: [] }),
    advisor_status: () => ({ state: 'off', notes: [] }),
    engine_shell: (_e, s) => ({ engine: 'me', shell: s ?? 'main' }),
    shell_input: () => null,
    shell_close: () => null,
    load_session: (id) => ({ id, history: [], running: false, agent: null, resume: null, has_more: false, total: 0, parent: rows.find((r) => r.id === id)?.parent ?? null, project: rows.find((r) => r.id === id)?.project ?? null }),
    ...extra,
  }
  const api = new Proxy({} as Api, {
    get: (_t, name: string) =>
      name === 'then'
        ? undefined
        : async (...a: unknown[]) => {
            if (name === 'engine_shell') shell.push(`engine_shell ${JSON.stringify(a)}`)
            if (name === 'shell_input') shell.push(`shell_input ${JSON.stringify(a[1] ?? a[2])}`)
            if (name === 'shell_close') shell.push(`shell_close ${JSON.stringify(a)}`)
            if (answers[name]) return answers[name]!(...a)
            calls.push(`api ${name} (default)`)
            return []
          },
  })
  const client = {
    generation: 0,
    discovery: undefined,
    stream: async (method: string, _p: unknown[], _u: string, on: (c: unknown) => void) => {
      if (method === 'subscribe_shell') queueMicrotask(() => on({ type: 'data', data: 'JCA=' }))
      return async () => {}
    },
  } as unknown as RpcClient
  active().connection.setState({ api, client, info: null, state: 'open', discovery: { ...active().connection.getState().discovery, phase: 'legacy' } })
  useEngines.setState({ active: LOCAL })
  for (const r of rows) {
    useSessions.getState().ensure(r.id)
    if (r.parent) useSessions.setState((st) => ({ sessions: { ...st.sessions, [r.id]: { ...st.sessions[r.id]!, parent: r.parent } as never } }))
  }

  const router = createRouter({ routeTree, history: createMemoryHistory({ initialEntries: [path ?? `/c/${chat}`] }) })
  createRoot(document.getElementById('root') as HTMLElement).render(
    <StrictMode>
      <EngineProvider engine={LOCAL}>
        <RouterProvider router={router} />
      </EngineProvider>
    </StrictMode>,
  )
  return router
}
