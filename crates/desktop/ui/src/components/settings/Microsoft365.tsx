import { useEffect, useState } from 'react'
import { Dot, Row, Section, errorText } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { notify as toast } from '@/lib/notify'
import { type M365Status, m365SignIn, m365SignOut, m365Status, m365SwitchAccount, onM365Status } from '@/lib/tauri'

/** What the account row says: the signed-in account, or why there is none yet. */
export function accountText(s: M365Status | null): string {
  if (!s) return 'Checking…'
  if (s.signing_in) return 'Signing in: finish in the “Sign in to Microsoft 365 — theuth” window.'
  if (s.user) return `Signed in as ${s.user}.`
  if (s.resources.length > 0) return 'Signed in.'
  return 'Not signed in this session. Agents sign in on first use through Outlook on the web, or sign in now.'
}

/** Settings › Tools › Browser › Microsoft 365: the desktop's Outlook on the web sign-in that the agents' Microsoft 365 tools use. */
export function Microsoft365() {
  const [status, setStatus] = useState<M365Status | null>(null)
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    let live = true
    void m365Status().then((s) => live && setStatus(s))
    const off = onM365Status((s) => setStatus(s))
    return () => {
      live = false
      void off.then((f) => f())
    }
  }, [])
  const run = (what: string, f: () => Promise<void>) => {
    setBusy(true)
    void f()
      .catch((e: unknown) => toast.error(`${what}: ${errorText(e)}`))
      .then(() => m365Status().then(setStatus))
      .finally(() => setBusy(false))
  }
  const signedIn = !!status && (!!status.user || status.resources.length > 0)
  return (
    <Section title="Microsoft 365">
      <Row
        label={
          <span className="flex items-center gap-2">
            <Dot on={signedIn} />
            Account
          </span>
        }
        description={accountText(status)}
      >
        <div className="flex gap-2">
          {!signedIn && (
            <Button variant="outline" size="sm" disabled={busy} onClick={() => run('Sign in', m365SignIn)}>
              Sign in
            </Button>
          )}
          <Button variant="outline" size="sm" disabled={busy} onClick={() => run('Switch account', m365SwitchAccount)}>
            Switch account
          </Button>
          {signedIn && (
            <Button variant="outline" size="sm" disabled={busy} onClick={() => run('Sign out', m365SignOut)}>
              Sign out
            </Button>
          )}
        </div>
      </Row>
    </Section>
  )
}
