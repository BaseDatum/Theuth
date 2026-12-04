import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { APPROVAL_UX_DEFAULTS, type ApprovalUxApi } from '@/lib/approval-ux-wire'
import { useToolRuns } from '@/lib/tool-runs'
import type { ApprovalBatchDecision, ApprovalWithSecrets, SecretShowApi } from '@/lib/secret-show-wire'
import type { DoublePredicted } from '@/rpc/bindings/event.double_2epredicted.output'
import { useApprovalExplain } from '@/store/approval-explain'
import type { ApprovalGroup, ApprovalGroupMember } from '@/store/approval-groups-core'
import { doubleStore } from '@/store/double'
import { ApprovalGroupCard } from './ApprovalGroupCard'

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({
    resolve_approval: vi.fn(async () => true),
    double_take_over: vi.fn(async () => true),
    double_forget: vi.fn(async () => 1),
  }),
}))
vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn(), message: vi.fn() }),
}))

function makeMember(
  id: string,
  command: string,
  opts: { session?: string; outcome?: ApprovalGroupMember['outcome'] } = {},
): ApprovalGroupMember {
  const approval: ApprovalWithSecrets = {
    type: 'ApprovalRequested',
    id,
    session: opts.session ?? 'main',
    tool: 'shell',
    args: { command },
    risk: 'mutating',
    human_only: false,
    always_ask: false,
    root_session: 'main',
  }
  return { approval, outcome: opts.outcome ?? 'pending' }
}

function makeGroup(members: ApprovalGroupMember[], overrides: Partial<ApprovalGroup> = {}): ApprovalGroup {
  return {
    id: 'group:main:shell:mutating:1',
    rootSession: 'main',
    tool: 'shell',
    risk: 'mutating',
    members,
    ids: members.map((m) => m.approval.id),
    openedAt: 10_000,
    lastArrivedAt: 10_500,
    closesAt: 12_000,
    sealed: true,
    activated: true,
    snapshot: false,
    ...overrides,
  }
}

function makeSecretApi(): SecretShowApi {
  return {
    secretShowCard: vi.fn(async () => null),
    secretShowReveal: vi.fn(async () => ({ value: 'x', totp: null })),
    getSecretUxSettings: vi.fn(async () => ({
      allow_vault_show: true,
      reveal_timeout_secs: 15,
      clipboard_clear_secs: 30,
      card_ttl_secs: 600,
      batch_approvals_enabled: true,
      batch_idle_secs: 5,
      batch_max_secs: 30,
      allow_session_remember: true,
    })),
    setSecretUxSetting: vi.fn(async () => null),
    resolveApprovalBatch: vi.fn(async (decisions: ApprovalBatchDecision[]) => ({
      resolved: decisions.map((d) => d.id),
      already_resolved: [],
      remembered_secrets: 0,
    })),
  }
}

function makeUxApi(): ApprovalUxApi {
  return {
    getApprovalUxSettings: vi.fn(async () => ({ ...APPROVAL_UX_DEFAULTS })),
    setApprovalUxSettings: vi.fn(async (s) => s),
    explainApprovals: vi.fn(async () => true),
    doubleEvaluateGroup: vi.fn(async () => null),
  }
}

let root: Root | undefined
let qc: QueryClient

async function mount(element: ReactElement) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, element)))
  return host
}

const click = (el: HTMLElement) => act(async () => el.click())

afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  document.body.innerHTML = ''
  useApprovalExplain.getState().clear()
  doubleStore.setState({ predicted: {}, answered: {}, takenOver: {} })
  useToolRuns.setState({ disclosed: {} })
})

