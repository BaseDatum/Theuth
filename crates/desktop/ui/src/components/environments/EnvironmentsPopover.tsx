import { Link, useNavigate } from '@tanstack/react-router'
import {
  Check,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  Clock,
  Layers,
  LogIn,
  Plus,
  Settings2,
  Shield,
} from 'lucide-react'
import { type ReactNode, useEffect, useMemo, useRef, useState } from 'react'
import { usePickedMachine } from '@/components/settings/machine-target'
import { Button } from '@/components/ui/button'
import { ResponsivePopover } from '@/components/ui/responsive-popover'
import { Switch } from '@/components/ui/switch'
import { useIsMobile } from '@/hooks/use-mobile'
import { usePointerCoarse } from '@/lib/mobile'
import { notify as toast } from '@/lib/notify'
import { cn } from '@/lib/utils'
import {
  formatEnvError,
  remotePressTooltip,
  useDraftEnvironments,
  useEnvironmentsList,
  useEnvironmentsSupport,
  useInvalidateEnvironments,
  useOptionalEnvironmentsApi,
  useRemoteMachineLabel,
  useSessionEnvironments,
  useSessionEnvironmentsSupport,
  useSessionOwnerEngine,
} from './api'
import { EnvColorDot, EnvFenceBadge, EnvRulesBadge, EnvSandboxedBadge, LoginStatusBadge } from './Badges'
import { formatAutoOffCountdown, summarizePrimitiveCounts } from './helpers'
import { NewFromParentDialog } from './NewFromParentDialog'
import { ToggleOffDialog, type ToggleOffPrompt } from './ToggleOffDialog'
import type { ToggleOffWhen } from './types'

/**
 * Shared desktop popover width/padding for Environments (360px, Liquid Glass safe:
 * never place `overflow-y-auto` or `overflow-hidden` on `PopoverContent`; the inner
 * body owns scrolling).
 */
export const ENVIRONMENTS_POPOVER_CLASS = 'w-[360px] p-0'

/**
 * Modal dialog actions launched from `EnvironmentsPanel` and hosted outside the
 * popover portal via `EnvironmentsDialogs` so closing the popover does not unmount them.
 */
export type EnvironmentsDialogAction =
  | { kind: 'new' }
  | { kind: 'toggle_off'; prompt: ToggleOffPrompt }

/**
 * `+` menu entry in `Composer.tsx` (232 §10 + mock §1).
 * Hidden automatically on engines that do not advertise `list_environments`.
 */
export function EnvironmentsMenuEntry({
  session,
  draftProject,
  targetEngine,
  onOpen,
}: {
  session: string | null
  draftProject?: string | null
  targetEngine?: string | null
  onOpen: () => void
}) {
  const supported = useEnvironmentsSupport()
  const sessionEnvs = useSessionEnvironments(session, supported && !!session)
  const draftEnvs = useDraftEnvironments(session, draftProject, targetEngine, supported && !session)
  if (!supported) return null
  const activeCount = session ? (sessionEnvs.data?.active.length ?? 0) : draftEnvs.activeNames.length
  return (
    <Button
      variant="ghost"
      data-environments-menu-entry=""
      className="w-full justify-start pointer-coarse:min-h-11"
      onClick={onOpen}
    >
      <Layers />
      <span>Environments</span>
      {activeCount > 0 ? (
        <span className="ml-auto flex items-center gap-0.5 text-xs text-fg-tertiary">
          {activeCount} on
          <ChevronRight className="size-3.5" />
        </span>
      ) : (
        <ChevronRight className="ml-auto" />
      )}
    </Button>
  )
}

/**
 * Sibling modal dialogs (`NewFromParentDialog` and `ToggleOffDialog`) mounted outside the
 * popover portal so closing the popover does not unmount an active creation or confirmation dialog.
 */
