// T-83 visual check, dev only: `bunx vite` then open `/src/dev/mail-fixture.html` (`?theme=dark`; `?tested` presses
// "Add & test" once mounted; `?fail` makes the test answer a sign-in error). Settings › Mail against an in-memory engine:
// two saved accounts (one watching for routines, one not) and the add form filled in for Proton Mail Bridge.
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { type MailAccount, newForm } from '@/components/mail/form'
import { MAIL_ACCOUNTS_KEY, MailAccountEditor, MailSettings } from '@/components/mail/MailSettings'
import { TooltipProvider } from '@/components/ui/tooltip'
import type { Api } from '@/rpc/bindings/client'
import type { RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'

const query = new URLSearchParams(location.search)
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

let accounts: MailAccount[] = [
  {
    name: 'personal',
    address: 'ada@fastmail.com',
    display_name: 'Ada Lovelace',
    kind: 'jmap',
    jmap: { session_url: 'https://api.fastmail.com/jmap/session', accept_invalid_certs: false },
    password: 'mail_personal',
    auth: 'bearer',
  },
  {
    name: 'work',
    address: 'ada@example.com',
    kind: 'imap',
    imap: { host: 'imap.gmail.com', port: 993, tls: 'tls', accept_invalid_certs: false },
    smtp: { host: 'smtp.gmail.com', port: 465, tls: 'tls', accept_invalid_certs: false },
    password: 'mail_work',
    auth: 'basic',
    watch: { enabled: false, mailboxes: ['INBOX'], interval_secs: 300 },
  },
]

const answers: Record<string, (...args: never[]) => Promise<unknown>> = {
  mail_account_list: async () => structuredClone(accounts),
  mail_account_put: async (a: MailAccount) => {
    accounts = [...accounts.filter((x) => x.name !== a.name), a]
    return null
  },
  mail_account_delete: async (name: string) => {
    accounts = accounts.filter((x) => x.name !== name)
    return true
  },
  mail_account_test: async () => {
    await new Promise((r) => setTimeout(r, 400))
    return query.has('fail')
      ? { ok: false, kind: 'imap', server: '127.0.0.1:1143', mailboxes: 0, error: 'sign-in failed (AUTHENTICATIONFAILED): use the password Proton Mail Bridge shows, not your Proton password' }
      : { ok: true, kind: 'imap', server: '127.0.0.1:1143', mailboxes: 14 }
  },
  mail_cert_fingerprint: async () => ({
    server: '127.0.0.1:1143',
    sha256: 'AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99',
  }),
  set_secret: async (name: string) => ({ name, current: 1 }),
}
const api = new Proxy({} as Api, {
  get: (_t, name: string) =>
    answers[name] ??
    (async () => {
      throw new Error(`fixture: ${name} not answered`)
    }),
})
active().connection.setState({ api, client: {} as RpcClient, info: null })

const filled = { ...newForm('proton', accounts.map((a) => a.name)), address: 'ada@proton.me', displayName: 'Ada', password: 'bridge-generated-pw' }

function Fixture() {
  useEffect(() => {
    if (!query.has('tested')) return
    const t = setTimeout(() => [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Add & test')?.click(), 300)
    return () => clearTimeout(t)
  }, [])
  return (
    <TooltipProvider>
      <div className="h-dvh overflow-y-auto">
        <div className="@container mx-auto flex max-w-[860px] flex-col px-4 py-8">
          <MailSettings />
          <section aria-label="New mail account" className="mb-8 rounded-xl border border-border-subtle bg-layer-1 p-4 @lg:p-5">
            <MailAccountEditor
              initial={filled}
              taken={accounts.map((a) => a.name)}
              sheet={false}
              onClose={() => undefined}
              onSaved={() => void active().qc.invalidateQueries({ queryKey: MAIL_ACCOUNTS_KEY })}
            />
          </section>
        </div>
      </div>
    </TooltipProvider>
  )
}

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <Fixture />
    </QueryClientProvider>
  </StrictMode>,
)