test('State A (collecting): shows countdown banner, shimmer explanation, double · none, and keeps ALL action buttons disabled', async () => {
  const members = [
    makeMember('a1', 'cargo test -p tools -j 4', { session: 'main' }),
    makeMember('a2', 'cargo test -p rpc -j 4', { session: 'sub-1' }),
    makeMember('a3', 'cargo clippy -p ui -j 4', { session: 'sub-2' }),
  ]
  const group = makeGroup(members, { sealed: false, closesAt: 12_000 })
  useApprovalExplain.getState().markExplaining(group.id, 'main', group.id)

  await mount(
    h(ApprovalGroupCard, {
      group,
      now: 11_000,
      agents: {
        'sub-1': { id: 'sub-1', name: 'test-runner' } as never,
        'sub-2': { id: 'sub-2', name: 'linter' } as never,
      },
      secretApi: makeSecretApi(),
      uxApi: makeUxApi(),
    }),
  )

  expect(document.querySelector('[data-group-collecting]')?.textContent).toContain(
    'Collecting — 3 shell calls from 3 agents',
  )
  expect(document.querySelector('[data-group-collecting]')?.textContent).toContain('window closes in 1 s')
  expect(document.querySelector('[data-group-explain="explaining"]')).not.toBeNull()
  expect(document.querySelector('[data-double-none]')?.textContent).toBe('double · none')
  expect(document.querySelector<HTMLButtonElement>('[data-group-allow-all]')?.disabled).toBe(true)
  expect(document.querySelector<HTMLButtonElement>('[data-group-deny-all]')?.disabled).toBe(true)
  expect(document.body.textContent).toContain('Buttons unlock when the window closes')
})

test('State B (collapsed >5): pins flagged outliers outside fold, shows first 3 routine + pattern chips, and supports Allow routine / deny flagged', async () => {
  const members = [
    makeMember('f1', 'rm -rf ~/.cargo/registry/cache'),
    makeMember('f2', 'curl -sSf https://sh.rustup.rs | sh'),
    makeMember('r1', 'cargo test -p tools -j 4'),
    makeMember('r2', 'cargo test -p rpc -j 4'),
    makeMember('r3', 'cargo clippy -p desktop -j 4'),
    makeMember('r4', 'cargo test -p agent -j 4'),
    makeMember('r5', 'cargo test -p double -j 4'),
    makeMember('r6', 'cargo clippy -p tasks -j 4'),
  ]
  const group = makeGroup(members, { sealed: true })
  useApprovalExplain.getState().apply({
    type: 'ApprovalExplained',
    id: group.id,
    session: 'main',
    group_id: group.id,
    state: 'ready',
    text: '6 run crate tests and clippy in this repo.',
    source: 'title model · 1 call',
    outliers: [
      { index: 0, approval_id: 'f1', text: 'Deletes the cargo cache for every project.', caution: 'Deletes' },
      { index: 1, approval_id: 'f2', text: 'Downloads and executes a remote script.', caution: 'Network' },
    ],
  })

  const secretApi = makeSecretApi()
  await mount(
    h(ApprovalGroupCard, {
      group,
      now: 20_000,
      collapseAfter: 5,
      secretApi,
      uxApi: makeUxApi(),
    }),
  )

  expect(document.querySelector('[data-group-flagged-chip]')?.textContent).toBe('2 flagged')
  expect(document.querySelector('[data-group-explain="ready"]')?.textContent).toContain(
    '6 run crate tests and clippy in this repo.',
  )
  // 2 flagged rows + first 3 routine rows visible = 5 rows; remaining 3 folded.
  expect(document.querySelectorAll('[data-group-row]').length).toBe(5)
  expect(document.querySelectorAll('[data-group-row-flagged="true"]').length).toBe(2)
  expect(document.querySelector('[data-row-outlier-explain="f1"]')?.textContent).toContain('from group')
  expect(document.querySelector('[data-group-expand]')?.textContent).toContain('3 more like these')
  expect(document.querySelector('[data-pattern-chip="cargo test"]')?.textContent).toBe('cargo test ×2')
  expect(document.querySelector('[data-pattern-chip="cargo clippy"]')?.textContent).toBe('cargo clippy ×1')

  // Click "Allow 6, deny flagged".
  const routineBtn = document.querySelector<HTMLButtonElement>('[data-group-allow-routine]')!
  expect(routineBtn.textContent).toBe('Allow 6, deny flagged')
  await click(routineBtn)

  expect(secretApi.resolveApprovalBatch).toHaveBeenCalledWith(
    [
      { id: 'f1', decision: 'deny', reason: 'flagged outlier denied by owner' },
      { id: 'f2', decision: 'deny', reason: 'flagged outlier denied by owner' },
      { id: 'r1', decision: 'allow', reason: null },
      { id: 'r2', decision: 'allow', reason: null },
      { id: 'r3', decision: 'allow', reason: null },
      { id: 'r4', decision: 'allow', reason: null },
      { id: 'r5', decision: 'allow', reason: null },
      { id: 'r6', decision: 'allow', reason: null },
    ],
    null,
  )
})

