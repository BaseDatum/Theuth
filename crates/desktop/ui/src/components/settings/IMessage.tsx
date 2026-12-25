import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery } from '@tanstack/react-query'
import { type FormEvent, useEffect, useId, useState } from 'react'
import { SecretRequestCard, eventFields } from '@/components/chat/SecretRequestCard'
import { AllowList, ChannelStatusRow, useChannelEvents } from '@/components/settings/Channels'
import { Dot, Row, Section, errorText, useAction } from '@/components/settings/shared'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { notify as toast } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import type { IMessageStatus } from '@/rpc/bindings/method.imessage.output'
import { type SecretRequested, useSecretRequests } from '@/store/approvals'

export const IMESSAGE_SECRET_PREFIX = 'imessage.'

/** True when a pending masked vault card belongs to the built-in iMessage channel. */
export function isIMessageSecretRequest(req: Pick<SecretRequested, 'name' | 'fields'>): boolean {
  if (req.name.startsWith(IMESSAGE_SECRET_PREFIX)) return true
  return req.fields.some((f) => f.name.startsWith(IMESSAGE_SECRET_PREFIX))
}

/** Validate an iMessage handle (email or E.164 phone) and normalize it to `mailto:` or `tel:`. */
export function normalizeIMessageHandle(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed) return null
  if (trimmed.toLowerCase().startsWith('mailto:') || trimmed.includes('@')) {
    const email = trimmed.toLowerCase().startsWith('mailto:') ? trimmed.slice(7) : trimmed
    if (/\s/.test(email)) return null
    const parts = email.toLowerCase().split('@')
    if (parts.length !== 2 || !parts[0] || !parts[1]) return null
    return `mailto:${parts[0]}@${parts[1]}`
  }
  const phonePart = trimmed.toLowerCase().startsWith('tel:') ? trimmed.slice(4) : trimmed
  const stripped = phonePart.replace(/[\s\-().]/g, '')
  if (!stripped) return null
  const withPlus = /^\d+$/.test(stripped) ? `+${stripped}` : stripped
  return /^\+\d{7,15}$/.test(withPlus) ? `tel:${withPlus}` : null
}

/** Whether the iMessage channel currently holds credentials or an active/pending session. */
export function imessageSignedIn(s: IMessageStatus): boolean {
  switch (s.state.phase) {
    case 'unconfigured':
    case 'daemon_only':
      return false
    case 'awaiting_two_factor':
    case 'needs_registration':
    case 'connecting':
    case 'connected':
    case 'disconnected':
    case 'blocked':
      return true
    case 'error':
      return !!s.apple_id_masked
  }
}

/** Human-readable status line for every `ChannelState` phase. */
export function imessageState(s: IMessageStatus): string {
  switch (s.state.phase) {
    case 'unconfigured':
      return 'Not signed in — press Sign in with Apple ID'
    case 'awaiting_two_factor':
      return `Waiting for 6-digit 2FA code (${s.state.apple_id})`
    case 'needs_registration':
      return `Signed in (${s.state.apple_id}) — device registration (BAA) required`
    case 'connecting':
      return 'Connecting to Apple APNs…'
    case 'connected':
      return `connected as ${s.state.handle}`
    case 'disconnected':
      return `disconnected (${s.state.reason}), retrying in ${s.state.retry_in_secs}s`
    case 'blocked':
      return `blocked by Apple: ${s.state.reason}`
    case 'error':
      return `error: ${s.state.message}`
    case 'daemon_only':
      return 'daemon only (run t --headless)'
  }
}

function formatCertDays(days: number | null): string {
  return days === null ? '—' : `${days}d`
}

