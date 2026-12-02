import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import type { ApprovalBatchDecision, ApprovalWithSecrets, SecretReadRef, SecretShowApi } from '@/lib/secret-show-wire'
import type { SecretApprovalBatch } from '@/store/secret-batch'
import { BatchApprovalCard } from './BatchApprovalCard'

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<object>()),
  useApi: () => ({ resolve_approval: vi.fn(async () => true) }),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn(), message: vi.fn() }) }))

const DB: SecretReadRef = { id: 'vault:prod-db.admin.password', label: 'prod-db.admin.password', source: 'vault', conn: null }
const GH: SecretReadRef = { id: 'bw/vw/3f1c', label: 'bw · GitHub — CI bot', source: 'bw', conn: 'vw' }
const NPM: SecretReadRef = { id: 'bw/vw/9a8b', label: 'bw · npm publish token', source: 'bw', conn: 'vw' }

function makeApproval(id: string, secretReads: SecretReadRef[], session = 'main', tool = 'shell'): ApprovalWithSecrets {
  return {
    type: 'ApprovalRequested',
    id,
    session,
    tool,
    args: { command: `cmd-${id}` },
    risk: 'mutating',
    human_only: false,
    always_ask: true,
    secret_reads: secretReads,
    root_session: 'main',
  }
}

function makeBatch(overrides: Partial<SecretApprovalBatch> = {}): SecretApprovalBatch {
  const approvals = [
    makeApproval('a1', [DB], 'main', 'shell'),
    makeApproval('a2', [GH], 'sub-1', 'http_request'),
    makeApproval('a3', [NPM, GH], 'sub-1', 'shell'),
  ]
  return {
    id: 'batch:main:1',
    rootSession: 'main',
    approvals,
    ids: approvals.map((a) => a.id),
    openedAt: 10_000,
    lastArrivedAt: 12_000,
    closesAt: 17_000,
    sealed: false,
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
const button = (text: string) =>
  [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === text)

afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  document.body.innerHTML = ''
})

test('renders collecting banner while unsealed, chips with counts, and seals + updates eligibility on chip click', async () => {
  const onSeal = vi.fn()
  const secretApi = makeSecretApi()
  await mount(
    h(BatchApprovalCard, {
      batch: makeBatch(),
      now: 13_000,
      agents: { 'sub-1': { id: 'sub-1', name: 'release-agent' } as never },
      allowSessionRemember: true,
      onSeal,
      secretApi,
    }),
  )

  expect(document.querySelector('[data-batch-collecting]')?.textContent).toContain('window closes in 4 s')
  expect(document.querySelector('[data-batch-summary]')?.textContent).toBe('3 of 3 calls · 3 of 3 secrets')
  expect(button('Approve selected (3)')?.disabled).toBe(true)

  // Click GH chip -> seals batch and denies BOTH a2 (GH) and a3 (NPM + GH); a1 (DB) still runs.
  const ghChip = document.querySelector<HTMLButtonElement>(`[data-secret-chip="${GH.id}"]`)!
  await click(ghChip)
  expect(onSeal).toHaveBeenCalledWith('batch:main:1')
  expect(ghChip.getAttribute('aria-checked')).toBe('false')
  expect(document.querySelector('[data-batch-call="a1"]')?.getAttribute('data-will-run')).toBe('true')
  expect(document.querySelector('[data-batch-call="a2"]')?.getAttribute('data-will-run')).toBe('false')
  expect(document.querySelector('[data-batch-call="a3"]')?.getAttribute('data-will-run')).toBe('false')
  expect(document.querySelector('[data-batch-summary]')?.textContent).toBe('1 of 3 calls · 2 of 3 secrets')
  expect(button('Approve selected (1)')?.disabled).toBe(false)

  // Check "Don't ask again" and submit Approve selected (1).
  const rememberBox = document.querySelector<HTMLInputElement>('[data-session-remember]')!
  await click(rememberBox)
  await click(button('Approve selected (1)')!)

  expect(secretApi.resolveApprovalBatch).toHaveBeenCalledWith(
    [
      { id: 'a1', decision: 'allow', reason: null },
      { id: 'a2', decision: 'deny', reason: 'excluded by owner' },
      { id: 'a3', decision: 'deny', reason: 'excluded by owner' },
    ],
    { root_session: 'main', secret_ids: [DB.id] },
  )
})

test('sealed batch omits collecting banner; hides remember toggle when allowSessionRemember is false', async () => {
  const secretApi = makeSecretApi()
  await mount(
    h(BatchApprovalCard, {
      batch: makeBatch({ sealed: true }),
      now: 20_000,
      allowSessionRemember: false,
      onSeal: vi.fn(),
      secretApi,
    }),
  )

  expect(document.querySelector('[data-batch-collecting]')).toBeNull()
  expect(document.querySelector('[data-session-remember]')).toBeNull()

  await click(button('Deny all')!)
  expect(secretApi.resolveApprovalBatch).toHaveBeenCalledWith(
    [
      { id: 'a1', decision: 'deny', reason: null },
      { id: 'a2', decision: 'deny', reason: null },
      { id: 'a3', decision: 'deny', reason: null },
    ],
    null,
  )
})

test('resets remember when all chips are deselected and never sends sessionAllow when selectedSecretCount === 0', async () => {
  const secretApi = makeSecretApi()
  await mount(
    h(BatchApprovalCard, {
      batch: makeBatch({ sealed: true }),
      now: 20_000,
      allowSessionRemember: true,
      onSeal: vi.fn(),
      secretApi,
    }),
  )

  const rememberBox = document.querySelector<HTMLInputElement>('[data-session-remember]')!
  await click(rememberBox)
  expect(rememberBox.checked).toBe(true)

  // Deselect all 3 chips -> checkbox hides and remember resets.
  for (const id of [DB.id, GH.id, NPM.id]) {
    await click(document.querySelector<HTMLButtonElement>(`[data-secret-chip="${id}"]`)!)
  }
  expect(document.querySelector('[data-session-remember]')).toBeNull()

  // Clicking Approve all 3 must NOT send sessionAllow.
  await click(button('Approve all 3')!)
  expect(secretApi.resolveApprovalBatch).toHaveBeenCalledWith(
    [
      { id: 'a1', decision: 'allow', reason: null },
      { id: 'a2', decision: 'allow', reason: null },
      { id: 'a3', decision: 'allow', reason: null },
    ],
    null,
  )

  // Re-selecting a chip shows the remember checkbox unchecked (it was reset when hidden).
  await click(document.querySelector<HTMLButtonElement>(`[data-secret-chip="${DB.id}"]`)!)
  const reappeared = document.querySelector<HTMLInputElement>('[data-session-remember]')!
  expect(reappeared).not.toBeNull()
  expect(reappeared.checked).toBe(false)
})