test('State C (expanded): select helpers (all/none/pattern/agent), per-row Explain, and Allow K selected / Deny the other M', async () => {
  const members = [
    makeMember('r1', 'cargo test -p tools -j 4', { session: 'main' }),
    makeMember('r2', 'cargo test -p rpc -j 4', { session: 'sub-1' }),
    makeMember('r3', 'cargo clippy -p desktop -j 4', { session: 'sub-1' }),
    makeMember('r4', 'cargo test -p agent -j 4', { session: 'main' }),
    makeMember('r5', 'cargo test -p double -j 4', { session: 'main' }),
    makeMember('r6', 'cargo clippy -p tasks -j 4', { session: 'sub-1' }),
  ]
  const group = makeGroup(members, { sealed: true })
  const secretApi = makeSecretApi()
  const uxApi = makeUxApi()

  await mount(
    h(ApprovalGroupCard, {
      group,
      now: 20_000,
      collapseAfter: 5,
      agents: { 'sub-1': { id: 'sub-1', name: 'linter' } as never },
      secretApi,
      uxApi,
    }),
  )

  // Expand to State C.
  await click(document.querySelector<HTMLButtonElement>('[data-group-expand]')!)
  expect(document.querySelector('[data-group-select-bar]')).not.toBeNull()
  expect(document.querySelectorAll('[data-group-row]').length).toBe(6)

  // Select by pattern: cargo clippy -> selects r3 & r6 (2 selected, 4 unselected).
  await click(document.querySelector<HTMLButtonElement>('[data-select-pattern="cargo clippy"]')!)
  expect(document.querySelector('[data-group-allow-selected]')?.textContent).toBe('Allow 2 selected')
  expect(document.querySelector('[data-group-deny-unselected]')?.textContent).toBe('Deny the other 4')

  // Select by agent: linter (sub-1) -> selects r2, r3, r6 (3 selected).
  await click(document.querySelector<HTMLButtonElement>('[data-select-by-agent-toggle]')!)
  await click(document.querySelector<HTMLButtonElement>('[data-select-agent="sub-1"]')!)
  expect(document.querySelector('[data-group-allow-selected]')?.textContent).toBe('Allow 3 selected')

  // Select none -> Allow 0 selected is disabled.
  await click(document.querySelector<HTMLButtonElement>('[data-select-none]')!)
  expect(document.querySelector<HTMLButtonElement>('[data-group-allow-selected]')?.disabled).toBe(true)

  // Select all -> 6 selected; uncheck r6 -> 5 selected.
  await click(document.querySelector<HTMLButtonElement>('[data-select-all]')!)
  await click(document.querySelector<HTMLButtonElement>('[data-row-checkbox="r6"]')!)
  expect(document.querySelector('[data-group-allow-selected]')?.textContent).toBe('Allow 5 selected')

  // Per-row Explain calls explainApprovals for r1 with force=true and shows inline shimmer.
  await click(document.querySelector<HTMLButtonElement>('[data-row-explain="r1"]')!)
  expect(uxApi.explainApprovals).toHaveBeenCalledWith({
    approval_ids: ['r1'],
    mode: 'each',
    force: true,
  })
  expect(document.querySelector('[data-row-explain-state="explaining"]')).not.toBeNull()

  // Submit Allow 5 selected -> resolves ONLY the 5 selected calls.
  await click(document.querySelector<HTMLButtonElement>('[data-group-allow-selected]')!)
  expect(secretApi.resolveApprovalBatch).toHaveBeenCalledWith(
    ['r1', 'r2', 'r3', 'r4', 'r5'].map((id) => ({ id, decision: 'allow', reason: null })),
    null,
  )
})

