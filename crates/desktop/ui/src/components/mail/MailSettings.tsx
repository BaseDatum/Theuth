import { useQuery, useQueryClient } from '@tanstack/react-query'
import { CheckCircle2, ChevronLeft, Loader2, Mail, Pencil, Plus, Trash2, XCircle } from 'lucide-react'
import { type ReactNode, useEffect, useId, useMemo, useRef, useState } from 'react'
import { Chip, Empty, Section, errorText } from '@/components/settings/shared'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { PasswordInput } from '@/components/ui/password-input'
import { MobileScreen } from '@/components/ui/safe-chrome'
import { Switch } from '@/components/ui/switch'
import { useIsMobile } from '@/hooks/use-mobile'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { AccountHealth, CertFingerprint } from '@/rpc/bindings/method.mail.output'
import {
  type FormErrors,
  type MailAccount,
  type MailForm,
  PRESETS,
  type ServerForm,
  type TlsMode,
  formFor,
  isLoopback,
  newForm,
  presetFor,
  presetOf,
  secretNameFor,
  switchPreset,
  toAccount,
  toggledWatch,
  validate,
  withTls,
} from './form'

export const MAIL_ACCOUNTS_KEY = ['mail', 'accounts'] as const

/** A connection test's state: what `mail_account_test` answered, or the RPC error. */
export type TestState = { state: 'idle' } | { state: 'testing' } | { state: 'ok'; health: AccountHealth } | { state: 'failed'; error: string }

/** `mail_account_test` → a `TestState`; never throws. */
export async function runTest(test: (name: string) => Promise<AccountHealth>, name: string): Promise<TestState> {
  try {
    const health = await test(name)
    return health.ok ? { state: 'ok', health } : { state: 'failed', error: health.error ?? `Could not connect to ${health.server}` }
  } catch (e) {
    return { state: 'failed', error: errorText(e) }
  }
}

/** The inline result of a connection test. */
export function TestResult({ test }: { test: TestState }) {
  if (test.state === 'idle') return null
  if (test.state === 'testing')
    return (
      <p role="status" data-mail-test="testing" className="flex items-center gap-1.5 text-[13px] text-fg-secondary">
        <Loader2 className="size-3.5 animate-spin" aria-hidden />
        Connecting…
      </p>
    )
  if (test.state === 'ok') {
    const { health } = test
    return (
      <p role="status" data-mail-test="ok" className="flex min-w-0 items-start gap-1.5 text-[13px] text-success">
        <CheckCircle2 className="mt-0.5 size-3.5 shrink-0" aria-hidden />
        <span className="min-w-0 break-words">
          Connected to {health.server} · {health.mailboxes} {health.mailboxes === 1 ? 'mailbox' : 'mailboxes'}
        </span>
      </p>
    )
  }
  return (
    <p role="alert" data-mail-test="failed" className="flex min-w-0 items-start gap-1.5 rounded-md bg-danger/10 px-2.5 py-1.5 text-[13px] text-danger">
      <XCircle className="mt-0.5 size-3.5 shrink-0" aria-hidden />
      <span className="min-w-0 break-words">{test.error}</span>
    </p>
  )
}

