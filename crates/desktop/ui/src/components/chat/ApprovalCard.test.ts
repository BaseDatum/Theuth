import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import type { ApprovalUxApi } from '@/lib/approval-ux-wire'
import { alwaysAskWhyText, environmentAlwaysAskNames } from '@/lib/always-ask'
import { queryKeys } from '@/lib/rpc'
import type { ApprovalRequested } from "@/rpc/bindings/event.rpc_2estream.output"
import type { AskRequested } from "@/rpc/bindings/method.roster.output"
import type { SessionSummary } from "@/rpc/bindings/method.agent.output"
import { useApprovalExplain } from '@/store/approval-explain'
import { active } from '@/store/engine-scope'
import { dispatch } from '@/store/sessions'
import { ApprovalCard, offersAlwaysAsk, relayedLine } from './ApprovalCard'

const CLOUD = 'c10d'.repeat(16)
vi.mock('@tanstack/react-router', () => ({
  Link: ({ children, params }: { children: ReactNode; params?: { name?: string } }) =>
    createElement('a', { href: params?.name ? `/vault/environments/${params.name}` : '#' }, children),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({ list_sessions: async () => [] }) }))
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: { self_id: 'me', peers: [{ id: CLOUD, name: 'cloud-1', reachable: true }] } }) }))
// A static render reads the stores' initial state, so the engine's methods are stubbed here: only `set_always_ask` is offered.
const can = vi.hoisted(() => ({ mark: false }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: (methods: string[]) => can.mark && methods.includes('set_always_ask') }))

const approval = (session: string): ApprovalRequested => ({ type: 'ApprovalRequested', id: `ap-${session}`, session, tool: 'shell', args: { command: 'cargo test -p replica' }, risk: 'mutating', human_only: false })
const render = (session: string, rows: Pick<SessionSummary, 'id' | 'owner' | 'here'>[]) => {
  const client = new QueryClient()
  client.setQueryData(queryKeys.sessions, rows)
  return renderToStaticMarkup(createElement(QueryClientProvider, { client, children: createElement(ApprovalCard, { approval: approval(session) }) as ReactNode }))
}

test('183 §12.3 / mock panel 3: a card whose session is owned elsewhere is the owner asking, relayed, with its deadline', () => {
  const t0 = Date.now()
  dispatch([{key: 'tools.approval-requested@1', event: approval('remote')}]) // arrived live
  const html = render('remote', [{ id: 'remote', owner: CLOUD, here: false }])
  expect(html).toContain('>cloud-1 asks: shell</div>')
  expect(html).toMatch(/>mutating · relayed from cloud-1 · denies at \d{1,2}:\d{2}[^<]*<\/div>/)
  expect(html).toContain('>Allow</button>')
  expect(html).toContain('>Deny</button>')
  // A session owned here keeps today's card, no relayed line.
  const local = render('local', [{ id: 'local', owner: 'me', here: true }])
  expect(local).toContain('>approval: shell (mutating)</div>')
  expect(local).not.toContain('relayed from')
  // W-6: the owner's 300 s, read as its local clock time.
  const at = new Date(t0 + 300_000).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' })
  expect(relayedLine('destructive', 'xeus', t0 + 300_000)).toBe(`destructive · relayed from xeus · denies at ${at}`)
})

test('183 R1: a card that came from a snapshot has no deadline; resolving or withdrawing prunes the arrival', () => {
  const rows = [{ id: 'snap', owner: CLOUD, here: false }]
  dispatch([{key: 'rpc.stream@1', event: { type: 'PendingPrompts', approvals: [approval('snap')], asks: [], secrets: [] }}])
  const html = render('snap', rows)
  expect(html).toContain('>mutating · relayed from cloud-1</div>')
  expect(html).not.toContain('denies at')
  const st = active().approvals
  dispatch([{key: 'tools.approval-requested@1', event: approval('live')}])
  expect(st.getState().arrived.has('ap-live')).toBe(true)
  dispatch([{key: 'tools.approval-resolved@1', event: { type: 'ApprovalResolved', id: 'ap-live', decision: 'allow', timed_out: false, dismissed: false }}])
  expect(st.getState().arrived.has('ap-live')).toBe(false)
  dispatch([{key: 'tools.approval-requested@1', event: approval('gone')}])
  st.getState().withdraw(new Set(['gone']))
  expect(st.getState().arrived.has('ap-gone')).toBe(false)
})

test('183 R2: a prompt the engine flags `replay: true` (a refocus replay) has no arrival, so no deadline; a live one keeps it', () => {
  const st = active().approvals
  const asks = active().asks
  dispatch([{key: 'tools.approval-requested@1', event: { ...approval('again'), replay: true } as ApprovalRequested}])
  expect(st.getState().pending.map((p) => p.id)).toContain('ap-again')
  expect(st.getState().arrived.has('ap-again')).toBe(false)
  expect(render('again', [{ id: 'again', owner: CLOUD, here: false }])).not.toContain('denies at')
  dispatch([{key: 'tools.approval-requested@1', event: approval('fresh')}])
  expect(st.getState().arrived.has('ap-fresh')).toBe(true)
  // Asks share the store shape: a replayed one is pending without an arrival too.
  dispatch([{key: 'tools.ask-requested@1', event: { type: 'AskRequested', id: 'k1', session: 'again', questions: [], replay: true } as AskRequested}])
  expect(asks.getState().pending.map((p) => p.id)).toContain('k1')
  expect(asks.getState().arrived.has('k1')).toBe(false)
})