export function EnvironmentsDialogs({
  session,
  targetEngine,
  action,
  onClose,
}: {
  session: string | null
  targetEngine?: string | null
  action: EnvironmentsDialogAction | null
  onClose: () => void
}) {
  const navigate = useNavigate()
  const ownerEngine = useSessionOwnerEngine(session, targetEngine)
  const ownerLabel = useRemoteMachineLabel(ownerEngine)
  const sessionApi = useOptionalEnvironmentsApi()
  const invalidate = useInvalidateEnvironments()
  const [busy, setBusy] = useState(false)

  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  const confirmToggleOff = async (name: string, when: ToggleOffWhen) => {
    if (!session || !sessionApi) return
    setBusy(true)
    try {
      await sessionApi.set_session_environments(session, name, false, when)
      invalidate(name, session)
      onClose()
      if (when === 'after_jobs') {
        toast.info(`${name} will turn off after current jobs finish`)
      }
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setBusy(false)
    }
  }

  return (
    <>
      <NewFromParentDialog
        open={action?.kind === 'new'}
        engine={ownerEngine}
        onOpenChange={(open) => {
          if (!open && action?.kind === 'new') onClose()
        }}
        onCreated={(name) => {
          onClose()
          invalidate(name, session ?? undefined)
          selectOwnerMachine()
          void navigate({ to: '/vault/environments/$name', params: { name } })
        }}
      />

      <ToggleOffDialog
        prompt={action?.kind === 'toggle_off' ? action.prompt : null}
        busy={busy}
        onOpenChange={(open) => {
          if (!open && action?.kind === 'toggle_off') onClose()
        }}
        onConfirm={(when) => {
          if (action?.kind === 'toggle_off') {
            void confirmToggleOff(action.prompt.name, when)
          }
        }}
      />
    </>
  )
}

/**
 * 232 §10, §17.4 L5, §22: Environments popover body shared by Composer's `+` menu step
 * (`onBack` provided) and `EnvironmentsPopover` (anchored to chips bar triggers).
 * - Pins `available` environments (from `get_session_environments.available`) at the top as one-tap chips.
 * - Shows switches for all approved (non-archived) environments, prompting when `running_jobs[env] > 0`.
 * - Shows `pending_off` status, live auto-off timers with Extend, inline Sign in, Fence & Rules badges,
 *   per-machine owner routing, and a collapsed "Drafts (N)" footer.
 */
