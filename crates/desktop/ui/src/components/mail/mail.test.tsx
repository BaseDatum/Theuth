import '@/components/settings/test-dom'
import { act, createElement } from 'react'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { click, render, type Rendered, type as typeInto } from '@/components/profiles/test-kit'
import type * as Rpc from '@/lib/rpc'
import { flush } from '@/components/settings/link-test-kit'
import { type MailAccount, applyPreset, formFor, newForm, switchPreset, toAccount, toggledWatch, validate, withTls } from './form'
import { MailSettings } from './MailSettings'

const notify = vi.hoisted(() => Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn(), warning: vi.fn() }))
const api = vi.hoisted(() => ({
  mail_account_list: vi.fn(),
  mail_account_put: vi.fn(),
  mail_account_delete: vi.fn(),
  mail_account_test: vi.fn(),
  mail_cert_fingerprint: vi.fn(),
  set_secret: vi.fn(),
}))
vi.mock('@/lib/notify', () => ({ notify }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const fastmail = (): MailAccount => ({
  name: 'personal',
  address: 'me@fastmail.com',
  kind: 'jmap',
  jmap: { session_url: 'https://api.fastmail.com/jmap/session', accept_invalid_certs: false },
  password: 'mail_personal',
  auth: 'bearer',
})
const proton = (): MailAccount => ({
  name: 'proton',
  address: 'me@proton.me',
  kind: 'imap',
  imap: { host: '127.0.0.1', port: 1143, tls: 'starttls', accept_invalid_certs: true },
  smtp: { host: '127.0.0.1', port: 1025, tls: 'starttls', accept_invalid_certs: true },
  password: 'proton_bridge',
  auth: 'basic',
  watch: { enabled: true, mailboxes: ['INBOX', 'Work'], interval_secs: 120 },
})

describe('form model', () => {
  test('presets fill the protocol fields and keep what the user typed', () => {
    const gmail = newForm('gmail', [])
    expect(gmail).toMatchObject({ kind: 'imap', name: 'gmail', secretName: 'mail_gmail', auth: 'basic' })
    expect(gmail.imap).toEqual({ host: 'imap.gmail.com', port: '993', tls: 'tls', insecure: false })
    expect(gmail.smtp).toEqual({ host: 'smtp.gmail.com', port: '465', tls: 'tls', insecure: false })

    const typed = { ...gmail, address: 'me@proton.me', password: 'bridge-pw' }
    const bridge = applyPreset(typed, 'proton')
    expect(bridge).toMatchObject({ preset: 'proton', kind: 'imap', address: 'me@proton.me', password: 'bridge-pw' })
    expect(bridge.imap).toEqual({ host: '127.0.0.1', port: '1143', tls: 'starttls', insecure: true })
    expect(bridge.smtp).toEqual({ host: '127.0.0.1', port: '1025', tls: 'starttls', insecure: true })

    const fm = applyPreset(bridge, 'fastmail')
    expect(fm).toMatchObject({ kind: 'jmap', sessionUrl: 'https://api.fastmail.com/jmap/session', auth: 'bearer' })
    expect(newForm('icloud', []).smtp).toEqual({ host: 'smtp.mail.me.com', port: '587', tls: 'starttls', insecure: false })
    expect(newForm('outlook', []).imap.host).toBe('outlook.office365.com')
    expect(newForm('gmail', ['gmail', 'gmail-2']).name).toBe('gmail-3')
    // The picker moves a new account's untouched default name (and secret name) along, never a typed one.
    expect(switchPreset(newForm('fastmail', []), 'icloud', [])).toMatchObject({ name: 'icloud', secretName: 'mail_icloud' })
    expect(switchPreset({ ...newForm('fastmail', []), name: 'me' }, 'icloud', [])).toMatchObject({ name: 'me' })
    expect(switchPreset(formFor(proton()), 'gmail', [])).toMatchObject({ name: 'proton', secretName: 'proton_bridge' })
  })

  test('changing the TLS mode moves a default port along, never a custom one', () => {
    const s = { host: 'mail.example.com', port: '993', tls: 'tls' as const, insecure: false }
    expect(withTls('imap', s, 'starttls').port).toBe('143')
    expect(withTls('smtp', { ...s, port: '465' }, 'starttls').port).toBe('587')
    expect(withTls('imap', { ...s, port: '1993' }, 'starttls').port).toBe('1993')
  })

  test('validation mirrors AccountConfig::validate', () => {
    const f = { ...newForm('imap', []), address: 'me@example.com', password: 'pw', imap: { host: 'mail.example.com', port: '993', tls: 'tls' as const, insecure: false }, smtp: { host: 'mail.example.com', port: '465', tls: 'tls' as const, insecure: false } }
    expect(validate(f, [])).toEqual({})
    expect(validate({ ...f, address: 'nope' }, []).address).toBeTruthy()
    expect(validate({ ...f, name: 'has space' }, []).name).toBeTruthy()
    expect(validate(f, [f.name]).name).toMatch(/exists/)
    expect(validate({ ...f, password: '' }, []).password).toBe('Required')
    expect(validate({ ...f, imap: { ...f.imap, port: '70000' } }, []).imapPort).toBeTruthy()
    expect(validate({ ...f, smtp: { ...f.smtp, host: '' } }, []).smtpHost).toBeTruthy()
    expect(validate({ ...f, imap: { ...f.imap, tls: 'none' } }, []).imapTls).toMatch(/localhost/)
    expect(validate({ ...f, smtp: { ...f.smtp, insecure: true } }, []).smtpTls).toMatch(/localhost/)
    // Loopback (Proton Bridge) may skip certificate checks.
    expect(validate({ ...applyPreset(f, 'proton') }, [])).toEqual({})

    const jmap = { ...newForm('jmap', []), address: 'me@example.com', password: 'pw' }
    expect(validate(jmap, [])).toEqual({})
    expect(validate({ ...jmap, sessionUrl: 'http://mail.example.com' }, []).sessionUrl).toMatch(/https/)
    expect(validate({ ...jmap, sessionUrl: 'http://127.0.0.1:8080', jmapInsecure: true }, [])).toEqual({})
    expect(validate({ ...jmap, sessionUrl: 'https://mail.example.com', jmapInsecure: true }, []).sessionUrl).toMatch(/localhost/)

    // Editing keeps the stored secret: no password needed, and its own name is not "taken".
    const edit = formFor(proton())
    expect(validate(edit, ['personal'])).toEqual({})
    expect(validate({ ...edit, secretName: 'other_secret' }, []).password).toBe('Required')
  })

  test('the payload carries the secret NAME, never the password', () => {
    const f = { ...newForm('proton', []), address: 'me@proton.me', password: 'hunter2-bridge' }
    const out = toAccount(f)
    expect(out).toEqual({
      name: 'proton',
      address: 'me@proton.me',
      kind: 'imap',
      password: 'mail_proton',
      auth: 'basic',
      imap: { host: '127.0.0.1', port: 1143, tls: 'starttls', accept_invalid_certs: true },
      smtp: { host: '127.0.0.1', port: 1025, tls: 'starttls', accept_invalid_certs: true },
    })
    expect(JSON.stringify(out)).not.toContain('hunter2')
    // Fastmail: JMAP with the session URL, no IMAP/SMTP blocks.
    const fm = toAccount({ ...newForm('fastmail', []), address: 'me@fastmail.com', password: 'tok' })
    expect(fm).toMatchObject({ kind: 'jmap', auth: 'bearer', jmap: { session_url: 'https://api.fastmail.com/jmap/session' } })
    expect(fm.imap).toBeUndefined()
  })

  test('watch: omitted while on by default, sent to turn off, round-trips what the list returned', () => {
    expect(toAccount({ ...newForm('gmail', []), address: 'a@b.co' }).watch).toBeUndefined()
    expect(toAccount({ ...newForm('gmail', []), address: 'a@b.co', watch: false }).watch).toEqual({ enabled: false, mailboxes: ['INBOX'], interval_secs: 300 })
    expect(toggledWatch(proton(), false).watch).toEqual({ enabled: false, mailboxes: ['INBOX', 'Work'], interval_secs: 120 })
    expect(toggledWatch(fastmail(), true)).toEqual(fastmail())
    // An edit round-trips everything it did not touch.
    expect(toAccount(formFor(proton()))).toEqual(proton())
    expect(toAccount(formFor(fastmail()))).toEqual(fastmail())
  })

  test('tls.pin_sha256 validates hex and base64 forms and round-trips through formFor/toAccount', () => {
    const colonHex = 'AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99'
    const base64Pin = 'sha256/47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='
    const base = { ...newForm('proton', []), address: 'me@proton.me', password: 'bridge-pw' }

    expect(validate({ ...base, tlsPinSha256: colonHex }, [])).toEqual({})
    expect(validate({ ...base, tlsPinSha256: base64Pin }, [])).toEqual({})
    expect(validate({ ...base, tlsPinSha256: 'not-a-pin' }, [])).toHaveProperty('tlsPinSha256')

    const pinnedAccount = toAccount({ ...base, tlsPinSha256: `  ${colonHex}  ` })
    expect(pinnedAccount.tls).toEqual({ pin_sha256: colonHex })

    const unpinnedAccount = toAccount({ ...base, tlsPinSha256: '   ' })
    expect(unpinnedAccount.tls).toBeUndefined()

    const existingPinned: MailAccount = { ...proton(), tls: { pin_sha256: colonHex } }
    expect(formFor(existingPinned)).toMatchObject({ tlsPinSha256: colonHex })
    expect(toAccount(formFor(existingPinned))).toEqual(existingPinned)
  })
})

describe('Settings › Mail', () => {
  let accounts: MailAccount[]
  let mounted: Rendered | undefined
  const doc = () => document.body
  const button = (text: string, root: ParentNode = doc()) => {
    const b = [...root.querySelectorAll('button')].find((x) => x.textContent?.trim() === text)
    if (!b) throw new Error(`no button "${text}"`)
    return b
  }
  const input = (label: string) => {
    const l = [...doc().querySelectorAll('label')].find((x) => x.textContent?.trim() === label)
    const el = l?.htmlFor ? doc().querySelector<HTMLInputElement>(`[id="${l.htmlFor}"]`) : null
    if (!el) throw new Error(`no field "${label}"`)
    return el
  }

  beforeEach(() => {
    accounts = [fastmail(), proton()]
    api.mail_account_list.mockImplementation(async () => structuredClone(accounts))
    api.mail_account_put.mockImplementation(async (a: MailAccount) => {
      accounts = [...accounts.filter((x) => x.name !== a.name), a]
      return null
    })
    api.mail_account_delete.mockImplementation(async (name: string) => {
      accounts = accounts.filter((x) => x.name !== name)
      return true
    })
    api.set_secret.mockResolvedValue({ name: 'mail_proton', current: 1 })
    api.mail_account_test.mockResolvedValue({ ok: true, kind: 'imap', server: '127.0.0.1:1143', mailboxes: 12 })
    api.mail_cert_fingerprint.mockResolvedValue({
      server: '127.0.0.1:1143',
      sha256: 'AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99',
    })
  })
  afterEach(async () => {
    await mounted?.unmount()
    mounted = undefined
    vi.clearAllMocks()
  })

  async function open() {
    mounted = await render(createElement(MailSettings))
    await flush()
    return mounted.host
  }

  test('lists the accounts, the first as default, with their provider', async () => {
    const host = await open()
    const rows = [...host.querySelectorAll('[data-mail-account]')]
    expect(rows.map((r) => r.getAttribute('data-mail-account'))).toEqual(['personal', 'proton'])
    expect(rows[0]!.textContent).toContain('default')
    expect(rows[0]!.textContent).toContain('Fastmail')
    expect(rows[1]!.textContent).toContain('Proton Mail Bridge')
  })

  test('add: preset fill, password to the vault, the account with the secret name only, then a test', async () => {
    accounts = [fastmail()]
    const host = await open()
    await click(button('Add account', host))
    await click(host.querySelector('[data-preset="proton"]')!)
    expect(input('IMAP host').value).toBe('127.0.0.1')
    expect(input('IMAP port').value).toBe('1143')
    expect(input('SMTP port').value).toBe('1025')

    // Nothing is sent while the form is invalid; the errors show inline.
    await click(button('Add & test'))
    expect(api.mail_account_put).not.toHaveBeenCalled()
    expect(host.textContent).toContain('An email address like me@example.com')

    await typeInto(input('Email address'), 'me@proton.me')
    await typeInto(input('Bridge password'), 's3cret-bridge')
    await click(button('Add & test'))
    await flush()

    expect(api.set_secret).toHaveBeenCalledWith('mail_proton', 's3cret-bridge', expect.stringContaining('me@proton.me'))
    expect(api.mail_account_put).toHaveBeenCalledTimes(1)
    const sent = api.mail_account_put.mock.calls[0]![0]
    expect(sent.password).toBe('mail_proton')
    expect(JSON.stringify(sent)).not.toContain('s3cret')
    expect(api.set_secret.mock.invocationCallOrder[0]).toBeLessThan(api.mail_account_put.mock.invocationCallOrder[0]!)
    expect(api.mail_account_test).toHaveBeenCalledWith('proton')
    expect(host.querySelector('[data-mail-test="ok"]')?.textContent).toContain('Connected to 127.0.0.1:1143 · 12 mailboxes')
    expect(host.querySelector('[data-mail-account="proton"]')).not.toBeNull()
  })

  test('a put the engine refuses shows its message inline and tests nothing', async () => {
    api.mail_account_put.mockRejectedValueOnce(new Error('mail account `x`: imap host is required'))
    const host = await open()
    await click(button('Add account', host))
    await click(host.querySelector('[data-preset="gmail"]')!)
    await typeInto(input('Email address'), 'me@gmail.com')
    await typeInto(input('App password'), 'abcd efgh')
    await click(button('Add & test'))
    await flush()
    expect(host.querySelector('[data-mail-save-error]')?.textContent).toContain('imap host is required')
    expect(api.mail_account_test).not.toHaveBeenCalled()
  })

  test('test result states: testing, ok, the server’s error, an RPC failure', async () => {
    const pending = Promise.withResolvers<unknown>()
    api.mail_account_test.mockImplementationOnce(() => pending.promise)
    const host = await open()
    const row = () => host.querySelector('[data-mail-account="personal"]')!
    await click(button('Test', row()))
    expect(row().querySelector('[data-mail-test="testing"]')).not.toBeNull()
    expect(button('Test', row()).disabled).toBe(true)
    await act(async () => pending.resolve({ ok: true, kind: 'jmap', server: 'api.fastmail.com', mailboxes: 1 }))
    expect(row().querySelector('[data-mail-test="ok"]')?.textContent).toContain('api.fastmail.com · 1 mailbox')

    api.mail_account_test.mockResolvedValueOnce({ ok: false, kind: 'jmap', server: 'api.fastmail.com', mailboxes: 0, error: 'sign-in failed: check the API token' })
    await click(button('Test', row()))
    await flush()
    expect(row().querySelector('[data-mail-test="failed"]')?.textContent).toContain('sign-in failed: check the API token')

    api.mail_account_test.mockRejectedValueOnce(new Error('mail is not running in this engine'))
    await click(button('Test', row()))
    await flush()
    expect(row().querySelector('[role="alert"]')?.textContent).toContain('mail is not running')
  })

  test('edit: an unchanged password keeps the vault secret; only the account is put', async () => {
    const host = await open()
    await click(host.querySelector('[aria-label="Edit proton"]')!)
    expect(input('Account name').readOnly).toBe(true)
    expect(button('Test connection').disabled).toBe(false)
    await typeInto(input('Display name'), 'Me')
    expect(button('Test connection').disabled).toBe(true)
    await click(button('Save & test'))
    await flush()
    expect(api.set_secret).not.toHaveBeenCalled()
    expect(api.mail_account_put).toHaveBeenCalledWith({ ...proton(), display_name: 'Me' })
    expect(api.mail_account_test).toHaveBeenCalledWith('proton')
  })

  test('the watch toggle puts the account back with watch flipped, keeping its mailboxes, and explains routines (no Inbox alerts)', async () => {
    const host = await open()
    expect(host.textContent).toContain('lets routines react to incoming mail (no Inbox alerts)')
    expect(host.textContent).not.toContain('alerts you on new mail')
    await click(host.querySelector('[aria-label="Watch proton for new mail"]')!)
    await flush()
    expect(api.mail_account_put).toHaveBeenCalledWith({ ...proton(), watch: { enabled: false, mailboxes: ['INBOX', 'Work'], interval_secs: 120 } })
    expect(host.querySelector('[aria-label="Watch proton for new mail"]')?.getAttribute('aria-checked')).toBe('false')

    await click(host.querySelector('[aria-label="Edit proton"]')!)
    expect(host.textContent).toContain('Lets routines react to incoming mail (no Inbox alerts)')
    expect(host.textContent).not.toContain('Alerts you when mail arrives in the inbox')
  })

  test('delete asks first; Cancel keeps the account', async () => {
    const host = await open()
    await click(host.querySelector('[aria-label="Delete personal"]')!)
    const dialog = document.querySelector('[role="alertdialog"]')!
    expect(dialog.textContent).toContain('mail_personal')
    await click(button('Cancel', dialog))
    expect(api.mail_account_delete).not.toHaveBeenCalled()
    await click(host.querySelector('[aria-label="Delete personal"]')!)
    await click(button('Remove account', document.querySelector('[role="alertdialog"]')!))
    await flush()
    expect(api.mail_account_delete).toHaveBeenCalledWith('personal')
    expect(host.querySelector('[data-mail-account="personal"]')).toBeNull()
  })

  test('on a phone the editor is a full-screen sheet on the safe-chrome primitive; Back closes it', async () => {
    const matchMedia = window.matchMedia
    window.matchMedia = ((q: string) => ({ matches: q.includes('max-width'), addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} })) as unknown as typeof window.matchMedia
    try {
      const host = await open()
      await click(button('Add account', host))
      const sheet = document.querySelector('[data-mobile-screen][role="dialog"]')!
      expect(sheet).not.toBeNull()
      expect(sheet.querySelector('[data-safe-chrome]')).not.toBeNull()
      await click(sheet.querySelector('[aria-label="Back to mail accounts"]')!)
      expect(document.querySelector('[data-mobile-screen]')).toBeNull()
    } finally {
      window.matchMedia = matchMedia
    }
  })

  test('Proton preset shows certificate pin input and fingerprint fetch helper with confirmation', async () => {
    const fp = 'AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99'
    accounts = [fastmail()]
    const host = await open()
    await click(button('Add account', host))
    await click(host.querySelector('[data-preset="proton"]')!)

    const pinInput = input('Certificate SHA-256 pin')
    expect(pinInput.value).toBe('')

    // Fetch fingerprint shows the server's presented cert for confirmation without writing yet.
    await click(button('Fetch fingerprint', host))
    await flush()
    expect(api.mail_cert_fingerprint).toHaveBeenCalledWith('127.0.0.1', 1143, 'starttls', 'imap')
    expect(host.textContent).toContain(fp)
    expect(pinInput.value).toBe('')

    // Confirming fills the pin input and clears accept_invalid_certs.
    await click(button('Use fingerprint', host))
    expect(pinInput.value).toBe(fp)

    await typeInto(input('Email address'), 'me@proton.me')
    await typeInto(input('Bridge password'), 's3cret-bridge')
    await click(button('Add & test'))
    await flush()

    expect(api.mail_account_put).toHaveBeenCalledTimes(1)
    const sent = api.mail_account_put.mock.calls[0]![0]
    expect(sent.tls).toEqual({ pin_sha256: fp })
    expect(sent.imap.accept_invalid_certs).toBe(false)
    expect(sent.smtp.accept_invalid_certs).toBe(false)

    // Probe errors (e.g. Bridge not running) surface inline.
    api.mail_cert_fingerprint.mockRejectedValueOnce(new Error('IMAP server at 127.0.0.1:1143 is not reachable'))
    await click(button('Fetch fingerprint', host))
    await flush()
    expect(host.querySelector('[data-mail-cert-error]')?.textContent).toContain('not reachable')
  })
})