test('219 §6.1: an always-ask card carries the badge and no offer; any other card offers "Always ask for <tool>"', () => {
  can.mark = true
  try {
    const card = (always_ask: boolean) => {
      const client = new QueryClient()
      client.setQueryData(queryKeys.sessions, [{ id: 'here', owner: 'me', here: true }])
      return renderToStaticMarkup(createElement(QueryClientProvider, { client, children: createElement(ApprovalCard, { approval: { ...approval('here'), always_ask } }) as ReactNode }))
    }
    const always = card(true)
    expect(always).toContain('>approval: shell (mutating)</div>')
    expect(always).toMatch(/<span[^>]*data-slot="badge"[^>]*>always ask<\/span>/)
    expect(always).toContain('>Allow</button>')
    expect(always).toContain('>Deny</button>')
    expect(always).not.toContain('Always ask for')
    const plain = card(false)
    expect(plain).not.toContain('>always ask</span>')
    expect(plain).toContain('>Always ask for shell</button>')
  } finally {
    can.mark = false
  }
})

test('219 §6.1: no "Always ask for" offer on a human-only card, the nil session, the removal card or an ACP title', () => {
  const base = approval('0190a5b2-0000-7000-8000-000000000001')
  expect(offersAlwaysAsk(base)).toBe(true)
  expect(offersAlwaysAsk({ ...base, always_ask: true })).toBe(false)
  expect(offersAlwaysAsk({ ...base, human_only: true })).toBe(false)
  expect(offersAlwaysAsk({ ...base, session: '00000000-0000-0000-0000-000000000000' })).toBe(false)
  expect(offersAlwaysAsk({ ...base, tool: 'always_ask.remove' })).toBe(false)
  expect(offersAlwaysAsk({ ...base, tool: 'rm -rf build' })).toBe(false)
  can.mark = true
  try {
    const client = new QueryClient()
    client.setQueryData(queryKeys.sessions, [{ id: base.session, owner: 'me', here: true }])
    const html = renderToStaticMarkup(createElement(QueryClientProvider, { client, children: createElement(ApprovalCard, { approval: { ...base, human_only: true } }) as ReactNode }))
    expect(html).toContain('>Allow</button>')
    expect(html).not.toContain('Always ask for')
  } finally {
    can.mark = false
  }
})