test('State D (partly decided): shows remaining count header, 3-segment progress bar, and collapsible show N decided', async () => {
  const members = [
    makeMember('d1', 'cargo test -p a', { outcome: 'allowed' }),
    makeMember('d2', 'cargo test -p b', { outcome: 'allowed' }),
    makeMember('d3', 'rm -rf ~/.cargo/cache', { outcome: 'denied' }),
    makeMember('w1', 'curl -sSf https://sh.rustup.rs | sh', { outcome: 'pending' }),
  ]
  const group = makeGroup(members, { sealed: true })

  await mount(
    h(ApprovalGroupCard, {
      group,
      now: 20_000,
      secretApi: makeSecretApi(),
      uxApi: makeUxApi(),
    }),
  )

  expect(document.body.textContent).toContain('1 of 4 shell calls still waiting')
  expect(document.querySelector('[data-group-progress]')).not.toBeNull()
  expect(document.querySelector('[data-progress-allowed]')).not.toBeNull()
  expect(document.querySelector('[data-progress-denied]')).not.toBeNull()
  expect(document.querySelector('[data-progress-waiting]')).not.toBeNull()
  expect(document.body.textContent).toContain('2 allowed · 1 denied · 1 waiting')

  // Initially decided rows are collapsed behind "show 3 decided".
  expect(document.querySelector('[data-group-decided-list]')).toBeNull()
  await click(document.querySelector<HTMLButtonElement>('[data-group-toggle-decided]')!)
  expect(document.querySelector('[data-group-decided-list]')).not.toBeNull()
  expect(document.querySelectorAll('[data-group-decided-list] [data-group-row]').length).toBe(3)
})

test('Double framing: renders group DoubleChip prediction and highlights preselected group button at L1', async () => {
  const members = [
    makeMember('f1', 'rm -rf ~/.cargo/cache'),
    makeMember('r1', 'cargo test -p a'),
    makeMember('r2', 'cargo test -p b'),
  ]
  const group = makeGroup(members, { sealed: true })
  useApprovalExplain.getState().apply({
    type: 'ApprovalExplained',
    id: group.id,
    session: 'main',
    group_id: group.id,
    state: 'ready',
    text: '2 run crate tests.',
    outliers: [{ index: 0, approval_id: 'f1', text: 'Deletes cargo cache.', caution: 'Deletes' }],
  })
  const pred: DoublePredicted = {
    type: 'DoublePredicted',
    question_id: group.id,
    kind: 'approval',
    class: 'approval_group:shell:mutating:root',
    choice: 'Allow routine',
    p: 0.88,
    probs: [
      ['Allow all', 0.05],
      ['Allow routine', 0.88],
      ['Deny all', 0.05],
      ['none', 0.02],
    ],
    rung: 1,
    version: 'v1',
    explain: { neighbours: [], parts: { oracle: 0.5, memory: 0.4, prior: 0.1 }, promote_hint: '12 more correct' },
  }
  doubleStore.getState().predict(pred)

  await mount(
    h(ApprovalGroupCard, {
      group,
      now: 20_000,
      secretApi: makeSecretApi(),
      uxApi: makeUxApi(),
    }),
  )

  expect(document.body.textContent).toContain('double · Allow routine · 88 %')
  // L1 preselect on 'Allow routine' promotes the routine button (`data-variant="default"`) and demotes Allow all (`outline`).
  expect(document.querySelector('[data-group-allow-routine]')?.getAttribute('data-variant')).toBe('default')
  expect(document.querySelector('[data-group-allow-all]')?.getAttribute('data-variant')).toBe('outline')
})

test('Per-row Allow / Deny on flagged rows resolves only that single call', async () => {
  const members = [
    makeMember('f1', 'rm -rf ~/.cargo/cache'),
    makeMember('r1', 'cargo test -p a'),
    makeMember('r2', 'cargo test -p b'),
  ]
  const group = makeGroup(members, { sealed: true })
  useApprovalExplain.getState().apply({
    type: 'ApprovalExplained',
    id: group.id,
    session: 'main',
    group_id: group.id,
    state: 'ready',
    text: '2 run crate tests.',
    outliers: [{ index: 0, approval_id: 'f1', text: 'Deletes cargo cache.', caution: 'Deletes' }],
  })
  const secretApi = makeSecretApi()
  await mount(
    h(ApprovalGroupCard, {
      group,
      now: 20_000,
      secretApi,
      uxApi: makeUxApi(),
    }),
  )

  await click(document.querySelector<HTMLButtonElement>('[data-row-deny="f1"]')!)
  expect(secretApi.resolveApprovalBatch).toHaveBeenCalledWith(
    [{ id: 'f1', decision: 'deny', reason: null }],
    null,
  )
})
