import { useQuerySupport } from '@/rpc/capabilities'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { ChevronRight, Copy, MoreHorizontal, Radar, RefreshCw, RotateCcw, Trash2, UserPlus } from 'lucide-react'
import { Fragment, type KeyboardEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { copyToClipboard } from '@/lib/code-copy'
import { isIos } from '@/lib/platform'
import { closeAuthBrowser, onAuthBrowserDismissed, openAuthBrowser } from '@/lib/tauri'
import { useOauthTileSettings } from '@/lib/oauth-tile-settings'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import {
  accountDraft,
  accountLabel,
  builtinKeyNote,
  BUILTIN_LABEL,
  contextPlaceholder,
  freeName,
  isBuiltinRow,
  isLocalUrl,
  LIMIT_SOURCE,
  type Limits,
  limitsArgs,
  limitsSave,
  localAddArgs,
  type LocalForm,
  loginText,
  modelsText,
  orderProviders,
  pairLogins,
  presetForm,
  primaryAction,
  type RowAction,
  probeForm,
  probeState,
  refreshedText,
  RUNTIMES,
  runtimeLabel,
} from '@/components/settings/providers'
import { copyField } from '@/components/settings/copy/fields'
import { ModelCatalog } from '@/components/settings/ModelCatalog'
import { useSettingsMachines } from '@/components/settings/machine-target'
import { type Action, Dot, Empty, Row, Section, useAction } from '@/components/settings/shared'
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
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { queryKeys, useApi } from '@/lib/rpc'
import { LOCAL, useEngines } from '@/link/engines'
import { useConnection } from '@/store/connection'
import { machineRows, type MachineRow } from '@/components/chat/NewChatPane'
import { useMesh } from '@/components/tasks/queries'
import type { LocalServer } from "@/rpc/bindings/method.agent.output"
import type { ProviderInfo } from "@/rpc/bindings/method.agent.output"
import type { ProviderModel } from "@/rpc/bindings/method.agent.output"
import type { LoginInfo } from "@/rpc/bindings/method.agent.output"
import type { ProviderSyncReport, ProviderSyncStatus } from "@/rpc/bindings/method.agent.output"
import { on } from '@/store/sessions'

/** 188 A6: Settings › Models › Providers — live model catalog, every model provider with its key or login, then the AWS profile Bedrock signs with. */
export function ModelProviders() {
  return (
    <>
      <ModelCatalog />
      <ProviderList />
      <Bedrock />
    </>
  )
}

/**
 * True when signing into `name` is adding/authenticating a second account for a provider kind that already has a
 * logged-in sibling, so iOS uses an ephemeral browser session (`ASWebAuthenticationSession` without shared cookies).
 */
export function isSecondaryLogin(
  name: string,
  providers: readonly Pick<ProviderInfo, 'name' | 'account_of'>[] | undefined,
  logins: readonly Pick<LoginInfo, 'name' | 'logged_in'>[] | undefined,
  explicitKind?: string,
): boolean {
  const row = providers?.find((p) => p.name === name)
  const kind = explicitKind ?? row?.account_of ?? name
  const siblings = new Set<string>([kind])
  for (const p of providers ?? []) {
    if (p.account_of === kind || p.name === kind) siblings.add(p.name)
  }
  siblings.delete(name)
  return (logins ?? []).some((l) => l.logged_in && siblings.has(l.name))
}

/** A provider's OAuth login (the TUI's `/login`): Log in opens the browser, Log out forgets the tokens. */
function useLogins(providers?: readonly ProviderInfo[]) {
  const canQuery1 = useQuerySupport(["list_logins"])
  const api = useApi()
  const active = useEngines((s) => s.active)
  const logins = useQuery({ enabled: canQuery1, queryKey: queryKeys.logins, queryFn: () => api.list_logins() })
  // On desktop the engine's `login` opens the browser on its own host (here, or the node over link, 31 §9): the URL is
  // only shown as text until `LoginFinished`. On iOS, the embedded local engine cannot spawn a browser itself, so the
  // shell opens `SFSafariViewController` / `ASWebAuthenticationSession` via `openAuthBrowser`.
  const [pending, setPending] = useState<{ name: string; url: string; local: boolean } | null>(null)
  const pendingRef = useRef(pending)
  pendingRef.current = pending
  const apiRef = useRef(api)
  apiRef.current = api
  const login = useAction(async (arg: string | { name: string; kind?: string }) => {
    const name = typeof arg === 'string' ? arg : arg.name
    const kind = typeof arg === 'string' ? undefined : arg.kind
    const local = active === LOCAL
    const url = await api.login(name)
    setPending({ name, url, local })
    if (isIos() && local) {
      const ephemeral = isSecondaryLogin(name, providers, logins.data, kind)
      if (ephemeral || !useOauthTileSettings.getState().inTile) {
        void openAuthBrowser(url, ephemeral)
      }
    }
  })
  // A logout changes which providers `list_models` may offer (52 §3.2); a login refreshes via `LoginFinished`.
  const logout = useAction((name: string) => api.logout(name), { keys: [queryKeys.logins, queryKeys.models] })
  useEffect(
    () =>
      on("agent.login@1", 'LoginFinished', (e) => {
        setPending(null)
        if (isIos()) void closeAuthBrowser()
        if (e.error) toast.error(`${e.provider}: ${e.error}`)
        else toast.success(`Logged in to ${e.provider}`)
      }),
    [],
  )
  useEffect(() => {
    if (!isIos()) return
    const off = onAuthBrowserDismissed(() => {
      const cur = pendingRef.current
      if (!cur?.local) return
      setPending(null)
      void apiRef.current.cancel_login(cur.name).catch(() => undefined)
    })
    return () => {
      void off.then((f) => f())
    }
  }, [])
  return { list: logins.data, pending, login, logout }
}

type Logins = ReturnType<typeof useLogins>

/**
 * A login's state, or while a sign-in waits, its URL (copyable): to open on the node, or locally if the browser did not
 * open. With several accounts of one kind (`hint`), the browser's session picks the account, hence the private window.
 */
function LoginState({ l, logins, hint = false }: { l: LoginInfo; logins: Logins; hint?: boolean }) {
  const engineName = useConnection((s) => s.info?.name)
  if (logins.pending?.name !== l.name) return <>{loginText(l)}</>
  const url = logins.pending.url
  return (
    <span className="block">
      {logins.pending.local ? "Browser didn't open?" : `Sign in from the node (${engineName ?? 'node'}):`}{' '}
      <code className="select-all break-all font-mono text-xs">{url}</code>{' '}
      <Button
        type="button"
        size="icon-xs"
        variant="ghost"
        aria-label={`Copy the sign-in URL of ${l.name}`}
        onClick={() => void copyToClipboard(url).then((ok) => (ok ? toast.success('Copied the sign-in URL') : toast.error('Could not copy the URL')))}
      >
        <Copy />
      </Button>
      {hint && <span className="block text-[13px] text-fg-tertiary">Open it in a private window to choose a different account.</span>}
    </span>
  )
}

/** A provider row's login after its key or address; nothing for a provider without one. */
function LoginSuffix({ l, logins, hint }: { l: LoginInfo | undefined; logins: Logins; hint: boolean }) {
  if (!l) return null
  return (
    <>
      {' · '}
      <LoginState l={l} logins={logins} hint={hint} />
    </>
  )
}

/**
 * One provider row (a provider, or a login with no provider): line 1 is the name with its tag and, on the right, the
 * row's one primary action and the ⋯ menu; line 2, full width, the id, model count and key or login state.
 */
function ProviderRow({ id, on, label, tag, actions, detail, children }: { id: string; on: boolean; label: string; tag: string; actions: ReactNode; detail: ReactNode; children?: ReactNode }) {
  return (
    <div data-settings-row="" data-provider={id} className="border-b border-border-subtle py-3 last:border-0">
      <div className="flex items-center gap-3">
        <div className="flex min-w-0 flex-1 items-center gap-2 text-sm">
          <Dot on={on} />
          <span className="truncate" title={label}>
            {label}
          </span>
          <Badge variant="outline" className="shrink-0 font-normal">
            {tag}
          </Badge>
        </div>
        <div className="flex shrink-0 items-center gap-1">{actions}</div>
      </div>
      <div className="mt-1 text-xs text-fg-secondary">{detail}</div>
      {children}
    </div>
  )
}

/** The row's primary action as a small button: Set key…, Log in, or Refresh models (spinning on its own row only). */
function PrimaryButton({ action, name, logins, refresh, onKey }: { action: RowAction | null; name: string; logins: Logins; refresh: Action<string, unknown>; onKey?(): void }) {
  if (action === 'key')
    return (
      <Button size="xs" variant="outline" onClick={onKey}>
        Set key…
      </Button>
    )
  if (action === 'login')
    return (
      <Button size="xs" variant="outline" disabled={logins.login.isPending || logins.logout.isPending} onClick={() => logins.login.mutate(name)}>
        Log in
      </Button>
    )
  if (action === 'refresh')
    return (
      <Button size="xs" variant="outline" disabled={refresh.isPending} onClick={() => refresh.mutate(name)}>
        <RefreshCw className={refresh.isPending && refresh.variables === name ? 'animate-spin' : undefined} /> Refresh models
      </Button>
    )
  return null
}

/** The ⋯ menu of a row: every action but the primary one; nothing when it would be empty. */
function RowMenu({ name, items }: { name: string; items: ReactNode[] }) {
  if (items.length === 0) return null
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button size="icon-xs" variant="ghost" aria-label={`More actions for ${name}`}>
          <MoreHorizontal />
        </Button>
      </DropdownMenuTrigger>
      {/* An item that moved focus (the key field, a dialog) keeps it; otherwise focus returns to ⋯. */}
      <DropdownMenuContent align="end" onCloseAutoFocus={(e) => document.activeElement && document.activeElement !== document.body && e.preventDefault()}>
        {items}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** Reset models (`reset_provider_models`), after this confirmation: drops what listings added, back to the built-in catalog. */
function ResetModels({ name, label, reset, onClose }: { name: string; label: string; reset: Action<string, unknown>; onClose(): void }) {
  return (
    <AlertDialog open onOpenChange={(o) => !o && onClose()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{`Reset ${label}'s models?`}</AlertDialogTitle>
          <AlertDialogDescription>The models fetched for it and any limits you set are dropped; its list goes back to the built-in catalog. Refresh models fetches it again.</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction onClick={() => reset.mutate(name)}>Reset models</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

/** Remove a custom or local provider, or an account, after this confirmation. */
function RemoveProvider({ name, account, remove, onClose }: { name: string; account: boolean; remove: Action<string, unknown>; onClose(): void }) {
  return (
    <AlertDialog open onOpenChange={(o) => !o && onClose()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{`Remove ${name}?`}</AlertDialogTitle>
          <AlertDialogDescription>{account ? 'Its key, login, model list and any limits you set are deleted.' : 'Its model list and any limits you set are deleted.'}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction onClick={() => remove.mutate(name)}>Remove</AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

/**
 * Add another account… of a built-in kind (`add_account`): a suffix (`[a-z0-9_-]`, checked as typed) names it
 * `<kind>-<suffix>`; an optional API key, else (for a kind with a login) Log in right after.
 */
export function AddAccount({ kind, supportsLogin, names, onLogin, onClose }: { kind: string; supportsLogin: boolean; names: readonly string[]; onLogin(name: string): void; onClose(): void }) {
  const api = useApi()
  const label = BUILTIN_LABEL[kind] ?? kind
  const [suffix, setSuffix] = useState('')
  const [key, setKey] = useState('')
  const [loginAfter, setLoginAfter] = useState(true)
  const draft = accountDraft(kind, suffix, names)
  // A stored key wins over a login (the engine uses a login only while the account has no key).
  const login = supportsLogin && loginAfter && !key.trim()
  const add = useAction((v: { suffix: string; key: string; login: boolean }) => api.add_account(kind, v.suffix, v.key || null), {
    keys: [queryKeys.providers, queryKeys.models, queryKeys.logins],
    onSuccess: (p, v) => {
      onClose()
      toast.success(`Added ${p.name}`)
      if (v.login) onLogin(p.name)
    },
  })
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{`Add another ${label} account`}</DialogTitle>
          <DialogDescription>{`A second ${label} account with its own ${supportsLogin ? 'key or login' : 'key'}; its models are listed under its own name.`}</DialogDescription>
        </DialogHeader>
        <form
          className="space-y-3"
          aria-label={`Add another ${label} account`}
          onSubmit={(e) => {
            e.preventDefault()
            if (draft.ready) add.mutate({ suffix: suffix.trim(), key: key.trim(), login })
          }}
        >
          <label className="block space-y-1 text-sm">
            <span>Suffix</span>
            <Input autoFocus value={suffix} onChange={(e) => setSuffix(e.target.value)} placeholder="work" aria-label="Account suffix" aria-invalid={!!draft.error} spellCheck={false} autoComplete="off" />
          </label>
          <p className="text-[13px] text-fg-secondary">
            Name: <code className="font-mono">{suffix.trim() ? draft.name : `${kind}-…`}</code>
          </p>
          {draft.error && (
            <p role="alert" className="text-[13px] text-destructive">
              {draft.error}
            </p>
          )}
          <Input type="password" value={key} onChange={(e) => setKey(e.target.value)} placeholder="API key (optional)" aria-label="Account API key" autoComplete="off" />
          {supportsLogin && (
            <label className="flex items-start gap-2 text-sm">
              <input type="checkbox" className="mt-0.5 size-4 accent-[var(--primary)]" checked={login} disabled={!!key.trim()} onChange={(e) => setLoginAfter(e.currentTarget.checked)} />
              <span>
                Log in after adding
                <span className="block text-[13px] text-fg-tertiary">{key.trim() ? 'The key is used; no login needed.' : 'Open the sign-in URL in a private window to choose a different account.'}</span>
              </span>
            </label>
          )}
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={!draft.ready || add.isPending}>
              Add account
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

/** A sub-heading inside the Providers section (177: Local servers, Custom providers). */
const SUB = 'mt-6 text-[13px] font-semibold'

/**
 * One list of model providers (162 D2/D9): the built-in providers (85 §0.9: Google, OpenCode Zen, OpenCode Go, OpenRouter,
 * keyed by the `google` / `opencode` / `opencode-go` / `openrouter` secret through the masked `set_secret` entry; the value
 * is never read back; the OAuth providers), each followed by its other accounts (`<kind>-<suffix>`, own key or login),
 * then the local model servers (177 U1), then the other custom OpenAI-compatible providers (key sent once
 * with `add_provider`, never echoed). A custom or local row expands to its models' limits (177 U2). A provider with a
 * login carries it on its row (188 A6); a login with no provider row gets a row of its own after the built-ins.
 */
function ProviderList() {
  const canQuery2 = useQuerySupport(["list_providers"])
  const canReset = useQuerySupport(['reset_provider_models'])
  const canRefreshAll = useQuerySupport(['refresh_all_models'])
  const canAddAccount = useQuerySupport(['add_account'])
  const api = useApi()
  const providers = useQuery({ enabled: canQuery2,
    queryKey: queryKeys.providers,
    queryFn: () => api.list_providers(),
  })
  const logins = useLogins(providers.data)
  const rows = orderProviders(providers.data)
  // Until the providers answer, every login would look unpaired.
  const paired = pairLogins(rows, providers.data ? (logins.list ?? []) : [])
  const custom = rows.filter((p) => !isBuiltinRow(p) && !p.local)
  const local = rows.filter((p) => !isBuiltinRow(p) && p.local)
  // A kind with other accounts, and those accounts: their logins get the private-window hint.
  const multi = new Set(rows.flatMap((p) => (p.account_of ? [p.name, p.account_of] : [])))
  // A provider change changes which models `list_models` may offer (85 §2).
  const keys = [queryKeys.providers, queryKeys.models]
  const [open, setOpen] = useState<string | null>(null)
  const [expanded, setExpanded] = useState<string | null>(null)
  const [value, setValue] = useState('')
  const store = useAction((v: { name: string; value: string }) => api.set_secret(v.name, v.value, builtinKeyNote(v.name)), {
    keys: [...keys, queryKeys.secrets],
    onSuccess: (s) => {
      setValue('')
      setOpen(null)
      toast.success(`Stored ${s.name}; the value is encrypted and never shown`)
    },
  })
  const refresh = useAction((name: string) => api.refresh_provider_models(name), {
    keys,
    onSuccess: (r) => toast.success(refreshedText(r)),
  })
  const reset = useAction((name: string) => api.reset_provider_models(name), {
    keys,
    onSuccess: (r) => toast.success(modelsText('Reset', r)),
  })
  const refreshAll = useAction(() => api.refresh_all_models(), {
    keys,
    onSuccess: (r) => toast.success(modelsText('Refreshed', r)),
  })
  const [form, setForm] = useState<CustomForm>({ name: '', url: '', key: '' })
  const add = useAction((v: CustomForm) => api.add_provider(v.name.trim(), v.url.trim(), v.key.trim() || null), {
    keys,
    onSuccess: (p) => {
      setForm({ name: '', url: '', key: '' })
      toast.success(`Added ${p.name}: ${p.models} models`)
    },
  })
  const remove = useAction((name: string) => api.remove_provider(name), { keys })
  const names = rows.map((p) => p.name)
  // The confirmation or form a menu item opened; mounted only while open.
  const [dialog, setDialog] = useState<{ kind: 'reset' | 'account' | 'remove'; name: string } | null>(null)
  const target = dialog && rows.find((p) => p.name === dialog.name)

  // The ⋯ menu of a row: every action it has but its primary one, Remove last behind a separator.
  const menu = (name: string, o: { primary: RowAction | null; refreshable: boolean; resettable: boolean; key: string | null; login: LoginInfo | undefined; account: boolean; removable: boolean }) => {
    const label = BUILTIN_LABEL[name] ?? name
    const items: ReactNode[] = []
    if (o.refreshable && o.primary !== 'refresh')
      items.push(
        <DropdownMenuItem key="refresh" disabled={refresh.isPending} onSelect={() => refresh.mutate(name)}>
          <RefreshCw className={refresh.isPending && refresh.variables === name ? 'animate-spin' : undefined} /> Refresh models
        </DropdownMenuItem>,
      )
    if (o.resettable)
      items.push(
        <DropdownMenuItem key="reset" aria-label={`Reset models of ${name}`} disabled={reset.isPending} onSelect={() => setDialog({ kind: 'reset', name })}>
          <RotateCcw /> Reset models…
        </DropdownMenuItem>,
      )
    if (o.key && o.primary !== 'key')
      items.push(
        <DropdownMenuItem key="key" onSelect={() => setOpen(name)}>
          {o.key}
        </DropdownMenuItem>,
      )
    const l = o.login
    if (l && o.primary !== 'login')
      items.push(
        <DropdownMenuItem key="login" disabled={logins.login.isPending || logins.logout.isPending} onSelect={() => (l.logged_in ? logins.logout.mutate(l.name) : logins.login.mutate(l.name))}>
          {l.logged_in ? 'Log out' : 'Log in'}
        </DropdownMenuItem>,
      )
    if (o.account)
      items.push(
        <DropdownMenuItem key="account" aria-label={`Add another ${label} account`} onSelect={() => setDialog({ kind: 'account', name })}>
          <UserPlus /> Add another account…
        </DropdownMenuItem>,
      )
    if (o.removable) {
      if (items.length > 0) items.push(<DropdownMenuSeparator key="sep" />)
      items.push(
        <DropdownMenuItem key="remove" variant="destructive" aria-label={`Remove ${name}`} disabled={remove.isPending} onSelect={() => setDialog({ kind: 'remove', name })}>
          <Trash2 /> Remove…
        </DropdownMenuItem>,
      )
    }
    return items
  }

  const row = (p: ProviderInfo) => {
    const l = paired.byProvider.get(p.name)
    const keyed = isBuiltinRow(p)
    // An engine with Reset models refreshes every built-in kind and account (a listing, or back to the catalog).
    const refreshable = p.refreshable || (canReset && keyed)
    // A keyless local server is as ready as a keyed one, a logged-in provider too.
    const ready = p.configured || p.local || !!l?.logged_in
    const primary = primaryAction({ ready, keyed, login: l, refreshable })
    const items = menu(p.name, {
      primary,
      refreshable,
      resettable: canReset && keyed,
      key: keyed ? (p.configured ? 'Replace key…' : 'Set key…') : null,
      login: l,
      account: canAddAccount && p.builtin && !p.account_of,
      removable: !p.builtin || !!p.account_of,
    })
    return (
      <Fragment key={p.name}>
        <ProviderRow
          id={p.name}
          on={ready}
          label={BUILTIN_LABEL[p.name] ?? p.name}
          tag={p.account_of ? accountLabel(p.account_of) : p.builtin ? 'built-in' : p.local ? 'local' : 'custom'}
          actions={
            <>
              {!keyed && (
                <Button size="xs" variant="ghost" aria-expanded={expanded === p.name} aria-label={`Model limits of ${p.name}`} onClick={() => setExpanded(expanded === p.name ? null : p.name)}>
                  <ChevronRight className={expanded === p.name ? 'rotate-90 transition-transform' : 'transition-transform'} /> Limits
                </Button>
              )}
              <PrimaryButton action={primary} name={p.name} logins={logins} refresh={refresh} onKey={() => setOpen(p.name)} />
              <RowMenu name={p.name} items={items} />
            </>
          }
          detail={
            <>
              {p.runtime && `${runtimeLabel(p.runtime)} · `}
              <span className="font-mono">{p.name}</span> · {p.models} models ·{' '}
              {!keyed ? (
                <span className="break-all font-mono">{p.base_url}</span>
              ) : p.configured ? (
                'key set'
              ) : (
                <>
                  no key — secret <span className="font-mono">{p.name}</span>
                </>
              )}
              <LoginSuffix l={l} logins={logins} hint={multi.has(p.name)} />
            </>
          }
        >
          {open === p.name && (
            <form
              className="mt-2 flex flex-wrap items-center gap-2"
              onSubmit={(e) => {
                e.preventDefault()
                if (value.trim()) store.mutate({ name: p.name, value: value.trim() })
              }}
            >
              <Input
                type="password"
                autoComplete="off"
                autoFocus
                className="h-8 min-w-48 max-w-sm flex-1"
                aria-label={`value of ${p.name}`}
                placeholder="Paste the key"
                value={value}
                onChange={(e) => setValue(e.target.value)}
              />
              <Button type="submit" size="sm" disabled={!value.trim() || store.isPending}>
                Store
              </Button>
              <Button type="button" size="sm" variant="ghost" onClick={() => setOpen(null)}>
                Cancel
              </Button>
            </form>
          )}
        </ProviderRow>
        {expanded === p.name && <ModelLimits provider={p.name} />}
      </Fragment>
    )
  }

  // 227: "Set on all machines…" pushes this engine's custom and local providers (`sync_providers`, never keys). Only from
  // the connected engine: `sync_providers` is not forwardable (it may carry keys).
  const source = useSettingsMachines()?.target
  const copyProviders = source?.connected
    ? copyField({
        id: 'providers',
        label: 'Providers',
        value: source.id,
        format: () => `${source.name}'s custom and local providers and favorites (no keys)`,
        plan: (from) => ({ kind: 'providers', from }),
      })
    : undefined
  return (
    <Section
      title="Providers"
      copy={copyProviders}
      actions={
        <>
          {canRefreshAll && (
            <Button size="sm" variant="outline" disabled={refreshAll.isPending} onClick={() => refreshAll.mutate()}>
              <RefreshCw className={refreshAll.isPending ? 'animate-spin' : undefined} /> Refresh all
            </Button>
          )}
          <CopyProviders />
        </>
      }
    >
      {rows.filter(isBuiltinRow).map(row)}
      {paired.alone.map((l) => {
        const primary = primaryAction({ ready: l.logged_in, keyed: false, login: l, refreshable: canReset })
        return (
          <ProviderRow
            key={l.name}
            id={l.name}
            on={l.logged_in}
            label={BUILTIN_LABEL[l.name] ?? l.name}
            tag="built-in"
            actions={
              <>
                <PrimaryButton action={primary} name={l.name} logins={logins} refresh={refresh} />
                <RowMenu name={l.name} items={menu(l.name, { primary, refreshable: canReset, resettable: canReset, key: null, login: l, account: false, removable: false })} />
              </>
            }
            detail={
              <>
                <span className="font-mono">{l.name}</span> · <LoginState l={l} logins={logins} />
              </>
            }
          />
        )
      })}
      <LocalServers names={names} empty={!!providers.data && local.length === 0}>
        {local.map(row)}
      </LocalServers>
      <h4 className={SUB}>Custom providers</h4>
      {custom.map(row)}
      {providers.data && custom.length === 0 && <Empty>No custom providers yet.</Empty>}
      <CustomProviderForm form={form} names={names} onChange={setForm} pending={add.isPending} onSubmit={() => add.mutate(form)} />
      {dialog?.kind === 'reset' && <ResetModels name={dialog.name} label={BUILTIN_LABEL[dialog.name] ?? dialog.name} reset={reset} onClose={() => setDialog(null)} />}
      {dialog?.kind === 'account' && target && (
        <AddAccount kind={target.name} supportsLogin={target.supports_login} names={names} onLogin={(n) => logins.login.mutate({ name: n, kind: target.name })} onClose={() => setDialog(null)} />
      )}
      {dialog?.kind === 'remove' && <RemoveProvider name={dialog.name} account={!!target?.account_of} remove={remove} onClose={() => setDialog(null)} />}
    </Section>
  )
}

const SYNC_STATUS: Record<ProviderSyncStatus, string> = { added: 'added', updated: 'updated', skipped: 'skipped', error: 'failed' }

/**
 * Copy providers to…: this engine's custom and local providers onto another mesh engine (`sync_providers`; the target
 * upserts them by name). Keys stay here unless asked: the vault replicates, so the target normally has them already.
 * Offline engines are listed but cannot be picked; the answer is one line per provider.
 */
export function CopyProviders() {
  const canSync = useQuerySupport(['sync_providers'])
  const api = useApi()
  const machines = machineRows(useMesh().data).filter((m): m is MachineRow & { id: string } => m.id !== null)
  const [open, setOpen] = useState(false)
  const [withKeys, setWithKeys] = useState(false)
  const [withFavorites, setWithFavorites] = useState(true)
  const [report, setReport] = useState<{ name: string; report: ProviderSyncReport } | null>(null)
  const copy = useAction((m: { id: string; name: string }) => api.sync_providers(m.id, null, withKeys, withFavorites), {
    onSuccess: (r, m) => setReport({ name: m.name, report: r }),
  })
  if (!canSync || machines.length === 0) return null
  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        setOpen(o)
        if (!o) setReport(null)
      }}
    >
      <PopoverTrigger asChild>
        <Button size="sm" variant="outline">
          <Copy /> Copy providers to…
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-[min(380px,calc(100vw-2rem))] space-y-3">
        {report ? (
          <>
            <p className="text-sm font-medium">{`Copied to ${report.name}`}</p>
            {report.report.results.length === 0 ? (
              <p className="text-sm text-fg-tertiary">No providers to copy.</p>
            ) : (
              <ul className="space-y-1 text-sm">
                {report.report.results.map((r) => (
                  <li key={r.name}>
                    <span className="font-mono">{r.name}</span> · <span className={r.status === 'error' ? 'text-destructive' : undefined}>{SYNC_STATUS[r.status]}</span>
                    {r.detail && <span className="block text-[13px] text-fg-tertiary">{r.detail}</span>}
                  </li>
                ))}
              </ul>
            )}
            <div className="flex justify-end">
              <Button size="sm" variant="ghost" onClick={() => setReport(null)}>
                Back
              </Button>
            </div>
          </>
        ) : (
          <>
            <p className="text-sm text-fg-secondary">Copy this engine's custom and local providers to another engine. Same-named providers there are replaced; others stay.</p>
            <div className="space-y-1">
              {machines.map((m) => (
                <Button key={m.id} variant="ghost" className="h-auto w-full justify-between py-1.5" disabled={!m.online || copy.isPending} onClick={() => copy.mutate({ id: m.id, name: m.name })}>
                  <span className="flex items-center gap-2">
                    <Dot on={m.online} />
                    {m.name}
                  </span>
                  <span className="text-[13px] text-fg-tertiary">{copy.isPending && copy.variables?.id === m.id ? 'Copying…' : m.status}</span>
                </Button>
              ))}
            </div>
            <label className="flex items-start gap-2 text-sm">
              <input type="checkbox" className="mt-0.5 size-4 accent-[var(--primary)]" checked={withKeys} onChange={(e) => setWithKeys(e.currentTarget.checked)} />
              <span>
                Include API keys
                <span className="block text-[13px] text-fg-tertiary">Keys normally reach every engine through the vault; send them only if the target lacks them.</span>
              </span>
            </label>
            <label className="flex items-start gap-2 text-sm">
              <input type="checkbox" className="mt-0.5 size-4 accent-[var(--primary)]" checked={withFavorites} onChange={(e) => setWithFavorites(e.currentTarget.checked)} />
              <span>
                Copy favorite models
                <span className="block text-[13px] text-fg-tertiary">Replaces the other engine's starred models with this engine's.</span>
              </span>
            </label>
          </>
        )}
      </PopoverContent>
    </Popover>
  )
}

/** 177 U1: Find running servers (`local_servers_probe`: the engine probes its own 127.0.0.1), the local provider rows, and Add local server. */
function LocalServers({ names, empty, children }: { names: string[]; empty: boolean; children: ReactNode }) {
  const canQuery3 = useQuerySupport(["local_servers_probe"])
  const api = useApi()
  const engine = useConnection((s) => s.info?.name) ?? 'this node'
  // A query, not a mutation: the rows stay through a re-probe and a failed one (R1-1). Fetched only on demand.
  const probe = useQuery({ queryKey: queryKeys.localServers, queryFn: () => api.local_servers_probe(), enabled: canQuery3 && (false), retry: false })
  const [form, setForm] = useState<LocalForm>(() => presetForm('ollama'))
  const add = useAction((f: LocalForm) => api.add_provider(...localAddArgs(f)), {
    keys: [queryKeys.providers, queryKeys.models],
    onSuccess: (p, f) => {
      setForm({ ...presetForm(f.runtime), name: '' })
      toast.success(`Added ${p.name}: ${p.models} models`)
      // The probe's `added_as` follows the new provider.
      if (probe.data) void probe.refetch()
    },
  })
  return (
    <>
      <div className="mt-6 flex items-center justify-between gap-4">
        <h4 className="text-[13px] font-semibold">Local servers</h4>
        <Button size="sm" variant="outline" disabled={probe.isFetching} onClick={() => void probe.refetch()}>
          <Radar className={probe.isFetching ? 'animate-pulse' : undefined} /> Find running servers
        </Button>
      </div>
      <ProbeStatus engine={engine} fetching={probe.isFetching} error={probe.error?.message ?? null} />
      {probe.data && (
        <ProbeRows
          servers={probe.data}
          names={names}
          engine={engine}
          onAdd={(s) => {
            setForm({ ...probeForm(s), name: freeName(probeForm(s).name, names) })
            document.getElementById(LOCAL_NAME_ID)?.focus()
          }}
        />
      )}
      {children}
      {empty && !probe.data && <Empty>{`No local servers yet. Find running servers looks on ${engine}.`}</Empty>}
      <LocalServerForm form={form} names={names} onChange={setForm} pending={add.isPending} onSubmit={() => add.mutate(form)} />
    </>
  )
}

/** The probe's live line: "Looking for servers on <engine>…" while it runs, the error of a failed one (the last rows stay). */
export function ProbeStatus({ engine, fetching, error }: { engine: string; fetching: boolean; error: string | null }) {
  const text = fetching ? `Looking for servers on ${engine}…` : error ? `Could not look for servers: ${error}` : ''
  return (
    <p role="status" className="text-[13px] text-fg-secondary empty:hidden">
      {text}
    </p>
  )
}

/** The probe's answer: one row per default port, Add (prefills the form) or "Added as <name>" while that provider exists. */
export function ProbeRows({ servers, names, engine, onAdd }: { servers: LocalServer[]; names: readonly string[]; engine: string; onAdd(s: LocalServer): void }) {
  if (servers.length === 0) return <Empty>{`Nothing answered on ${engine}.`}</Empty>
  return (
    <div role="group" className="mt-2 rounded-md border border-border-subtle px-3" aria-label="Local servers found">
      {servers.map((s) => (
        <Row
          key={s.base_url}
          label={
            <span className="flex items-center gap-2">
              <Dot on={s.reachable} />
              {runtimeLabel(s.runtime)}
            </span>
          }
          description={
            <>
              <span className="font-mono">{s.base_url}</span> · {probeState(s)}
            </>
          }
        >
          {/* The probe's `added_as` is as old as the probe; a provider removed since gets Add back. */}
          {s.added_as && names.includes(s.added_as) ? (
            <span className="text-sm text-fg-secondary">
              Added as <span className="font-mono">{s.added_as}</span>
            </span>
          ) : (
            <Button size="sm" variant="outline" aria-label={`Add ${runtimeLabel(s.runtime)} at ${s.base_url}`} onClick={() => onAdd(s)}>
              Add
            </Button>
          )}
        </Row>
      ))}
    </div>
  )
}

/** R1-3: adding under an existing name replaces that provider, and an empty key deletes its stored key. */
function ReplaceWarning({ name, names }: { name: string; names: readonly string[] }) {
  const n = name.trim()
  if (!names.includes(n)) return null
  return <p className="col-span-full text-[13px] text-warning">{`Replaces ${n}; an empty key removes its key.`}</p>
}

const LOCAL_NAME_ID = 'local-server-name'

/** Add local server: the runtime fills the name (a free one) and the default address, both editable; the key is optional. */
export function LocalServerForm({ form, names, onChange, onSubmit, pending }: { form: LocalForm; names: readonly string[]; onChange(f: LocalForm): void; onSubmit(): void; pending: boolean }) {
  const ready = !!(form.name.trim() && form.url.trim())
  return (
    <form
      className="mt-3 grid grid-cols-1 gap-2 max-lg:[&>*]:col-span-full lg:grid-cols-[12rem_1fr_auto]"
      aria-label="Add local server"
      onSubmit={(e) => {
        e.preventDefault()
        if (ready) onSubmit()
      }}
    >
      <Select
        value={form.runtime}
        onValueChange={(r) => {
          const next = presetForm(r as LocalForm['runtime'])
          onChange({ ...next, name: freeName(next.name, names), key: form.key })
        }}
      >
        <SelectTrigger aria-label="Local server runtime" className="w-full">
          <SelectValue>{runtimeLabel(form.runtime)}</SelectValue>
        </SelectTrigger>
        <SelectContent>
          {RUNTIMES.map((r) => (
            <SelectItem key={r.runtime} value={r.runtime}>
              {r.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Input id={LOCAL_NAME_ID} className="col-span-2" value={form.name} onChange={(e) => onChange({ ...form, name: e.target.value })} placeholder="Name" aria-label="Local server name" spellCheck={false} />
      <Input className="col-span-3 font-mono" value={form.url} onChange={(e) => onChange({ ...form, url: e.target.value })} placeholder="http://127.0.0.1:8080/v1/" aria-label="Local server address" spellCheck={false} />
      <Input
        type="password"
        className="col-span-2"
        value={form.key}
        onChange={(e) => onChange({ ...form, key: e.target.value })}
        placeholder="API key (optional)"
        aria-label="Local server API key"
        aria-describedby="local-server-key-help"
        autoComplete="off"
      />
      <Button type="submit" variant="outline" disabled={!ready || pending}>
        Add local server
      </Button>
      <p id="local-server-key-help" className="col-span-3 text-[13px] text-fg-secondary">
        Only if your server asks for one (omlx with key verification on does)
      </p>
      <ReplaceWarning name={form.name} names={names} />
    </form>
  )
}

export type CustomForm = { name: string; url: string; key: string }

/** Add custom provider (162): the key is required unless the address is local (177 U3, the engine's rule). */
export function CustomProviderForm({ form, names, onChange, onSubmit, pending }: { form: CustomForm; names: readonly string[]; onChange(f: CustomForm): void; onSubmit(): void; pending: boolean }) {
  const local = isLocalUrl(form.url)
  const ready = !!(form.name.trim() && form.url.trim() && (local || form.key.trim()))
  return (
    <form
      className="mt-4 grid grid-cols-1 gap-2 max-lg:[&>*]:col-span-full lg:grid-cols-[1fr_2fr_2fr_auto]"
      aria-label="Add custom provider"
      onSubmit={(e) => {
        e.preventDefault()
        if (ready) onSubmit()
      }}
    >
      <Input value={form.name} onChange={(e) => onChange({ ...form, name: e.target.value })} placeholder="Name" aria-label="Custom provider name" spellCheck={false} />
      <Input value={form.url} onChange={(e) => onChange({ ...form, url: e.target.value })} placeholder="https://host/v1/" aria-label="Custom provider base URL" spellCheck={false} />
      <Input
        type="password"
        value={form.key}
        onChange={(e) => onChange({ ...form, key: e.target.value })}
        placeholder={local ? 'API key (optional)' : 'API key'}
        aria-label="Custom provider API key"
        required={!local}
        autoComplete="off"
      />
      <Button type="submit" variant="outline" disabled={!ready || pending}>
        Add custom provider
      </Button>
      {local && (
        <p className="col-span-4 text-[13px] text-fg-secondary">
          Key optional: this is a local address (loopback, private, .local, .lan), where servers usually take no key; none is sent unless you set one.
        </p>
      )}
      <ReplaceWarning name={form.name} names={names} />
    </form>
  )
}

/** 177 U2: a provider's models with Context / Output fields; Save stores them (`set_model_limits`), Clear sets both back to unknown. */
export function ModelLimits({ provider }: { provider: string }) {
  const canQuery4 = useQuerySupport(["provider_models"])
  const api = useApi()
  const qc = useQueryClient()
  const key = queryKeys.providerModels(provider)
  const models = useQuery({ enabled: canQuery4, queryKey: key, queryFn: () => api.provider_models(provider) })
  const save = useAction((v: Limits) => api.set_model_limits(...limitsArgs(provider, v)), {
    // `list_models` carries the context window the pickers show.
    keys: [queryKeys.models],
    onSuccess: (m) => qc.setQueryData<ProviderModel[]>(key, (old) => old?.map((x) => (x.id === m.id ? m : x))),
  })
  return (
    <div className="border-b border-border-subtle pb-4" role="group" aria-label={`Model limits of ${provider}`}>
      {models.isError ? (
        <Empty>{`Could not list the models: ${models.error.message}`}</Empty>
      ) : !models.data ? (
        <Empty>Listing models…</Empty>
      ) : models.data.length === 0 ? (
        <Empty>No models listed yet; Refresh models asks the server.</Empty>
      ) : (
        <div className="grid gap-3 text-[13px] lg:grid-cols-[minmax(0,1fr)_13rem_6.5rem_auto] lg:items-center lg:gap-x-2 lg:gap-y-2">
          <span className="hidden text-fg-tertiary lg:block">Model</span>
          <span className="hidden text-fg-tertiary lg:block">Context (tokens)</span>
          <span className="hidden text-fg-tertiary lg:block">Output (tokens)</span>
          <span className="hidden lg:block" />
          {models.data.map((m) => (
            <LimitRow key={`${m.id}\n${m.context}\n${m.output}\n${m.source}`} m={m} save={save} />
          ))}
        </div>
      )}
    </div>
  )
}

/** One model's limits: a field is empty while unknown; Save sends what is typed (empty = `null`), Clear `null` for both. */
function LimitRow({ m, save }: { m: ProviderModel; save: Action<Limits, ProviderModel> }) {
  const [ctx, setCtx] = useState(m.context ? String(m.context) : '')
  const [out, setOut] = useState(m.output ? String(m.output) : '')
  const next = limitsSave(m, ctx, out)
  const busy = save.isPending && save.variables?.id === m.id
  // R1-6: Enter in either field saves, as the Save button would.
  const enter = (e: KeyboardEvent) => {
    if (e.key === 'Enter' && next && !busy) save.mutate(next)
  }
  return (
    <div data-model-limit="" className="grid min-w-0 grid-cols-2 items-center gap-2 rounded-[10px] border border-border-subtle p-3 lg:contents">
      <span className="flex min-w-0 flex-col max-lg:col-span-full">
        <span className="truncate font-mono" title={m.id}>
          {m.name}
        </span>
        <Badge variant="outline" className="mt-0.5 font-normal text-fg-secondary">
          {LIMIT_SOURCE[m.source]}
        </Badge>
      </span>
      <label className="min-w-0 lg:contents">
        <span className="mb-1 block text-xs text-fg-tertiary lg:hidden">Context (tokens)</span>
        <Input type="number" min={1} className="h-8 px-2 text-right text-[13px] md:text-[13px]" aria-label={`Context of ${m.id}`} placeholder={contextPlaceholder(m)} value={ctx} onChange={(e) => setCtx(e.target.value)} onKeyDown={enter} />
      </label>
      <label className="min-w-0 lg:contents">
        <span className="mb-1 block text-xs text-fg-tertiary lg:hidden">Output (tokens)</span>
        <Input type="number" min={1} className="h-8 px-2 text-right text-[13px] md:text-[13px]" aria-label={`Output of ${m.id}`} placeholder="unknown" value={out} onChange={(e) => setOut(e.target.value)} onKeyDown={enter} />
      </label>
      <span className="flex items-center gap-1">
        <Button size="xs" variant="outline" aria-label={`Save limits of ${m.id}`} disabled={!next || busy} onClick={() => next && save.mutate(next)}>
          Save
        </Button>
        <Button size="xs" variant="ghost" aria-label={`Clear limits of ${m.id}`} disabled={busy || (m.context === 0 && m.output === 0)} onClick={() => save.mutate({ id: m.id, context: null, output: null })}>
          Clear
        </Button>
      </span>
    </div>
  )
}

/** `Select` value of the default credential chain; profiles are `p:<name>` so no profile name can collide. */
const CHAIN = 'chain'

/** The AWS profile Bedrock signs with, engine-wide (the TUI's `/aws`); credentials never leave the engine. */
function Bedrock() {
  const canQuery5 = useQuerySupport(["list_aws_profiles"])
  const api = useApi()
  const engineName = useConnection((s) => s.info?.name)
  const aws = useQuery({ enabled: canQuery5,
    queryKey: queryKeys.awsProfiles,
    queryFn: () => api.list_aws_profiles(),
  })
  const set = useAction((profile: string | null) => api.set_aws_profile(profile), {
    keys: [queryKeys.awsProfiles, queryKeys.models],
    onSuccess: (r) => toast.success(r.selected ? `Bedrock uses profile ${r.selected}` : 'Bedrock uses the AWS default chain'),
  })
  const d = aws.data
  const stale = !!d?.selected && !d.profiles.includes(d.selected)
  // Something to pick, or a stale explicit choice to clear; otherwise the status line says it all.
  if (!canQuery5) return null
  const pick = !!d && (d.profiles.length > 0 || !!d.selected)

  return (
    <Section title="AWS Bedrock">
      <Row
        label="Profile"
        description={
          !d
            ? aws.error
              ? `Could not list profiles: ${aws.error.message}`
              : 'Listing profiles…'
            : stale
              ? `Profile ${d.selected} is selected but not found on ${engineName ?? 'the node'}; pick another or the default chain.`
              : d.selected
                ? `Every Bedrock model on ${engineName ?? 'this node'} signs with profile ${d.selected}.`
                : `Bedrock on ${engineName ?? 'this node'} uses a configured API key, otherwise the AWS default credential chain (${d.default_profile}). Select a profile to use its credentials from the next request.`
        }
      >
        {pick && (
          <Select
            value={d.selected ? `p:${d.selected}` : CHAIN}
            disabled={set.isPending}
            onValueChange={(v) => set.mutate(v === CHAIN ? null : v.slice(2))}
          >
            <SelectTrigger aria-label="AWS inference profile" className="max-w-64">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={CHAIN}>AWS default chain ({d.default_profile})</SelectItem>
              {d.profiles.map((p) => (
                <SelectItem key={p} value={`p:${p}`}>
                  {p}
                </SelectItem>
              ))}
              {stale && <SelectItem value={`p:${d.selected}`}>{d.selected} (not found)</SelectItem>}
            </SelectContent>
          </Select>
        )}
      </Row>
    </Section>
  )
}