export function EnvironmentsPanel({
  session,
  draftProject,
  targetEngine,
  open,
  onClose,
  onBack,
  onDialogAction,
}: {
  session: string | null
  draftProject?: string | null
  targetEngine?: string | null
  open: boolean
  onClose: () => void
  /** When rendered as a sub-step inside Composer's `+` menu popover, renders a Back header row. */
  onBack?: () => void
  /** Delegate modal dialogs (`NewFromParentDialog`, `ToggleOffDialog`) to a host outside the popover portal. */
  onDialogAction?: (action: EnvironmentsDialogAction) => void
}) {
  const navigate = useNavigate()
  const isMobile = useIsMobile()
  const coarse = usePointerCoarse()
  const backRef = useRef<HTMLButtonElement>(null)
  const ownerEngine = useSessionOwnerEngine(session, targetEngine)
  const ownerLabel = useRemoteMachineLabel(ownerEngine)
  const isRemoteOwner = ownerEngine !== null
  const remoteTip = isRemoteOwner ? remotePressTooltip(ownerLabel) : undefined
  // Session-scoped RPCs (`get/set_session_environments`, `extend_session_environment`) run on the
  // connected engine's session API; machine-scoped RPCs (`list_environments`, login) target the owner engine (§25).
  const sessionApi = useOptionalEnvironmentsApi()
  const ownerApi = useOptionalEnvironmentsApi(ownerEngine)
  const invalidate = useInvalidateEnvironments()
  const canToggle = useSessionEnvironmentsSupport()
  const list = useEnvironmentsList(open, ownerEngine)
  const sessionEnvs = useSessionEnvironments(session, open && !!session)
  const draftEnvs = useDraftEnvironments(session, draftProject, targetEngine, open && !session)

  const [pendingName, setPendingName] = useState<string | null>(null)
  const [extendingName, setExtendingName] = useState<string | null>(null)
  const [signingInName, setSigningInName] = useState<string | null>(null)
  const [draftsOpen, setDraftsOpen] = useState(false)

  useEffect(() => {
    if (open && onBack && !isMobile && !coarse) {
      backRef.current?.focus()
    }
  }, [open, onBack, isMobile, coarse])
  const [localDialog, setLocalDialog] = useState<EnvironmentsDialogAction | null>(null)

  const activeList = sessionEnvs.data?.active ?? []
  const inheritedSet = new Set(sessionEnvs.data?.inherited ?? [])
  const pendingOffSet = new Set(sessionEnvs.data?.pending_off ?? [])
  const runningJobs = sessionEnvs.data?.running_jobs ?? {}
  const availableNames = session ? (sessionEnvs.data?.available ?? []) : draftEnvs.availableNames
  const activeMap = new Map(activeList.map((a) => [a.name, a]))
  const draftActiveSet = useMemo(() => new Set(draftEnvs.activeNames), [draftEnvs.activeNames])
  const isEnvOn = (name: string) => (session ? activeMap.has(name) : draftActiveSet.has(name))
  const isSwitchDisabled = (isBusy: boolean) => (session ? !canToggle || isBusy : isBusy)
  const hasTimed = activeList.some((a) => a.expires_at_ms !== null)

  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    if (!open || !hasTimed) return
    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [open, hasTimed])

  const all = list.data ?? []
  const isArchived = (e: (typeof all)[number]) => e.status === 'archived' || Boolean(e.archived)
  const approved = all.filter((e) => !isArchived(e) && e.status === 'approved')
  const drafts = all.filter((e) => !isArchived(e) && e.status === 'draft')
  const anyActiveSandboxed = session
    ? activeList.some((a) => a.guard === 'sandboxed' || a.guard === 'vm')
    : approved.some((e) => draftActiveSet.has(e.name) && (e.guard === 'sandboxed' || e.guard === 'vm'))

  // Pinned `available` environments from project/workspace defaults (§22).
  const availableEnvs = useMemo(() => {
    if (availableNames.length === 0) return []
    const byName = new Map(approved.map((e) => [e.name, e]))
    return availableNames
      .map((name) => byName.get(name))
      .filter((e): e is (typeof approved)[number] => e !== undefined)
  }, [availableNames, approved])

  const requestDialog = (action: EnvironmentsDialogAction) => {
    if (onDialogAction) {
      onDialogAction(action)
    } else {
      setLocalDialog(action)
    }
  }

  const performToggle = async (name: string, nextOn: boolean, when?: ToggleOffWhen) => {
    if (!session || !sessionApi) return
    setPendingName(name)
    try {
      await sessionApi.set_session_environments(session, name, nextOn, when)
      invalidate(name, session)
      if (!nextOn && when === 'after_jobs') {
        toast.info(`${name} will turn off after current jobs finish`)
      }
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setPendingName(null)
    }
  }

  const toggle = (name: string, title: string, nextOn: boolean) => {
    if (!session) {
      draftEnvs.toggleDraftEnv(name, nextOn)
      return
    }
    if (!nextOn) {
      const jobs = runningJobs[name] ?? 0
      if (jobs > 0) {
        requestDialog({ kind: 'toggle_off', prompt: { name, title, runningJobs: jobs } })
        return
      }
    }
    void performToggle(name, nextOn)
  }

  const extendAutoOff = async (name: string, title: string, minutes?: number) => {
    if (!session || !sessionApi) return
    if (isRemoteOwner) {
      toast.error(remoteTip!)
      return
    }
    setExtendingName(name)
    try {
      await sessionApi.extend_session_environment(session, name, minutes ?? null)
      invalidate(name, session)
      toast.success(`Extended auto-off for ${title || name}`)
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setExtendingName(null)
    }
  }

  const signIn = async (name: string, title: string) => {
    if (!ownerApi) return
    if (isRemoteOwner) {
      toast.error(remoteTip!)
      return
    }
    setSigningInName(name)
    try {
      const def = await ownerApi.get_environment(name)
      const logins = def.primitives.filter((p) => p.kind === 'login')
      if (logins.length === 0) {
        toast.error(`No sign-in flow configured for ${title || name}`)
        return
      }
      let targetLogin = logins[0]!.name
      try {
        const checked = await ownerApi.check_environment_logins(name)
        const expired = checked.logins.find((l) => l.state === 'expired')
        if (expired) targetLogin = expired.name
      } catch {
        // Fall back to first declared login
      }
      const outcome = await ownerApi.run_environment_login(name, targetLogin, session ?? undefined)
      invalidate(name, session ?? undefined)
      if (outcome.state === 'ok') {
        toast.success(`Signed in to ${title || name}`)
      } else if (outcome.device) {
        toast.info(`Open ${outcome.device.url} and enter code ${outcome.device.code}`)
      } else {
        toast.error(`Sign-in for ${title || name} did not complete (${outcome.state})`)
      }
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setSigningInName(null)
    }
  }

  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  const description = session
    ? 'Toggle approved access bundles for this chat. Changes take effect on the next tool call.'
    : 'Chosen environments switch on when you send the first message.'

  return (
    <>
      <div data-environments-popover="" className="flex min-h-0 flex-1 flex-col text-sm">
        <div className="shrink-0 border-b border-border-subtle px-3 py-2">
          {onBack ? (
            <div className="flex items-center gap-1">
              <Button
                ref={backRef}
                variant="ghost"
                size="sm"
                onClick={onBack}
                className="-ml-1.5 h-7 gap-1 px-1.5 text-xs font-medium text-fg-secondary hover:text-foreground pointer-coarse:min-h-11"
              >
                <ChevronLeft className="size-3.5" />
                <Layers className="size-3.5" />
                <span>Environments</span>
              </Button>
            </div>
          ) : (
            <div className="flex items-center gap-1.5 text-sm font-medium text-foreground">
              <Layers className="size-3.5 text-fg-secondary" />
              <span>Environments</span>
            </div>
          )}
          <p className="mt-0.5 text-[11px] leading-snug text-fg-tertiary">{description}</p>
        </div>

        <div
          data-environments-scroll=""
          className="flex min-h-0 max-h-[min(22rem,calc(var(--visible-band,100dvh)-14rem))] flex-1 flex-col gap-2.5 overflow-y-auto overscroll-contain p-3"
        >
          {list.isPending && <p className="py-3 text-xs text-fg-tertiary">Loading environments…</p>}
          {list.isError && <p className="py-2 text-xs text-danger">{list.error.message}</p>}

          {/* Pinned available environments as one-tap chips (§22) */}
          {availableEnvs.length > 0 && (
            <div
              data-available-envs=""
              className="flex flex-col gap-1.5 rounded-xl border border-border-subtle bg-layer-1/50 p-2.5"
            >
              <div className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
                Available (one-tap)
              </div>
              <div className="flex flex-wrap gap-1.5">
                {availableEnvs.map((env) => {
                  const isOn = isEnvOn(env.name)
                  const isBusy = pendingName === env.name
                  return (
                    <button
                      key={env.name}
                      type="button"
                      disabled={isSwitchDisabled(isBusy)}
                      onClick={() => toggle(env.name, env.title, !isOn)}
                      className={cn(
                        'inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium transition-colors disabled:opacity-50 pointer-coarse:min-h-9',
                        isOn
                          ? 'border-foreground/40 bg-foreground text-background'
                          : 'border-border-strong bg-layer-1 text-foreground hover:bg-layer-2',
                      )}
                    >
                      <EnvColorDot color={env.color} />
                      <span>{env.title}</span>
                      {isOn ? <Check className="size-3" /> : <Plus className="size-3 opacity-70" />}
                    </button>
                  )
                })}
              </div>
            </div>
          )}

          {!list.isPending && !list.isError && approved.length === 0 && (
            <div className="rounded-xl border border-border-subtle bg-layer-1/50 p-3 text-xs text-fg-secondary">
              No approved environments yet.
              {drafts.length > 0
                ? ' Approve a draft below or in Vault to make it available here.'
                : ' Create one in Vault › Environments, or ask an agent to draft one.'}
            </div>
          )}

          {approved.length > 0 && (
            <ul className="flex flex-col divide-y divide-border-subtle overflow-hidden rounded-xl border border-border-subtle bg-layer-1/40">
              {approved.map((env) => {
                const active = activeMap.get(env.name)
                const isOn = isEnvOn(env.name)
                const isBusy = pendingName === env.name
                const isSigningIn = signingInName === env.name
                const isAskAll = env.rules === 'ask_all'
                const isPendingOff = pendingOffSet.has(env.name)
                const needsLogin = Boolean(env.needs_login || active?.needs_login)
                return (
                  <li key={env.name} className="flex items-center gap-2.5 px-2.5 py-2">
                    <EnvColorDot color={env.color} className="size-2.5" />
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <Link
                          to="/vault/environments/$name"
                          params={{ name: env.name }}
                          onClick={() => {
                            selectOwnerMachine()
                            onClose()
                          }}
                          className="truncate text-[13px] font-medium text-foreground hover:underline"
                        >
                          {env.title}
                        </Link>
                        <EnvSandboxedBadge guard={active?.guard ?? env.guard} />
                        <EnvRulesBadge rules={env.rules} />
                        <EnvFenceBadge fence={env.fence} />
                        {needsLogin && <LoginStatusBadge state="expired" />}
                      </div>
                      <div className="mt-0.5 truncate text-[11px] text-fg-tertiary">
                        {summarizePrimitiveCounts(env.primitive_counts)}
                        {inheritedSet.has(env.name) ? ' · inherited' : ''}
                      </div>
                      {needsLogin && (
                        <div className="mt-1 flex items-center gap-1.5">
                          <button
                            type="button"
                            data-env-sign-in={env.name}
                            disabled={isSigningIn || isBusy || isRemoteOwner || !ownerApi}
                            title={remoteTip}
                            onClick={() => void signIn(env.name, env.title)}
                            className="inline-flex items-center gap-1 rounded-full bg-amber-600/20 px-2 py-0.5 text-[11px] font-semibold text-amber-950 transition-colors hover:bg-amber-600/30 disabled:opacity-50 dark:bg-amber-500/25 dark:text-amber-100 dark:hover:bg-amber-500/35 pointer-coarse:min-h-8"
                          >
                            <LogIn className="size-2.5" />
                            {isSigningIn ? 'Signing in…' : 'Sign in'}
                          </button>
                        </div>
                      )}
                      {isPendingOff && (
                        <div className="mt-1 inline-flex items-center gap-1 text-[11px] font-medium text-warning">
                          <Clock className="size-3" />
                          turning off after current job
                        </div>
                      )}
                      {active?.expires_at_ms != null && (
                        <div
                          data-env-auto-off-row=""
                          className={cn(
                            'mt-1 flex items-center gap-1.5 text-[11px] font-medium tabular-nums',
                            isAskAll ? 'text-orange-700 dark:text-orange-300' : 'text-fg-secondary',
                          )}
                        >
                          <Clock className="size-3 shrink-0" />
                          <span>auto-off in {formatAutoOffCountdown(active.expires_at_ms, now)}</span>
                          <button
                            type="button"
                            data-env-extend={env.name}
                            disabled={!session || extendingName === env.name || isBusy || isRemoteOwner}
                            title={remoteTip}
                            onClick={() => void extendAutoOff(env.name, env.title)}
                            className="rounded px-1.5 py-0.5 text-[11px] font-semibold underline decoration-current/40 underline-offset-2 transition-colors hover:bg-layer-2 hover:decoration-current disabled:opacity-50 pointer-coarse:min-h-8"
                          >
                            {extendingName === env.name ? 'Extending…' : 'Extend'}
                          </button>
                        </div>
                      )}
                    </div>
                    <div className="flex shrink-0 items-center justify-center pointer-coarse:min-h-11 pointer-coarse:min-w-11">
                      <Switch
                        size={coarse ? 'default' : 'sm'}
                        aria-label={`Toggle ${env.title}`}
                        checked={isOn}
                        disabled={isSwitchDisabled(isBusy)}
                        onCheckedChange={(checked) => toggle(env.name, env.title, checked)}
                        className={cn(isOn && isAskAll && 'data-[state=checked]:bg-orange-600')}
                      />
                    </div>
                  </li>
                )
              })}
            </ul>
          )}

          {/* Collapsed Drafts (N) footer per §10 */}
          {drafts.length > 0 && (
            <div className="rounded-xl border border-border-subtle bg-layer-1/30">
              <button
                type="button"
                aria-expanded={draftsOpen}
                onClick={() => setDraftsOpen((v) => !v)}
                className="flex w-full items-center gap-2 px-2.5 py-2 text-xs font-medium text-fg-secondary hover:text-foreground pointer-coarse:min-h-11"
              >
                {draftsOpen ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                <span>Drafts ({drafts.length})</span>
                <span className="ml-auto text-[11px] text-fg-tertiary">approve to toggle</span>
              </button>
              {draftsOpen && (
                <ul className="divide-y divide-border-subtle border-t border-border-subtle">
                  {drafts.map((d) => (
                    <li key={d.name}>
                      <Link
                        to="/vault/environments/$name"
                        params={{ name: d.name }}
                        onClick={() => {
                          selectOwnerMachine()
                          onClose()
                        }}
                        className="flex items-center gap-2 px-2.5 py-2 text-xs hover:bg-layer-2/60 pointer-coarse:min-h-11"
                      >
                        <EnvColorDot color={d.color} />
                        <span className="min-w-0 flex-1 truncate font-medium text-foreground">{d.title}</span>
                        <EnvSandboxedBadge guard={d.guard} />
                        <EnvRulesBadge rules={d.rules} />
                        <EnvFenceBadge fence={d.fence} />
                        <ChevronRight className="size-3.5 text-fg-tertiary" />
                      </Link>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>

        {anyActiveSandboxed && (
          <div
            data-environments-confined-footnote=""
            className="flex shrink-0 items-center gap-1.5 border-t border-border-subtle bg-info-bg/40 px-3 py-1.5 text-[11px] text-fg-secondary"
          >
            <Shield className="size-3 shrink-0 text-info" />
            <span>This chat is confined to its environments.</span>
          </div>
        )}

        <div className="flex shrink-0 items-center justify-between gap-1.5 border-t border-border-subtle px-2.5 py-2">
          <div className="flex items-center gap-1">
            <Button
              size="sm"
              variant="outline"
              data-environments-popover-new=""
              className="h-7 px-2 text-xs pointer-coarse:min-h-10"
              onClick={() => requestDialog({ kind: 'new' })}
            >
              <Plus className="size-3.5" /> New
            </Button>
            <Button
              size="sm"
              variant="ghost"
              className="h-7 px-2 text-xs pointer-coarse:min-h-10"
              onClick={() => {
                selectOwnerMachine()
                onClose()
                void navigate({ to: '/vault/environments' })
              }}
            >
              <Settings2 className="size-3.5" /> Manage
            </Button>
          </div>
          <Button
            size="sm"
            variant="ghost"
            className="h-7 px-2 text-xs pointer-coarse:min-h-10"
            onClick={onClose}
          >
            Done
          </Button>
        </div>
      </div>

      {!onDialogAction && (
        <EnvironmentsDialogs
          session={session}
          targetEngine={targetEngine}
          action={localDialog}
          onClose={() => setLocalDialog(null)}
        />
      )}
    </>
  )
}

/**
 * Anchored Environments popover (`ResponsivePopover`: Liquid Glass Radix Popover on desktop,
 * keyboard-aware bottom sheet on narrow mobile screens). Mounts `NewFromParentDialog` and
 * `ToggleOffDialog` outside the popover portal so modal actions survive popover close.
 */
export function EnvironmentsPopover({
  session,
  draftProject,
  targetEngine,
  open: controlledOpen,
  onOpenChange: controlledOnOpenChange,
  trigger,
  side = 'top',
  align = 'start',
}: {
  session: string | null
  draftProject?: string | null
  targetEngine?: string | null
  open?: boolean
  onOpenChange?: (open: boolean) => void
  /** Control that anchors and toggles the popover (e.g. chips bar "Pick another" button). */
  trigger?: ReactNode
  side?: 'top' | 'right' | 'bottom' | 'left'
  align?: 'start' | 'center' | 'end'
}) {
  const [uncontrolledOpen, setUncontrolledOpen] = useState(false)
  const [dialogAction, setDialogAction] = useState<EnvironmentsDialogAction | null>(null)
  const open = controlledOpen ?? uncontrolledOpen
  const setOpen = (next: boolean) => {
    if (controlledOpen === undefined) setUncontrolledOpen(next)
    controlledOnOpenChange?.(next)
  }
  const fallbackTrigger = (
    <button type="button" className="sr-only" aria-label="Environments" />
  )

  return (
    <>
      <ResponsivePopover
        open={open}
        onOpenChange={setOpen}
        side={side}
        align={align}
        title="Environments"
        popoverClassName={ENVIRONMENTS_POPOVER_CLASS}
        sheetBodyClassName="flex flex-col overflow-hidden p-0"
        trigger={trigger ?? fallbackTrigger}
      >
        <EnvironmentsPanel
          session={session}
          draftProject={draftProject}
          targetEngine={targetEngine}
          open={open}
          onClose={() => setOpen(false)}
          onDialogAction={(action) => {
            setOpen(false)
            setDialogAction(action)
          }}
        />
      </ResponsivePopover>
      <EnvironmentsDialogs
        session={session}
        targetEngine={targetEngine}
        action={dialogAction}
        onClose={() => setDialogAction(null)}
      />
    </>
  )
}