/** Settings › Channels › Mail (T-83): the user's mail accounts for agents — add, edit, test, watch, delete. */
export function MailSettings() {
  const api = useApi()
  const qc = useQueryClient()
  const mobile = useIsMobile()
  const list = useQuery({ queryKey: MAIL_ACCOUNTS_KEY, queryFn: () => api.mail_account_list() as Promise<MailAccount[]> })
  const accounts = useMemo(() => list.data ?? [], [list.data])
  const names = useMemo(() => accounts.map((a) => a.name), [accounts])
  const [editing, setEditing] = useState<{ form: MailForm; seq: number } | null>(null)
  const seq = useRef(0)
  const [tests, setTests] = useState<Record<string, TestState>>({})
  const [deleting, setDeleting] = useState<MailAccount | null>(null)
  const [busy, setBusy] = useState<string | null>(null)

  const refresh = () => qc.invalidateQueries({ queryKey: MAIL_ACCOUNTS_KEY })
  const open = (form: MailForm) => setEditing({ form, seq: ++seq.current })

  async function test(name: string) {
    setTests((t) => ({ ...t, [name]: { state: 'testing' } }))
    const result = await runTest((n) => api.mail_account_test(n), name)
    setTests((t) => ({ ...t, [name]: result }))
  }

  async function setWatch(a: MailAccount, on: boolean) {
    setBusy(a.name)
    try {
      await api.mail_account_put(toggledWatch(a, on))
      await refresh()
    } catch (e) {
      toast.error(errorText(e))
    } finally {
      setBusy(null)
    }
  }

  async function remove(a: MailAccount) {
    try {
      await api.mail_account_delete(a.name)
      toast.message(`Removed ${a.name}`)
      setTests(({ [a.name]: _gone, ...rest }) => rest)
      if (editing?.form.original?.name === a.name) setEditing(null)
      await refresh()
    } catch (e) {
      toast.error(errorText(e))
    } finally {
      setDeleting(null)
    }
  }

  const editor = editing && (
    <MailAccountEditor
      key={editing.seq}
      initial={editing.form}
      taken={names}
      sheet={mobile}
      onClose={() => setEditing(null)}
      onSaved={() => void refresh()}
      onDelete={(a) => setDeleting(a)}
    />
  )

  return (
    <div className="@container flex min-w-0 flex-col">
      <Section
        title="Mail"
        actions={
          <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" onClick={() => open(newForm('fastmail', names))} disabled={!list.isSuccess}>
            <Plus />
            Add account
          </Button>
        }
      >
        <p className="mb-2 max-w-prose text-[13px] text-fg-secondary">
          Your own mailboxes, for agents to read, search, draft and send from (sending asks you first). Passwords and tokens live in this machine’s vault; the
          account only names the secret. Watching an account lets routines react to incoming mail (no Inbox alerts).
        </p>
        {list.isPending ? (
          <p role="status" className="py-4 text-sm text-fg-tertiary">
            Loading accounts…
          </p>
        ) : list.isError ? (
          <div role="alert" className="flex flex-col items-start gap-3 py-4 text-sm">
            <p className="text-danger">Could not load mail accounts: {errorText(list.error)}</p>
            <Button variant="outline" size="sm" onClick={() => void list.refetch()}>
              Try again
            </Button>
          </div>
        ) : accounts.length === 0 ? (
          <Empty>No mail accounts yet. Add one to let agents work with your mail.</Empty>
        ) : (
          <ul aria-label="Mail accounts" className="flex flex-col">
            {accounts.map((a, i) => (
              <li key={a.name} data-mail-account={a.name} className="flex flex-col gap-2 border-b border-border-subtle py-4 last:border-0">
                <div className="flex min-w-0 flex-wrap items-center gap-x-4 gap-y-3">
                  <div className="flex min-w-0 flex-1 items-center gap-3">
                    <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-layer-3 text-fg-secondary">
                      <Mail className="size-4" aria-hidden />
                    </span>
                    <div className="min-w-0">
                      <div className="flex min-w-0 items-center gap-2">
                        <span className="truncate font-mono text-sm">{a.name}</span>
                        {i === 0 && <Chip tone="plain">default</Chip>}
                      </div>
                      <div className="truncate text-[13px] text-fg-secondary">
                        {a.address} · {presetOf(presetFor(a)).label}
                      </div>
                    </div>
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    <label className="flex items-center gap-2 text-[13px] text-fg-secondary">
                      <Switch
                        aria-label={`Watch ${a.name} for new mail`}
                        checked={a.watch?.enabled ?? true}
                        disabled={busy === a.name}
                        onCheckedChange={(on) => void setWatch(a, on)}
                      />
                      Watch
                    </label>
                    <Button variant="outline" size="sm" className="pointer-coarse:min-h-11" disabled={tests[a.name]?.state === 'testing'} onClick={() => void test(a.name)}>
                      Test
                    </Button>
                    <Button variant="ghost" size="icon-sm" aria-label={`Edit ${a.name}`} onClick={() => open(formFor(a))}>
                      <Pencil />
                    </Button>
                    <Button variant="ghost" size="icon-sm" aria-label={`Delete ${a.name}`} className="text-fg-secondary hover:text-danger" onClick={() => setDeleting(a)}>
                      <Trash2 />
                    </Button>
                  </div>
                </div>
                <TestResult test={tests[a.name] ?? { state: 'idle' }} />
              </li>
            ))}
          </ul>
        )}
      </Section>
      {editing && !mobile && (
        <section aria-label={editing.form.original ? `Edit ${editing.form.original.name}` : 'New mail account'} className="mb-8 rounded-xl border border-border-subtle bg-layer-1 p-4 @lg:p-5">
          {editor}
        </section>
      )}
      {editing && mobile && (
        <MobileScreen
          role="dialog"
          aria-modal="true"
          aria-label={editing.form.original ? `Edit ${editing.form.original.name}` : 'New mail account'}
          onKeyDown={(e) => e.key === 'Escape' && !(e.target as Element).closest('[role="alertdialog"]') && setEditing(null)}
        >
          {editor}
        </MobileScreen>
      )}
      <AlertDialog open={deleting !== null} onOpenChange={(o) => !o && setDeleting(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Remove “{deleting?.name}”?</AlertDialogTitle>
            <AlertDialogDescription>
              Agents can no longer use {deleting?.address}. Nothing on the mail server changes, and the vault secret <code className="font-mono">{deleting?.password}</code>{' '}
              stays (delete it under Security › Vault).
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => deleting && void remove(deleting)}>Remove account</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  )
}

function Field({ label, error, hint, children, id, className }: { label: string; error?: string; hint?: ReactNode; children: ReactNode; id: string; className?: string }) {
  return (
    <div className={cn('flex min-w-0 flex-col gap-1.5', className)}>
      <label htmlFor={id} className="text-[13px] font-medium">
        {label}
      </label>
      {children}
      {error ? (
        <p id={`${id}-error`} className="text-xs text-danger">
          {error}
        </p>
      ) : (
        hint && <p className="text-xs text-fg-tertiary">{hint}</p>
      )}
    </div>
  )
}

const TLS_LABEL: Record<TlsMode, string> = { tls: 'SSL/TLS', starttls: 'STARTTLS', none: 'None (localhost only)' }
const selectClass = 'h-9 w-full min-w-0 rounded-md border border-input bg-transparent px-2 text-sm pointer-coarse:min-h-11 dark:bg-input/30'

function ServerFields({
  which,
  value,
  onChange,
  errors,
}: {
  which: 'imap' | 'smtp'
  value: ServerForm
  onChange: (s: ServerForm) => void
  errors: FormErrors
}) {
  const id = useId()
  const label = which === 'imap' ? 'IMAP (incoming)' : 'SMTP (outgoing)'
  const loopback = isLoopback(value.host)
  return (
    <fieldset className="flex min-w-0 flex-col gap-3">
      <legend className="mb-2 text-[13px] font-semibold text-fg-secondary">{label}</legend>
      <div className="grid min-w-0 grid-cols-[minmax(0,1fr)_6rem] gap-3 @lg:grid-cols-[minmax(0,1fr)_6rem_10rem]">
        <Field id={`${id}-host`} label={`${which.toUpperCase()} host`} error={errors[`${which}Host`]} className="col-span-2 @lg:col-span-1">
          <Input
            id={`${id}-host`}
            value={value.host}
            onChange={(e) => onChange({ ...value, host: e.target.value })}
            placeholder={which === 'imap' ? 'imap.example.com' : 'smtp.example.com'}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={!!errors[`${which}Host`] || undefined}
          />
        </Field>
        <Field id={`${id}-port`} label={`${which.toUpperCase()} port`} error={errors[`${which}Port`]}>
          <Input
            id={`${id}-port`}
            value={value.port}
            inputMode="numeric"
            onChange={(e) => onChange({ ...value, port: e.target.value })}
            aria-invalid={!!errors[`${which}Port`] || undefined}
          />
        </Field>
        <Field id={`${id}-tls`} label={`${which.toUpperCase()} security`} error={errors[`${which}Tls`]}>
          <select id={`${id}-tls`} className={selectClass} value={value.tls} onChange={(e) => onChange(withTls(which, value, e.target.value as TlsMode))}>
            {(['tls', 'starttls', 'none'] as const).map((t) => (
              <option key={t} value={t}>
                {TLS_LABEL[t]}
              </option>
            ))}
          </select>
        </Field>
      </div>
      {(loopback || value.insecure) && value.tls !== 'none' && (
        <label className="flex items-center gap-2 text-[13px] text-fg-secondary">
          <input type="checkbox" checked={value.insecure} onChange={(e) => onChange({ ...value, insecure: e.target.checked })} className="size-4 accent-primary" />
          Allow a self-signed certificate ({which.toUpperCase()})
        </label>
      )}
    </fieldset>
  )
}

/** The add / edit form of one account: a preset fills the servers; Save stores the password, then the account, then tests it. */
export function MailAccountEditor({
  initial,
  taken,
  sheet,
  onClose,
  onSaved,
  onDelete,
}: {
  initial: MailForm
  /** The names of the accounts that exist. */
  taken: readonly string[]
  /** The phone's full-screen sheet: header and actions stay put, the fields scroll. */
  sheet: boolean
  onClose: () => void
  onSaved?: (name: string) => void
  onDelete?: (a: MailAccount) => void
}) {
  const api = useApi()
  const qc = useQueryClient()
  const id = useId()
  const [f, setF] = useState(initial)
  const [attempted, setAttempted] = useState(false)
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<string | null>(null)
  const [test, setTest] = useState<TestState>({ state: 'idle' })
  const [probe, setProbe] = useState<{ state: 'idle' } | { state: 'loading' } | { state: 'ok'; cert: CertFingerprint } | { state: 'error'; error: string }>({ state: 'idle' })
  const others = useMemo(() => taken.filter((n) => n !== f.original?.name), [taken, f.original])
  const errors = validate(f, others)
  const shown: FormErrors = attempted ? errors : {}
  const fresh = f.original === null
  const dirty = fresh || f.password !== '' || JSON.stringify(toAccount(f)) !== JSON.stringify(toAccount(formFor(f.original!)))
  const preset = presetOf(f.preset)

  useEffect(() => setSaveError(null), [f])

  const set = (patch: Partial<MailForm>) => setF((cur) => ({ ...cur, ...patch }))
  const setName = (name: string) =>
    setF((cur) => ({ ...cur, name, secretName: cur.original === null && cur.secretName === secretNameFor(cur.name) ? secretNameFor(name) : cur.secretName }))

  async function fetchFingerprint() {
    const host = f.imap.host.trim()
    const port = Number(f.imap.port)
    if (!host || !Number.isInteger(port) || port < 1 || port > 65535 || f.imap.tls === 'none') return
    setProbe({ state: 'loading' })
    try {
      const cert = await api.mail_cert_fingerprint(host, port, f.imap.tls, 'imap')
      setProbe({ state: 'ok', cert })
    } catch (e) {
      setProbe({ state: 'error', error: errorText(e) })
    }
  }

  async function save() {
    setAttempted(true)
    if (Object.keys(errors).length > 0) return
    setSaving(true)
    setSaveError(null)
    const account = toAccount(f)
    try {
      // The password goes to the vault; the account names the secret only (CONTRACT §5).
      if (f.password) await api.set_secret(account.password, f.password, `Mail account ${account.name} (${account.address})`)
      await api.mail_account_put(account)
    } catch (e) {
      setSaveError(errorText(e))
      setSaving(false)
      return
    }
    void qc.invalidateQueries({ queryKey: queryKeys.secrets })
    const saved: MailAccount = { ...(account as MailAccount), password: account.password }
    setF((cur) => ({ ...cur, original: saved, password: '' }))
    setSaving(false)
    onSaved?.(account.name)
    toast.success(fresh ? `Added ${account.name}` : `Saved ${account.name}`)
    setTest({ state: 'testing' })
    setTest(await runTest((n) => api.mail_account_test(n), account.name))
  }

  async function testOnly() {
    if (!f.original) return
    setTest({ state: 'testing' })
    setTest(await runTest((n) => api.mail_account_test(n), f.original.name))
  }

  const title = fresh ? 'New mail account' : f.original!.name
  const body = (
    <div className="flex min-w-0 flex-col gap-5">
      <div role="radiogroup" aria-label="Provider" className="flex flex-wrap gap-1.5">
        {PRESETS.map((p) => (
          <button
            key={p.id}
            type="button"
            role="radio"
            aria-checked={f.preset === p.id}
            data-preset={p.id}
            onClick={() => setF((cur) => switchPreset(cur, p.id, others))}
            className={cn(
              'rounded-md border px-2.5 py-1 text-[13px] transition-colors focus-visible:outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50 pointer-coarse:min-h-11',
              f.preset === p.id ? 'border-border-strong bg-layer-3 font-medium text-foreground' : 'border-border-subtle text-fg-secondary hover:bg-layer-2 hover:text-foreground',
            )}
          >
            {p.label}
          </button>
        ))}
      </div>
      <p className="-mt-2 text-xs text-fg-tertiary">{preset.hint}</p>

      <div className="grid min-w-0 grid-cols-1 gap-3 @lg:grid-cols-2">
        <Field id={`${id}-address`} label="Email address" error={shown.address}>
          <Input
            id={`${id}-address`}
            autoFocus={fresh && !sheet}
            type="email"
            value={f.address}
            onChange={(e) => set({ address: e.target.value })}
            placeholder="me@example.com"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={!!shown.address || undefined}
          />
        </Field>
        <Field id={`${id}-name`} label="Account name" error={shown.name} hint={fresh ? 'What agents call it (account: …)' : 'The account’s key; it cannot change'}>
          <Input
            id={`${id}-name`}
            value={f.name}
            readOnly={!fresh}
            onChange={(e) => setName(e.target.value)}
            className="font-mono"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={!!shown.name || undefined}
          />
        </Field>
        <Field id={`${id}-display`} label="Display name" hint="Optional; the From: name">
          <Input id={`${id}-display`} value={f.displayName} onChange={(e) => set({ displayName: e.target.value })} placeholder="Ada Lovelace" />
        </Field>
        <Field id={`${id}-user`} label="Username" hint="Optional; defaults to the email address">
          <Input
            id={`${id}-user`}
            value={f.username}
            onChange={(e) => set({ username: e.target.value })}
            placeholder={f.address.trim() || 'me@example.com'}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
          />
        </Field>
      </div>

      {f.kind === 'jmap' ? (
        <div className="flex min-w-0 flex-col gap-3">
          <Field
            id={`${id}-session`}
            label="JMAP session URL"
            error={shown.sessionUrl}
            hint={f.preset === 'fastmail' ? 'Fastmail’s; leave as is' : `Empty: https://${f.address.split('@')[1] || '<domain>'}/.well-known/jmap`}
          >
            <Input
              id={`${id}-session`}
              value={f.sessionUrl}
              onChange={(e) => set({ sessionUrl: e.target.value })}
              placeholder="https://mail.example.com"
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              aria-invalid={!!shown.sessionUrl || undefined}
            />
          </Field>
          {(f.jmapInsecure || isLoopback(hostOf(f.sessionUrl))) && (
            <label className="flex items-center gap-2 text-[13px] text-fg-secondary">
              <input type="checkbox" checked={f.jmapInsecure} onChange={(e) => set({ jmapInsecure: e.target.checked })} className="size-4 accent-primary" />
              Allow a self-signed certificate
            </label>
          )}
        </div>
      ) : (
        <div className="flex min-w-0 flex-col gap-5">
          <ServerFields which="imap" value={f.imap} onChange={(imap) => set({ imap })} errors={shown} />
          <ServerFields which="smtp" value={f.smtp} onChange={(smtp) => set({ smtp })} errors={shown} />
          {(f.preset === 'proton' || f.preset === 'imap' || f.tlsPinSha256.trim() !== '' || isLoopback(f.imap.host)) && (
            <div className="flex min-w-0 flex-col gap-2">
              <div className="flex min-w-0 flex-wrap items-end gap-2">
                <Field
                  id={`${id}-tls-pin`}
                  label="Certificate SHA-256 pin"
                  error={shown.tlsPinSha256}
                  hint="Optional. Leaf certificate DER SHA-256 (hex or base64); pins IMAP and SMTP to that exact certificate on any host."
                  className="min-w-0 flex-1"
                >
                  <Input
                    id={`${id}-tls-pin`}
                    value={f.tlsPinSha256}
                    onChange={(e) => set({ tlsPinSha256: e.target.value })}
                    placeholder="AA:BB:CC:... or sha256/..."
                    className="font-mono"
                    autoCapitalize="off"
                    autoCorrect="off"
                    spellCheck={false}
                    aria-invalid={!!shown.tlsPinSha256 || undefined}
                  />
                </Field>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="mb-5 shrink-0 pointer-coarse:min-h-11"
                  disabled={probe.state === 'loading' || !f.imap.host.trim() || f.imap.tls === 'none'}
                  onClick={() => void fetchFingerprint()}
                >
                  {probe.state === 'loading' && <Loader2 className="animate-spin" aria-hidden />}
                  Fetch fingerprint
                </Button>
              </div>
              {probe.state === 'ok' && (
                <div data-mail-cert-probe="" className="flex min-w-0 flex-col gap-2 rounded-md border border-border-subtle bg-layer-2 px-3 py-2 text-xs">
                  <p className="text-fg-secondary">
                    Certificate presented by <span className="font-mono">{probe.cert.server}</span> (confirm before pinning):
                  </p>
                  <code className="break-all font-mono text-[11px] text-foreground">{probe.cert.sha256}</code>
                  <div className="flex flex-wrap gap-2">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={() => {
                        set({
                          tlsPinSha256: probe.cert.sha256,
                          imap: { ...f.imap, insecure: false },
                          smtp: { ...f.smtp, insecure: false },
                        })
                        setProbe({ state: 'idle' })
                      }}
                    >
                      Use fingerprint
                    </Button>
                    <Button type="button" size="sm" variant="ghost" onClick={() => setProbe({ state: 'idle' })}>
                      Dismiss
                    </Button>
                  </div>
                </div>
              )}
              {probe.state === 'error' && (
                <p role="alert" data-mail-cert-error="" className="rounded-md bg-danger/10 px-2.5 py-1.5 text-xs break-words text-danger">
                  {probe.error}
                </p>
              )}
            </div>
          )}
        </div>
      )}

      <div className="grid min-w-0 grid-cols-1 gap-3 @lg:grid-cols-2">
        <Field
          id={`${id}-password`}
          label={f.auth === 'bearer' && preset.auth !== 'bearer' ? 'API token' : preset.secretLabel}
          error={shown.password}
          hint={fresh || f.secretName !== f.original?.password ? 'Stored in the vault, never in the config' : 'Stored in the vault · leave empty to keep it'}
        >
          <PasswordInput
            id={`${id}-password`}
            value={f.password}
            onChange={(e) => set({ password: e.target.value })}
            autoComplete="new-password"
            placeholder={fresh ? '' : '••••••••'}
            aria-invalid={!!shown.password || undefined}
          />
        </Field>
        <Field id={`${id}-auth`} label="Sign-in" hint={f.auth === 'bearer' ? 'The secret is a bearer/API token' : 'Username and password'}>
          <select id={`${id}-auth`} className={selectClass} value={f.auth} onChange={(e) => set({ auth: e.target.value as MailForm['auth'] })}>
            <option value="basic">Password</option>
            <option value="bearer">API token (bearer)</option>
          </select>
        </Field>
        <Field id={`${id}-secret`} label="Vault secret name" error={shown.secretName} hint="Reuse a secret you already stored by naming it">
          <Input
            id={`${id}-secret`}
            value={f.secretName}
            onChange={(e) => set({ secretName: e.target.value })}
            className="font-mono"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={!!shown.secretName || undefined}
          />
        </Field>
        <div className="flex items-center justify-between gap-4 self-end rounded-md border border-border-subtle px-3 py-2">
          <label htmlFor={`${id}-watch`} className="min-w-0 text-[13px]">
            <span className="font-medium">Watch for new mail</span>
            <span className="block text-xs text-fg-tertiary">Lets routines react to incoming mail (no Inbox alerts)</span>
          </label>
          <Switch id={`${id}-watch`} checked={f.watch} onCheckedChange={(watch) => set({ watch })} />
        </div>
      </div>
    </div>
  )

  const actions = (
    <div className="flex min-w-0 flex-col gap-3">
      {saveError && (
        <p role="alert" data-mail-save-error="" className="rounded-md bg-danger/10 px-2.5 py-1.5 text-[13px] break-words text-danger">
          {saveError}
        </p>
      )}
      <TestResult test={test} />
      <div className="flex flex-wrap items-center gap-2">
        <Button onClick={() => void save()} disabled={saving || !dirty} className="pointer-coarse:min-h-11">
          {saving && <Loader2 className="animate-spin" aria-hidden />}
          {fresh ? 'Add & test' : 'Save & test'}
        </Button>
        <Button variant="outline" onClick={() => void testOnly()} disabled={fresh || dirty || test.state === 'testing'} className="pointer-coarse:min-h-11">
          Test connection
        </Button>
        {!sheet && (
          <Button variant="ghost" onClick={onClose} className="pointer-coarse:min-h-11">
            {fresh || dirty ? 'Cancel' : 'Done'}
          </Button>
        )}
        {!fresh && onDelete && (
          <Button variant="outline" onClick={() => onDelete(f.original!)} className="ml-auto text-danger pointer-coarse:min-h-11">
            Remove
          </Button>
        )}
      </div>
    </div>
  )

  return (
    <div className={cn('flex min-w-0 flex-col', sheet && 'min-h-0 flex-1')}>
      <header className={cn('flex min-w-0 flex-col', sheet ? 'border-b border-border-subtle px-2 pt-1 pb-3' : 'mb-4')}>
        {sheet && (
          <Button variant="ghost" aria-label="Back to mail accounts" onClick={onClose} className="w-fit pointer-coarse:min-h-11">
            <ChevronLeft />
            Mail
          </Button>
        )}
        <h3 className={cn('truncate text-base font-semibold', !fresh && 'font-mono', sheet && 'px-3')}>{title}</h3>
      </header>
      <div className={cn(sheet && 'min-h-0 flex-1 overflow-y-auto overscroll-contain px-4 py-4')}>{body}</div>
      <footer className={cn(sheet ? 'border-t border-border-subtle bg-background px-4 py-3' : 'mt-6 border-t border-border-subtle pt-4')}>{actions}</footer>
    </div>
  )
}

function hostOf(url: string): string {
  try {
    return new URL(url.trim()).hostname
  } catch {
    return ''
  }
}