/** Channels › iMessage (macOS): Apple ID sign-in via native masked cards, 2FA, BAA signer, owner and allowed handles. */
export function IMessage() {
  const canStatus = useQuerySupport(['imessage_status'])
  const canSetOwner = useQuerySupport(['imessage_owner_set'])
  const canSetBaa = useQuerySupport(['imessage_baa_signer_set'])
  const api = useApi()
  useChannelEvents('imessage.events@1', queryKeys.imessage)
  const status = useQuery({ enabled: canStatus, queryKey: queryKeys.imessage, queryFn: () => api.imessage_status() })
  const keys = [queryKeys.imessage]

  const signIn = useAction((_: void) => api.imessage_sign_in(), { keys })
  const submitTwoFa = useAction((_: void) => api.imessage_submit_twofa(), { keys })
  const register = useAction((handle: string | null) => api.imessage_register(handle), { keys })
  const verify = useAction((_: void) => api.imessage_verify(), {
    keys,
    onSuccess: (msg) => toast.message(msg),
  })
  const signOut = useAction((_: void) => api.imessage_sign_out(), { keys })
  const allow = useAction((h: string) => api.imessage_allow(h), { keys })
  const remove = useAction((h: string) => api.imessage_remove_allowed(h), { keys })
  const ownerSet = useAction((owner: string) => api.imessage_owner_set(owner), { keys, onError: () => undefined })
  const baaSet = useAction((signer: string) => api.imessage_baa_signer_set(signer), { keys, onError: () => undefined })

  const pendingSecrets = useSecretRequests((st) => st.pending)
  const secretRequests = pendingSecrets.filter(isIMessageSecretRequest)

  const [selectedHandle, setSelectedHandle] = useState('')
  const [ownerDraft, setOwnerDraft] = useState<string | null>(null)
  const [ownerInvalid, setOwnerInvalid] = useState(false)
  const [baaDraft, setBaaDraft] = useState<string | null>(null)
  const ownerErrorId = useId()
  const baaErrorId = useId()

  const s = status.data
  useEffect(() => setOwnerDraft(null), [s?.owner])
  useEffect(() => setBaaDraft(null), [s?.baa_signer])

  const ownerValue = ownerDraft ?? s?.owner ?? ''
  const ownerNorm = normalizeIMessageHandle(ownerValue)
  const ownerUnchanged = ownerDraft === null || (ownerNorm ?? ownerValue.trim()) === (s?.owner ?? '')
  const ownerError = ownerInvalid
    ? 'Use an email (alice@example.com) or international phone (+15551234567)'
    : ownerSet.isError
      ? errorText(ownerSet.error)
      : null

  const submitOwner = (e: FormEvent) => {
    e.preventDefault()
    if (ownerUnchanged || ownerSet.isPending) return
    if (!ownerNorm) return setOwnerInvalid(true)
    ownerSet.mutate(ownerNorm, {
      onSuccess: () => setOwnerDraft(null),
    })
  }

  const baaValue = baaDraft ?? s?.baa_signer ?? ''
  const baaUnchanged = baaDraft === null || baaValue.trim() === (s?.baa_signer ?? '')
  const baaError = baaSet.isError ? errorText(baaSet.error) : null

  const submitBaa = (e: FormEvent) => {
    e.preventDefault()
    if (baaUnchanged || baaSet.isPending) return
    baaSet.mutate(baaValue.trim(), {
      onSuccess: () => setBaaDraft(null),
    })
  }

  const signOutButton = (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button variant="outline" size="sm" disabled={signOut.isPending}>
          Sign out
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Sign out of iMessage?</AlertDialogTitle>
          <AlertDialogDescription>
            Disconnects Apple APNs, wipes local runtime certificates, and deletes all stored imessage.* vault secrets.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction onClick={() => signOut.mutate(undefined)}>Sign out</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )

  return (
    <Section title="iMessage">
      {secretRequests.length > 0 && (
        <div role="region" aria-label="Pending credential requests" className="mb-4 flex flex-col gap-2">
          <h4 className="text-xs font-semibold tracking-wide text-fg-tertiary uppercase">Pending credential requests</h4>
          {secretRequests.map((req) => (
            <SecretRequestCard
              key={req.id}
              id={req.id}
              title={req.title}
              note={req.note}
              fields={eventFields(req)}
              expires={req.expires}
              destination={req.destination}
            />
          ))}
        </div>
      )}

      <ChannelStatusRow label="Account" status={status} />

      {s && (
        <>
          {s.state.phase === 'blocked' && (
            <div role="alert" className="mb-3 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2.5 text-sm text-danger">
              {s.state.reason}
            </div>
          )}

          <Row
            label="Account"
            description={
              <span className="flex items-center gap-1.5">
                <Dot on={s.state.phase === 'connected'} />
                {s.apple_id_masked ? `${s.apple_id_masked} · ${imessageState(s)}` : imessageState(s)}
              </span>
            }
          >
            <div className="flex flex-wrap items-center gap-2">
              {(s.state.phase === 'unconfigured' || s.state.phase === 'error') && (
                <Button variant="outline" size="sm" disabled={signIn.isPending} onClick={() => signIn.mutate(undefined)}>
                  Sign in with Apple ID
                </Button>
              )}
              {s.state.phase === 'awaiting_two_factor' && (
                <Button variant="outline" size="sm" disabled={submitTwoFa.isPending} onClick={() => submitTwoFa.mutate(undefined)}>
                  Enter 2FA code
                </Button>
              )}
              {s.state.phase === 'needs_registration' && (
                <Button
                  variant="outline"
                  size="sm"
                  disabled={register.isPending}
                  onClick={() =>
                    register.mutate(
                      selectedHandle.trim() ||
                        (s.state.phase === 'needs_registration' ? (s.state.handles[0] ?? null) : null),
                    )
                  }
                >
                  Register device (BAA)
                </Button>
              )}
              {(s.state.phase === 'connected' || s.state.phase === 'disconnected') && (
                <Button variant="outline" size="sm" disabled={verify.isPending} onClick={() => verify.mutate(undefined)}>
                  Verify
                </Button>
              )}
              {imessageSignedIn(s) && signOutButton}
            </div>
          </Row>

          {s.state.phase === 'needs_registration' && (
            <Row
              label="Registration handle"
              description="Email or phone handle on your Apple ID to register with Apple IDS."
              wide
            >
              <Input
                type="text"
                value={selectedHandle}
                onChange={(e) => setSelectedHandle(e.target.value)}
                placeholder={s.state.handles[0] ?? s.state.apple_id}
                aria-label="Registration handle"
                autoComplete="off"
                className="w-72 max-w-full font-mono"
                spellCheck={false}
              />
            </Row>
          )}

          <Row
            label="Health & certificates"
            description={`${s.doctor.summary || 'Not provisioned'} · IDS auth ${formatCertDays(s.doctor.ids_auth_cert_days)} · Push ${formatCertDays(s.doctor.push_cert_days)} · Madrid ${formatCertDays(s.doctor.madrid_cert_days)}`}
          >
            <span className="font-mono text-xs text-fg-secondary tabular-nums">
              {s.sent_count} sent · {s.received_count} recv · {s.threads.length} threads
            </span>
          </Row>

          <Row
            label="BAA signer"
            description="Local command path or HTTPS URL used for SEP BAA device registration (needed once every ~90 days). Leave empty for local macOS SEP."
            wide
          >
            <div>
              {canSetBaa ? (
                <form className="flex gap-2" onSubmit={submitBaa}>
                  <Input
                    type="text"
                    value={baaValue}
                    onChange={(e) => {
                      setBaaDraft(e.target.value)
                      if (baaSet.isError) baaSet.reset()
                    }}
                    placeholder="/usr/local/bin/baa-signer or https://baa.internal/sign"
                    aria-label="BAA signer"
                    aria-invalid={baaError ? true : undefined}
                    aria-describedby={baaError ? baaErrorId : undefined}
                    autoComplete="off"
                    className="w-80 max-w-full font-mono"
                    spellCheck={false}
                  />
                  <Button type="submit" variant="outline" disabled={baaUnchanged || baaSet.isPending}>
                    Save
                  </Button>
                </form>
              ) : (
                <span className="font-mono text-sm">{s.baa_signer || <span className="font-sans text-fg-tertiary">Local macOS SEP (default)</span>}</span>
              )}
              {baaError && (
                <p id={baaErrorId} role="alert" className="mt-2 text-sm text-danger">
                  {baaError}
                </p>
              )}
            </div>
          </Row>

          <Row label="Owner handle" description="Messages from this email or phone always reach the agent (owner scope)." wide>
            <div>
              <div className="mb-2">
                <span className="font-mono text-sm">
                  {s.owner ? s.owner : <span className="font-sans text-fg-tertiary">Not set</span>}
                </span>
              </div>
              {canSetOwner && (
                <form className="flex gap-2" onSubmit={submitOwner}>
                  <Input
                    type="text"
                    value={ownerValue}
                    onChange={(e) => {
                      setOwnerDraft(e.target.value)
                      setOwnerInvalid(false)
                      if (ownerSet.isError) ownerSet.reset()
                    }}
                    placeholder="alice@example.com or +15551234567"
                    aria-label="Owner handle"
                    aria-invalid={ownerError ? true : undefined}
                    aria-describedby={ownerError ? ownerErrorId : undefined}
                    autoComplete="off"
                    className="w-72 max-w-full font-mono"
                    spellCheck={false}
                  />
                  <Button type="submit" variant="outline" disabled={ownerUnchanged || ownerSet.isPending}>
                    Save
                  </Button>
                </form>
              )}
              {ownerError && (
                <p id={ownerErrorId} role="alert" className="mt-2 text-sm text-danger">
                  {ownerError}
                </p>
              )}
            </div>
          </Row>

          <AllowList
            label="Allowed handles"
            items={s.allowed}
            placeholder="alice@example.com or +15551234567"
            allow={allow}
            remove={remove}
          />
        </>
      )}
    </Section>
  )
}