test('239 single-card explanation states 1-6: explaining shimmer, ready, caution, obvious, failed + Retry, cancelled', async () => {
  const ap = approval('exp-s1')
  const renderCard = (uxApi?: ApprovalUxApi | null) => {
    const client = new QueryClient()
    client.setQueryData(queryKeys.sessions, [{ id: ap.session, owner: 'me', here: true }])
    return renderToStaticMarkup(
      createElement(QueryClientProvider, {
        client,
        children: createElement(ApprovalCard, { approval: ap, uxApi }) as ReactNode,
      }),
    )
  }

  try {
    // State 1: Explaining shimmer + buttons remain live (never disabled).
    dispatch([
      {
        key: 'tools.approval-explained@1' as never,
        event: {
          type: 'ApprovalExplained',
          id: ap.id,
          session: ap.session,
          state: 'explaining',
        } as never,
      },
    ])
    const s1 = renderCard()
    expect(s1).toContain('data-approval-explain="explaining"')
    expect(s1).toContain('Explaining…')
    expect(s1).not.toMatch(/<button[^>]*\sdisabled(?:="")?(?:\s|>)[^>]*>Allow<\/button>/)
    expect(s1).not.toMatch(/<button[^>]*\sdisabled(?:="")?(?:\s|>)[^>]*>Deny<\/button>/)

    // State 2: Explained sentence + muted `title model` source tag.
    dispatch([
      {
        key: 'tools.approval-explained@1' as never,
        event: {
          type: 'ApprovalExplained',
          id: ap.id,
          session: ap.session,
          state: 'ready',
          text: 'Stops git tracking .orig files older than a week.',
          source: 'title model',
        } as never,
      },
    ])
    const s2 = renderCard()
    expect(s2).toContain('data-approval-explain="ready"')
    expect(s2).toContain('Stops git tracking .orig files older than a week.')
    expect(s2).toContain('title model')

    // State 3: Caution red text + bold prefix.
    dispatch([
      {
        key: 'tools.approval-explained@1' as never,
        event: {
          type: 'ApprovalExplained',
          id: ap.id,
          session: ap.session,
          state: 'ready',
          caution: 'Public',
          text: 'Publishes release v0.42.0 immediately.',
          source: 'title model',
        } as never,
      },
    ])
    const s3 = renderCard()
    expect(s3).toContain('data-approval-explain="caution"')
    expect(s3).toContain('text-danger')
    expect(s3).toContain('>Public: </strong>')
    expect(s3).toContain('Publishes release v0.42.0 immediately.')

    // State 4: Obvious -> no explanation line rendered.
    dispatch([
      {
        key: 'tools.approval-explained@1' as never,
        event: {
          type: 'ApprovalExplained',
          id: ap.id,
          session: ap.session,
          state: 'obvious',
        } as never,
      },
    ])
    const s4 = renderCard()
    expect(s4).not.toContain('data-approval-explain=')

    // State 5: Failed -> muted timeout line + Retry calls explain_approvals with force=true.
    const uxApi: ApprovalUxApi = {
      getApprovalUxSettings: vi.fn(),
      setApprovalUxSettings: vi.fn(),
      explainApprovals: vi.fn(async () => true),
      doubleEvaluateGroup: vi.fn(async () => null),
    }
    dispatch([
      {
        key: 'tools.approval-explained@1' as never,
        event: {
          type: 'ApprovalExplained',
          id: ap.id,
          session: ap.session,
          state: 'failed',
          error: 'model timed out',
        } as never,
      },
    ])
    const host = document.createElement('div')
    document.body.append(host)
    const root = createRoot(host)
    const qc = new QueryClient()
    qc.setQueryData(queryKeys.sessions, [{ id: ap.session, owner: 'me', here: true }])
    await act(async () => {
      root.render(
        createElement(QueryClientProvider, {
          client: qc,
          children: createElement(ApprovalCard, { approval: ap, uxApi }) as ReactNode,
        }),
      )
    })
    expect(host.querySelector('[data-approval-explain="failed"]')?.textContent).toContain(
      'No explanation — model timed out.',
    )
    const retryBtn = host.querySelector<HTMLButtonElement>('[data-approval-explain-retry]')!
    await act(async () => retryBtn.click())
    expect(uxApi.explainApprovals).toHaveBeenCalledWith({
      approval_ids: [ap.id],
      mode: 'each',
      force: true,
    })
    expect(useApprovalExplain.getState().byId[ap.id]?.state).toBe('explaining')
    await act(async () => root.unmount())
    host.remove()

    // State 6: Decided while explaining -> approval resolves & cancelled explanation renders cleanly with no line.
    dispatch([
      { key: 'tools.approval-requested@1', event: ap },
      {
        key: 'tools.approval-explained@1' as never,
        event: { type: 'ApprovalExplained', id: ap.id, session: ap.session, state: 'cancelled' } as never,
      },
      {
        key: 'tools.approval-resolved@1',
        event: { type: 'ApprovalResolved', id: ap.id, decision: 'allow', timed_out: false, dismissed: false },
      },
    ])
    expect(active().approvals.getState().pending.some((p) => p.id === ap.id)).toBe(false)
    expect(renderCard()).not.toContain('data-approval-explain=')
  } finally {
    useApprovalExplain.getState().clear()
  }
})

test('232 §26.2: environment approval card lists all envs, explains why, and falls back to name', () => {
  const multiWhy = {
    kind: 'environment' as const,
    name: 'acme-prod',
    envs: ['acme-prod', 'k8s-eu'],
  }
  expect(environmentAlwaysAskNames(multiWhy)).toEqual(['acme-prod', 'k8s-eu'])
  const multiText = alwaysAskWhyText(multiWhy, 'shell')
  expect(multiText).toContain('acme-prod')
  expect(multiText).toContain('k8s-eu')

  const client = new QueryClient()
  client.setQueryData(queryKeys.sessions, [{ id: 'here', owner: 'me', here: true }])
  const multiHtml = renderToStaticMarkup(
    createElement(QueryClientProvider, {
      client,
      children: createElement(ApprovalCard, {
        approval: {
          ...approval('here'),
          always_ask: true,
          always_ask_why: multiWhy,
        },
      }) as ReactNode,
    }),
  )
  expect(multiHtml).toContain('data-env-approval-band=""')
  expect(multiHtml).toContain('/vault/environments/acme-prod')
  expect(multiHtml).toContain('/vault/environments/k8s-eu')
  expect(multiHtml).toContain('Asked because this call uses acme-prod, k8s-eu.')
  expect(multiHtml).toContain('data-always-ask-why=""')
  expect(multiHtml).toContain('environments &quot;acme-prod&quot;, &quot;k8s-eu&quot;')

  // Wire compatibility: when `envs` is absent, falls back to `name`.
  const singleWhy = { kind: 'environment' as const, name: 'acme-prod' }
  expect(environmentAlwaysAskNames(singleWhy)).toEqual(['acme-prod'])
  const singleHtml = renderToStaticMarkup(
    createElement(QueryClientProvider, {
      client,
      children: createElement(ApprovalCard, {
        approval: {
          ...approval('here'),
          always_ask: true,
          always_ask_why: singleWhy,
        },
      }) as ReactNode,
    }),
  )
  expect(singleHtml).toContain('/vault/environments/acme-prod')
  expect(singleHtml).toContain('Asked because this call uses acme-prod.')
  expect(singleHtml).not.toContain('k8s-eu')
})
