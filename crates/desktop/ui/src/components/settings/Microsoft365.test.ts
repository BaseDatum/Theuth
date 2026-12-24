import { expect, test, vi } from 'vitest'
// The component's imports reach stores that read `localStorage` at import; no DOM in the runner.
vi.hoisted(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined })
})
import type { M365Status } from '@/lib/tauri'
import { type M365Settings, accountText, signedIn } from './Microsoft365'

const settings = (over: Partial<M365Settings> = {}, account: Partial<NonNullable<M365Settings['account']>> = {}): M365Settings =>
  ({
    running: true,
    backend: 'direct',
    writes: false,
    always_ask_sends: true,
    signing_in: false,
    signin_error: null,
    account: { kind: 'direct', signed_in: false, account: null, scopes: [], latched: null, detail: null, ...account },
    ...over,
  }) as M365Settings

const desktop = (over: Partial<M365Status> = {}): M365Status => ({ user: null, tenant: null, resources: [], signing_in: false, outlook: 'https://outlook.office.com', error: null, blocked_until_sign_in: false, ...over })

test('a latched failure shows its reason, says agents stop, and the dot is off even when a token is still held', () => {
  const s = settings({}, { signed_in: true, account: 'sky@contoso.com', latched: { reason: 'tradeweb.okta.com refused the sign-in', since_ms: 1, retry_after_ms: null } })
  expect(accountText(s, null)).toBe('Sign-in failed: tradeweb.okta.com refused the sign-in. Agents do not try again until you sign in.')
  expect(signedIn(s, null)).toBe(false)
})

test('direct: a waiting sign-in wins over an old latch; a failed press says why', () => {
  const waiting = settings({ signing_in: true }, { latched: { reason: 'expired', since_ms: 1, retry_after_ms: 2 } })
  expect(accountText(waiting, null)).toMatch(/^Signing in: /)
  expect(accountText(settings({ signin_error: 'AADSTS65001: consent required' }), null)).toBe('Sign-in failed: AADSTS65001: consent required')
  expect(accountText(settings({}, { signed_in: true, account: 'sky@contoso.com' }), null)).toBe('Signed in as sky@contoso.com with direct sign-in.')
})

test('browser: the desktop window’s block reason (fix plan F7) and its user are shown; off the desktop app it points there', () => {
  const s = settings({ backend: 'browser' }, { kind: 'browser' })
  expect(accountText(s, desktop({ error: 'sign-in was redirected to tradeweb.okta.com' }))).toBe('Sign-in failed: sign-in was redirected to tradeweb.okta.com. Press Sign in to try again.')
  expect(signedIn(s, desktop({ error: 'x', user: 'sky@contoso.com' }))).toBe(false)
  expect(accountText(s, desktop({ user: 'sky@contoso.com' }))).toBe('Signed in as sky@contoso.com.')
  expect(accountText(s, null, false)).toMatch(/from the theuth desktop app/)
})

test('a stopped plugin says so', () => {
  expect(accountText(settings({ running: false, account: null }), null)).toMatch(/off on this machine/)
})
