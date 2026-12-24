import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useState } from 'react'
import { Dot, Row, Section, errorText, useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { notify as toast } from '@/lib/notify'
import { isDesktop } from '@/lib/platform'
import { useApi } from '@/lib/rpc'
import { type M365Status as DesktopStatus, m365SignIn, m365SignOut, m365Status as desktopStatus, m365SwitchAccount, onM365Status } from '@/lib/tauri'
import { cn } from '@/lib/utils'
import type { MethodMap } from '@/rpc/bindings/client'
import { useQuerySupport } from '@/rpc/capabilities'

/** `m365_status` (crates/m365/src/rpc.rs): the engine's Microsoft 365 settings and the running backend's sign-in. */
export type M365Settings = MethodMap['m365_status']['result']
/** `m365.backend`: `browser` (the desktop app's Outlook on the web sign-in) or `direct` (theuth's own OAuth sign-in). */
export type M365Backend = M365Settings['backend']

const STATUS_KEY = ['m365-status'] as const

/** The sign-in methods, in radio order (design 255 §8 row 1, with the owner's direct sign-in). */
export const METHODS: readonly { value: M365Backend; label: string }[] = [
  { value: 'browser', label: 'Browser sign-in (desktop app)' },
  { value: 'direct', label: 'Direct sign-in (Microsoft Graph Command Line Tools)' },
]

/** What the sign-in method row says under its label. */
export function methodText(backend: M365Backend): string {
  return backend === 'direct'
    ? 'theuth signs in to Microsoft itself in your browser, as the Microsoft Graph Command Line Tools app your tenant admin approved, and keeps the sign-in in its vault.'
    : 'The theuth desktop app signs in through Outlook on the web in its own window and hands the agents the tokens Outlook uses.'
}

/**
 * What the account row says: the latched failure first (agents do not retry it), then a sign-in in progress, the
 * signed-in account, or how to sign in. `desktop` is this desktop app's own Outlook on the web window (browser method).
 */
export function accountText(s: M365Settings | null | undefined, desktop: DesktopStatus | null, here = isDesktop()): string {
  if (!s) return 'Checking…'
  if (!s.running) return 'Microsoft 365 tools are off on this machine (m365.enabled is false).'
  const a = s.account
  const detail = a?.detail ? ` ${a.detail}` : ''
  if (s.backend === 'direct' && s.signing_in) return 'Signing in: finish on Microsoft’s page in the browser that opened on the machine that runs this engine.'
  if (a?.latched) return `Sign-in failed: ${a.latched.reason}. Agents do not try again until you sign in.${detail}`
  if (s.backend === 'direct') {
    if (s.signin_error) return `Sign-in failed: ${s.signin_error}`
    if (a?.signed_in) return `${a.account ? `Signed in as ${a.account}` : 'Signed in'} with direct sign-in.${detail}`
    return `Not signed in. Press Sign in: your browser opens Microsoft’s sign-in page. Agents never start a sign-in on their own.${detail}`
  }
  if (desktop?.signing_in) return 'Signing in: finish in the “Sign in to Microsoft 365 — theuth” window.'
  if (desktop?.error) return `Sign-in failed: ${desktop.error}. Press Sign in to try again.`
  // The engine knows the browser account only as `<tid>:<oid>`; the name comes from this desktop app's window.
  if (desktop?.user) return `Signed in as ${desktop.user}.${detail}`
  if (a?.signed_in || (desktop?.resources.length ?? 0) > 0) return `Signed in.${detail}`
  return here
    ? `Not signed in. Agents sign in on first use through Outlook on the web in this app, or sign in now.${detail}`
    : `Not signed in. Sign in from the theuth desktop app on the machine that runs this engine.${detail}`
}

/** Whether the account dot is green. */
export function signedIn(s: M365Settings | null | undefined, desktop: DesktopStatus | null): boolean {
  if (!s?.running || s.account?.latched) return false
  if (s.backend === 'direct') return !!s.account?.signed_in
  if (desktop?.error) return false
  return !!s.account?.signed_in || !!desktop?.user || (desktop?.resources.length ?? 0) > 0
}

/** The desktop shell's own Outlook on the web window state (`crates/desktop/src/m365`); `null` off the desktop app. */
function useDesktopStatus(onChange: () => void): DesktopStatus | null {
  const [status, setStatus] = useState<DesktopStatus | null>(null)
  useEffect(() => {
    if (!isDesktop()) return
    let live = true
    void desktopStatus().then((s) => live && setStatus(s))
    const off = onM365Status((s) => {
      setStatus(s)
      onChange()
    })
    return () => {
      live = false
      void off.then((f) => f())
    }
  }, [onChange])
  return status
}

/**
 * 255 §8, Settings › Integrations › Microsoft 365: how the agents' Microsoft 365 tools sign in (browser or direct), the
 * account with a latched failure's reason, write access and "Always ask before anything is sent as me". Shown on every
 * client: the direct method runs in the engine. The browser method's buttons drive this desktop app's own sign-in
 * window, so they show in the desktop app only. Only a press here (or on the Attention item) starts a sign-in.
 */
export function Microsoft365() {
  const canQuery = useQuerySupport(['m365_status'])
  const api = useApi()
  const qc = useQueryClient()
  const status = useQuery({
    enabled: canQuery,
    queryKey: STATUS_KEY,
    queryFn: () => api.m365_status(),
    retry: false,
    // A direct sign-in finishes in the browser: watch for it while one waits.
    refetchInterval: (q) => (q.state.data?.signing_in ? 2000 : false),
  })
  const [refresh] = useState(() => () => void qc.invalidateQueries({ queryKey: STATUS_KEY }))
  const desktop = useDesktopStatus(refresh)
  const put = (s: M365Settings) => qc.setQueryData(STATUS_KEY, s)
  const setBackend = useAction((b: M365Backend) => api.m365_backend_set(b), { onSuccess: put })
  const setWrites = useAction((on: boolean) => api.m365_writes_set(on), { onSuccess: put })
  const setAlwaysAsk = useAction((on: boolean) => api.m365_always_ask_sends_set(on), { onSuccess: put })
  const directSignIn = useAction((_: void) => api.m365_direct_signin(), {
    onSuccess: (s) => {
      put(s)
      toast.message('Finish signing in to Microsoft 365 in your browser')
    },
  })
  const directSignOut = useAction((_: void) => api.m365_direct_signout(), { onSuccess: put })
  const desktopAction = useAction((f: () => Promise<void>) => f(), { keys: [STATUS_KEY] })

  const s = status.data
  const backend: M365Backend = s?.backend ?? 'browser'
  const on = signedIn(s, desktop)
  const direct = backend === 'direct'
  const latched = !!s?.account?.latched
  // Red dot: a failed sign-in that only the user's Sign in clears (fix plan F5–F7).
  const failed = !on && (latched || (direct ? !!s?.signin_error : !!desktop?.blocked_until_sign_in))
  const busy = setBackend.isPending
  const signingIn = direct && !!s?.signing_in
  return (
    <Section title="Microsoft 365">
      {status.isError && <p className="py-2 text-sm text-destructive">Could not read the Microsoft 365 settings: {errorText(status.error)}</p>}
      <Row label="Sign-in method" description={methodText(backend)} wide>
        <div role="radiogroup" aria-label="Sign-in method" className="inline-flex flex-wrap overflow-hidden rounded-lg border border-border-default text-xs">
          {METHODS.map((m) => {
            const active = backend === m.value
            return (
              <button
                key={m.value}
                type="button"
                role="radio"
                aria-checked={active}
                data-m365-backend={m.value}
                disabled={!s || busy || !s.running}
                onClick={() => !active && setBackend.mutate(m.value)}
                className={cn(
                  'cursor-pointer px-2.5 py-1 transition-colors disabled:cursor-not-allowed disabled:opacity-50',
                  active ? 'bg-foreground text-background font-medium' : 'text-fg-secondary hover:text-foreground',
                )}
              >
                {m.label}
              </button>
            )
          })}
        </div>
      </Row>
      <Row
        label={
          <span className="flex items-center gap-2">
            <Dot on={on} fail={failed} />
            Account
          </span>
        }
        description={accountText(s, desktop)}
      >
        {s?.running && direct && (
          <div className="flex gap-2">
            {(!on || latched) && (
              <Button variant="outline" size="sm" disabled={directSignIn.isPending} onClick={() => directSignIn.mutate(undefined)}>
                {latched || s.signin_error ? 'Sign in again' : signingIn ? 'Start over' : 'Sign in'}
              </Button>
            )}
            {on && (
              <Button variant="outline" size="sm" disabled={directSignOut.isPending} onClick={() => directSignOut.mutate(undefined)}>
                Sign out
              </Button>
            )}
          </div>
        )}
        {s?.running && !direct && isDesktop() && (
          <div className="flex gap-2">
            {(!on || latched) && (
              <Button variant="outline" size="sm" disabled={desktopAction.isPending} onClick={() => desktopAction.mutate(m365SignIn)}>
                {latched || desktop?.error ? 'Sign in again' : 'Sign in'}
              </Button>
            )}
            <Button variant="outline" size="sm" disabled={desktopAction.isPending} onClick={() => desktopAction.mutate(m365SwitchAccount)}>
              Switch account
            </Button>
            {on && (
              <Button variant="outline" size="sm" disabled={desktopAction.isPending} onClick={() => desktopAction.mutate(m365SignOut)}>
                Sign out
              </Button>
            )}
          </div>
        )}
      </Row>
      <Row
        label="Write access"
        description={
          direct
            ? 'Agents may draft, send, reply to and forward mail, create calendar events, answer invitations and post in Teams chats. Direct sign-in then asks for Mail.ReadWrite, Mail.Send, Calendars.ReadWrite and ChatMessage.Send: sign in again after turning it on. Off: the tools only read.'
            : 'Agents may draft, send, reply to and forward mail, create calendar events, answer invitations and post in Teams chats, with the permissions Outlook on the web already has. Off: the tools only read.'
        }
      >
        <Switch aria-label="Write access" checked={!!s?.writes} disabled={!s?.running || setWrites.isPending} onCheckedChange={(v) => setWrites.mutate(v)} />
      </Row>
      <Row
        label="Always ask before anything is sent as me"
        description="Sending, replying, forwarding, creating events, answering invitations and posting in Teams chats ask you first, even when approvals are off. Drafts do not ask."
      >
        <Switch
          aria-label="Always ask before anything is sent as me"
          checked={!!s?.always_ask_sends}
          disabled={!s?.running || setAlwaysAsk.isPending}
          onCheckedChange={(v) => setAlwaysAsk.mutate(v)}
        />
      </Row>
    </Section>
  )
}
