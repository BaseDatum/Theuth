import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { cancelSecretClear } from '@/lib/secret-clipboard'
import {
  parseSecretShowReceipt,
  type SecretShowApi,
  type SecretShowCardView,
} from '@/lib/secret-show-wire'
import {
  FIXED_SECRET_MASK,
  FIXED_TOTP_MASK,
  formatTotpCode,
  isTotpUrgent,
  SecretShowCardBody,
  totpDashOffset,
} from './SecretShowCard'

vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn(), message: vi.fn() }) }))

let board = ''
let root: Root | undefined
let qc: QueryClient

function makeApi(overrides: Partial<SecretShowApi> = {}): SecretShowApi {
  return {
    secretShowCard: vi.fn(async () => null),
    secretShowReveal: vi.fn(async () => ({ value: 'default-secret-val', totp: null })),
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
    resolveApprovalBatch: vi.fn(async () => ({ resolved: [], already_resolved: [], remembered_secrets: 0 })),
    ...overrides,
  }
}

function baseCard(overrides: Partial<SecretShowCardView> = {}): SecretShowCardView {
  const now = Date.now()
  return {
    id: 'card-1',
    session: 'sess-1',
    title: 'prod-db.admin.password',
    subtitle: 'Postgres admin · ir-prod1',
    source_kind: 'vault',
    source_badge: 'Vault · v3',
    reason: 'Step 3 of 5: paste at psql prompt',
    fields: [{ key: 'password', label: 'Password', kind: 'secret' }],
    created_ms: now,
    expires_ms: now + 600_000,
    expired: false,
    approved_by_you: true,
    allow_reveal: true,
    reveal_timeout_secs: 15,
    clipboard_clear_secs: 30,
    ...overrides,
  }
}

async function mount(element: ReactElement) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false, gcTime: Infinity } } })
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, element)))
  return host
}

const click = (el: HTMLElement) => act(async () => el.click())

beforeEach(() => {
  board = ''
  vi.stubGlobal('navigator', {
    userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',
    clipboard: {
      writeText: vi.fn(async (t: string) => void (board = t)),
      readText: vi.fn(async () => board),
    },
  })
})

afterEach(async () => {
  cancelSecretClear()
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  document.body.innerHTML = ''
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

test('parseSecretShowReceipt extracts card UUID from non-secret tool output', () => {
  expect(
    parseSecretShowReceipt(
      'Shown secret card for GitHub — CI bot (Bitwarden · vw) — expires in 10m; the value was not returned to you. [secret_show:0190a5b2-0000-7000-8000-000000000001]',
    ),
  ).toBe('0190a5b2-0000-7000-8000-000000000001')
  expect(parseSecretShowReceipt('no receipt here')).toBeNull()
})

test('mask is fixed-width and never reflects the secret value length', async () => {
  const secrets = ['tiny', 'medium-16-chars!', 'a-very-long-secret-value-exceeding-sixty-four-characters-for-testing-mask']
  for (const val of secrets) {
    const api = makeApi({ secretShowReveal: vi.fn(async () => ({ value: val, totp: null })) })
    await mount(h(SecretShowCardBody, { card: baseCard(), session: 'sess-1', api, mobile: false }))
    const valueEl = document.querySelector('[data-secret-value]')!
    // Never fetched on mount, always fixed-width mask.
    expect(api.secretShowReveal).not.toHaveBeenCalled()
    expect(valueEl.textContent).toBe(FIXED_SECRET_MASK)
    expect(valueEl.textContent!.length).toBe(FIXED_SECRET_MASK.length)
    expect(document.body.innerHTML).not.toContain(val)
    await act(async () => root?.unmount())
    root = undefined
    document.body.innerHTML = ''
  }
})

test('Reveal fetches on press, never enters TanStack Query cache, and auto re-hides after reveal_timeout_secs (15 s)', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
  const SECRET = 'hT9#vQ2m!xLp84Zr'
  const api = makeApi({ secretShowReveal: vi.fn(async () => ({ value: SECRET, totp: null })) })
  await mount(h(SecretShowCardBody, { card: baseCard({ reveal_timeout_secs: 15 }), session: 'sess-1', api, mobile: false }))

  await click(document.querySelector<HTMLButtonElement>('[aria-label="Reveal Password"]')!)
  expect(api.secretShowReveal).toHaveBeenCalledWith('card-1', 'password', 'reveal')
  expect(document.querySelector('[data-secret-value]')?.textContent).toBe(SECRET)

  // Value must NEVER enter TanStack Query cache or mutation cache.
  const cached = JSON.stringify([
    ...qc.getQueryCache().getAll().map((q) => q.state),
    ...qc.getMutationCache().getAll().map((m) => m.state),
  ])
  expect(cached).not.toContain(SECRET)

  // Still visible at 14 s; automatically hidden at 15 s.
  await act(async () => void (await vi.advanceTimersByTimeAsync(14_000)))
  expect(document.querySelector('[data-secret-value]')?.textContent).toBe(SECRET)
  await act(async () => void (await vi.advanceTimersByTimeAsync(1_000)))
  expect(document.querySelector('[data-secret-value]')?.textContent).toBe(FIXED_SECRET_MASK)
  expect(document.body.innerHTML).not.toContain(SECRET)
})

test('Copy fetches via copy purpose, never renders plaintext in DOM, and clears clipboard after clipboard_clear_secs (30 s)', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
  const SECRET = 'corr3ct-horse-battery'
  const api = makeApi({ secretShowReveal: vi.fn(async () => ({ value: SECRET, totp: null })) })
  await mount(h(SecretShowCardBody, { card: baseCard({ clipboard_clear_secs: 30 }), session: 'sess-1', api, mobile: false }))

  await click(document.querySelector<HTMLButtonElement>('[aria-label="Copy Password"]')!)
  expect(api.secretShowReveal).toHaveBeenCalledWith('card-1', 'password', 'copy')
  expect(board).toBe(SECRET)
  // Plaintext never rendered into DOM during Copy.
  expect(document.body.innerHTML).not.toContain(SECRET)
  expect(document.querySelector('[data-secret-value]')?.textContent).toBe(FIXED_SECRET_MASK)

  // Clipboard clears after 30 s while unchanged.
  await act(async () => void (await vi.advanceTimersByTimeAsync(29_000)))
  expect(board).toBe(SECRET)
  await act(async () => void (await vi.advanceTimersByTimeAsync(1_000)))
  expect(board).toBe('')
})

