// Design 248: component tests for EffortCard, RequestRow, StackedApprovalRow, WhenYouCanCard, and DigestCard.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { ATTENTION_FIXTURE, ATTENTION_FIXTURE_NOW as NOW, design248Fixture } from '@/components/settings/attention-fixtures'
import { ATTENTION_SIM, SANDBOXES_SIM, SECRET_REQUESTS_SIM } from '@/components/settings/sandbox-queries'
import type * as Router from '@tanstack/react-router'
import type * as Rpc from '@/lib/rpc'
import { BulkBar } from './BulkBar'
import { DigestCard, EffortCard, RequestRow, StackedApprovalRow, WhenYouCanCard } from './EffortCard'
import { digestSummary, groupByEffort, laneOf } from './model'
import { useReply } from './queries'

const rpc = vi.hoisted(() => ({
  send_input: vi.fn(async (session: string, _text: string, _files: string[], _delivery: null) => session),
  load_session: vi.fn(async () => ({ history: [] })),
}))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    sandboxes_list: async () => SANDBOXES_SIM,
    secret_requests_list: async () => SECRET_REQUESTS_SIM,
    send_input: rpc.send_input,
    load_session: rpc.load_session,
  }),
}))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children }: { children: ReactNode }) => createElement('a', null, children),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn() }) }))

const client = () => new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
const M = design248Fixture(NOW)
const F = ATTENTION_FIXTURE

async function render(node: ReactNode, qc = client()): Promise<string> {
  const paint = () => renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: node }))
  for (let pass = 0; pass < 2; pass++) {
    paint()
    for (const query of qc.getQueryCache().findAll()) await qc.fetchQuery({ ...query.options, queryKey: query.queryKey })
  }
  return paint()
}

test('EffortCard opens with effort header rooted at owner, asker identity first, outcomes, and waiting behind it', async () => {
  rpc.load_session.mockClear()
  const groups = groupByEffort(M.filter((i) => laneOf(i) === 'stopped'), NOW)
  const vault = groups[0]!
  const html = await render(
    createElement(EffortCard, {
      group: vault,
      now: NOW,
      activeId: vault.items[0]!.id,
      focusedKey: null,
      selection: new Set<string>(),
      expandedStacks: new Set<string>(),
      replyKey: null,
      onSelect: () => undefined,
      onOpen: () => undefined,
      onExpandStack: () => undefined,
      onReplyOpenChange: () => undefined,
    }),
  )
  // Effort header rooted at owner
  expect(html).toContain('Vault redesign')
  expect(html).toContain('project vault')
  expect(html).toContain('you')
  expect(html).toContain('Vault lead')
  expect(html).toContain('stops 3 agents · 11 min')
  // Asker identity appears BEFORE ask line
  expect(html.indexOf('Build fixer')).toBeGreaterThan(-1)
  expect(html.indexOf('Build fixer')).toBeLessThan(html.indexOf('Wants to delete target/'))
  expect(html).toContain('claude-acp')
  expect(html).toContain('Running cargo build after the schema split')
  expect(html).toContain('3/7')
  // Risk tag + outcomes + actions + waiting behind
  expect(html).toContain('Destructive')
  expect(html).toContain('Allow →')
  expect(html).toContain('it rebuilds; Test runner resumes when it finishes.')
  expect(html).toContain('Deny →')
  expect(html).toContain('Build fixer stops and reports back to Vault lead.')
  expect(html).toContain('waiting behind it:')
  expect(html).toContain('Test runner')
  expect(html).toContain('Waiting for a fresh build')
  // Second request inside same effort (Migration writer ask with options)
  expect(html).toContain('Migration writer')
  expect(html).toContain('Keep one release')
  expect(html).toContain('Remove now')
  // Zero per-card load_session RPCs (useContextLine deleted!)
  expect(rpc.load_session).not.toHaveBeenCalled()
})

test('StackedApprovalRow folds same-tool approvals inside an effort with Allow all N / Deny all N / Show N', async () => {
  const html = await render(
    createElement(StackedApprovalRow, {
      items: [F[3]!, F[4]!, F[5]!],
      now: NOW,
      entryKey: 'stack:ops:fetch',
      expanded: false,
      onExpand: () => undefined,
    }),
  )
  expect(html).toContain('×3')
  expect(html).toContain('Allow all 3')
  expect(html).toContain('Deny all 3')
  expect(html).toContain('Show 3')
  expect(html).toContain('fetch')
})

test('secret RequestRow opens SecretInline with masked fields and VM origin', async () => {
  const items = ATTENTION_SIM.filter((i) => i.kind === 'secret')
  const html = await render(
    createElement('div', null, ...items.map((i) => createElement(RequestRow, { key: i.id, item: i, now: NOW, openSecret: true }))),
  )
  expect(html).toContain('Postgres login')
  expect(html).toMatch(/<input[^>]*type="text"[^>]*aria-label="value of PGUSER"/)
  expect(html).toMatch(/<input[^>]*type="password"[^>]*aria-label="value of PGPASSWORD"/)
  expect(html).toContain('· on lab')
})

test('finished reply sends trimmed text to send_input', async () => {
  rpc.send_input.mockClear()
  const probe: { send?: (session: string, text: string) => Promise<string> } = {}
  function Probe() {
    probe.send = useReply().send
    return null
  }
  await render(createElement(Probe))
  const session = F[25]!.session as string
  await expect(probe.send!(session, '  retry with a fresh key  ')).resolves.toBe(session)
  expect(rpc.send_input).toHaveBeenCalledWith(session, 'retry with a fresh key', [], null)
})

test('WhenYouCanCard renders compact one-line rows and DigestCard renders kind chips + Mark seen', async () => {
  const lane2 = M.filter((i) => laneOf(i) === 'when_you_can')
  const l2Html = await render(
    createElement(WhenYouCanCard, { items: lane2, now: NOW, activeId: null, focusedKey: null, onOpen: () => undefined }),
  )
  expect(l2Html).toContain('Listing scraper')
  expect(l2Html).toContain('eng-lead desk')
  expect(l2Html).toContain('Proxy provider for T-412')

  const ds = digestSummary(M.filter((i) => laneOf(i) === 'digest'))
  const dHtml = await render(
    createElement(DigestCard, { digest: ds, now: NOW, onOpen: () => undefined, onMarkSeen: () => undefined }),
  )
  expect(dHtml).toContain('✓ 4 finished')
  expect(dHtml).toContain('◫ 2 shown')
  expect(dHtml).toContain('double answered 5')
  expect(dHtml).toContain('p50 back online')
  expect(dHtml).toContain('Mark seen')
})

test('BulkBar offers Allow N / Deny N only when every selected item is an approval', async () => {
  const bar = (approvals: boolean) =>
    render(createElement(BulkBar, { count: 4, approvals, pending: false, onDismiss: () => undefined, onSnooze: () => undefined, onResolve: () => undefined, onClear: () => undefined }))
  const all = await bar(true)
  for (const label of ['4 selected', '>Allow 4<', '>Deny 4<', 'Snooze 4', '>Dismiss 4<']) expect(all).toContain(label)
  const mixed = await bar(false)
  expect(mixed).toContain('>Dismiss 4<')
  expect(mixed).not.toContain('Allow 4')
})