test('mobile (phone) renders Copy only and hides Reveal', async () => {
  const api = makeApi()
  await mount(h(SecretShowCardBody, { card: baseCard(), session: 'sess-1', api, mobile: true }))
  expect(document.querySelector('[aria-label="Reveal Password"]')).toBeNull()
  expect(document.querySelector('[aria-label="Copy Password"]')).not.toBeNull()
})

test('live TOTP respects custom item period, turns countdown ring red under 6 s, and refreshes at rollover', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
  let calls = 0
  const api = makeApi({
    secretShowReveal: vi.fn(async () => {
      calls += 1
      return calls === 1
        ? { value: '482913', totp: { period_secs: 60, remaining_secs: 7 } }
        : { value: '910204', totp: { period_secs: 60, remaining_secs: 60 } }
    }),
  })
  const card = baseCard({
    source_kind: 'bw',
    source_badge: 'Bitwarden · vw',
    reveal_timeout_secs: 30,
    fields: [{ key: 'totp', label: 'TOTP', kind: 'totp' }],
  })
  await mount(h(SecretShowCardBody, { card, session: 'sess-1', api, mobile: false }))

  expect(document.querySelector('[data-totp-code]')?.textContent).toBe(FIXED_TOTP_MASK)
  await click(document.querySelector<HTMLButtonElement>('[aria-label="Reveal TOTP"]')!)
  expect(document.querySelector('[data-totp-code]')?.textContent).toBe('482 913')
  expect(document.querySelector('[data-totp-arc]')?.getAttribute('stroke')).toBe('#16a34a')

  // Advance 2 s -> remaining is 5 s (< 6 s) -> ring turns red.
  await act(async () => void (await vi.advanceTimersByTimeAsync(2_000)))
  expect(document.querySelector('[data-totp-arc]')?.getAttribute('stroke')).toBe('#dc2626')

  // Advance 5 s -> rollover triggers fresh TOTP fetch with 60 s period.
  await act(async () => void (await vi.advanceTimersByTimeAsync(5_000)))
  expect(api.secretShowReveal).toHaveBeenCalledTimes(2)
  expect(document.querySelector('[data-totp-code]')?.textContent).toBe('910 204')
  expect(document.querySelector('[data-totp-arc]')?.getAttribute('stroke')).toBe('#16a34a')

  // Pure helper checks for custom period + default 30 s fallback.
  expect(formatTotpCode('482913')).toBe('482 913')
  expect(isTotpUrgent(5)).toBe(true)
  expect(isTotpUrgent(6)).toBe(false)
  expect(totpDashOffset(30, 60)).toBeCloseTo(totpDashOffset(15, 30), 2)
  expect(totpDashOffset(15, 0)).toBeCloseTo(totpDashOffset(15, 30), 2)
})

test('card expiry countdown drops revealed value and shows Expired + Ask to show again', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'] })
  const SECRET = 'ephemeral-token-value'
  const api = makeApi({ secretShowReveal: vi.fn(async () => ({ value: SECRET, totp: null })) })
  const now = Date.now()
  const card = baseCard({ created_ms: now, expires_ms: now + 5_000, reveal_timeout_secs: 60 })
  await mount(h(SecretShowCardBody, { card, session: 'sess-1', api, mobile: false }))

  await click(document.querySelector<HTMLButtonElement>('[aria-label="Reveal Password"]')!)
  expect(document.querySelector('[data-secret-value]')?.textContent).toBe(SECRET)

  await act(async () => void (await vi.advanceTimersByTimeAsync(5_000)))
  expect(document.body.innerHTML).not.toContain(SECRET)
  expect(document.body.textContent).toContain('Expired')
  expect(document.body.textContent).toContain('Ask to show again')
})

test('disables Copy and hides Reveal when card.allow_reveal is false', async () => {
  const api = makeApi()
  await mount(h(SecretShowCardBody, { card: baseCard({ allow_reveal: false }), session: 'sess-1', api, mobile: false }))

  expect(document.querySelector('[aria-label="Reveal Password"]')).toBeNull()
  const copyBtn = document.querySelector<HTMLButtonElement>('[aria-label="Copy Password"]')!
  expect(copyBtn).not.toBeNull()
  expect(copyBtn.disabled).toBe(true)

  await click(copyBtn)
  expect(api.secretShowReveal).not.toHaveBeenCalled()
})
