import { Link, useNavigate } from '@tanstack/react-router'
import {
  ArchiveRestore,
  ChevronDown,
  Clock,
  KeyRound,
  Layers,
  LogIn,
  PauseCircle,
  Settings2,
  X,
} from 'lucide-react'
import { useEffect, useState } from 'react'
import { usePickedMachine } from '@/components/settings/machine-target'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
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
  useSessionOwnerEngine,
} from './api'
import {
  ASK_ALL_CHIP_CLASS,
  EnvColorDot,
  EnvSandboxedBadge,
  NEEDS_LOGIN_CHIP_CLASS,
  PAUSED_CHIP_CLASS,
} from './Badges'
import { EnvironmentsPopover } from './EnvironmentsPopover'
import { FENCE_META, MACHINE_ENV_NAME, getEnvChipState, resolveFence } from './helpers'
import { ToggleOffDialog, type ToggleOffPrompt } from './ToggleOffDialog'
import type { ActiveEnvSummary, EnvironmentSummary, ToggleOffWhen } from './types'

/**
 * 232 §10, §16.3, §17.3 A3, §17.4 L5, §21.3: Compact chips above the composer for active environments on `session`.
 * - Color dot, title (links to detail view), optional live `auto_off` countdown, login remaining-time,
 *   `pending_off` indicator, and `×` to turn off (prompts when `running_jobs[env] > 0`).
 * - Paused chip when `ActiveEnvSummary.paused`: shows "Re-activate" and "Pick another" buttons.
 * - Amber styling + inline **Sign in** button when `needs_login` or login credentials expired.
 * - Orange warning styling (`ASK_ALL_CHIP_CLASS`) for `ask_all` environments.
 */
export function EnvChipsBar({
  session,
  active,
  inherited,
  targetEngine,
  onToggleOff,
  className,
}: {
  session: string | null
  active: readonly ActiveEnvSummary[]
  inherited?: readonly string[]
  targetEngine?: string | null
  /** In draft mode (`session === null`), turning off a chip removes it from the draft instead of calling the session RPC. */
  onToggleOff?: (name: string) => void
  className?: string
}) {
  const navigate = useNavigate()
  const ownerEngine = useSessionOwnerEngine(session, targetEngine)
  const ownerLabel = useRemoteMachineLabel(ownerEngine)
  const isRemoteOwner = ownerEngine !== null
  const remoteTip = isRemoteOwner ? remotePressTooltip(ownerLabel) : undefined
  const sessionApi = useOptionalEnvironmentsApi()
  const ownerApi = useOptionalEnvironmentsApi(ownerEngine)
  const invalidate = useInvalidateEnvironments()
  const sessionState = useSessionEnvironments(session, !!session)

  const [turningOff, setTurningOff] = useState<string | null>(null)
  const [extending, setExtending] = useState<string | null>(null)
  const [signingIn, setSigningIn] = useState<string | null>(null)
  const [reactivating, setReactivating] = useState<string | null>(null)
  const [toggleOffPrompt, setToggleOffPrompt] = useState<ToggleOffPrompt | null>(null)

  const hasTimed = active.some((e) => e.expires_at_ms !== null || e.login_expires_at_ms != null)
  const [now, setNow] = useState(Date.now)

  useEffect(() => {
    if (!hasTimed) return
    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [hasTimed])

  if (active.length === 0) return null

  const inheritedSet = new Set(inherited ?? [])
  const pendingOffSet = new Set(sessionState.data?.pending_off ?? [])
  const runningJobs = sessionState.data?.running_jobs ?? {}

  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  const performDeactivate = async (name: string, when?: ToggleOffWhen) => {
    if (!session || !sessionApi) return
    setTurningOff(name)
    try {
      await sessionApi.set_session_environments(session, name, false, when)
      invalidate(name, session)
      setToggleOffPrompt(null)
      if (when === 'after_jobs') {
        toast.info(`${name} will turn off after current jobs finish`)
      }
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setTurningOff(null)
    }
  }

  const requestDeactivate = (env: ActiveEnvSummary) => {
    if (!session) {
      onToggleOff?.(env.name)
      return
    }
    const jobs = runningJobs[env.name] ?? 0
    if (jobs > 0) {
      setToggleOffPrompt({
        name: env.name,
        title: env.title || env.name,
        runningJobs: jobs,
      })
      return
    }
    void performDeactivate(env.name)
  }

  const reactivate = async (env: ActiveEnvSummary) => {
    if (!session || !ownerApi) return
    if (isRemoteOwner) {
      toast.error(remoteTip!)
      return
    }
    setReactivating(env.name)
    try {
      await ownerApi.unarchive_environment(env.name)
      invalidate(env.name, session)
      toast.success(`Re-activated ${env.title || env.name}`)
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setReactivating(null)
    }
  }

  const extendAutoOff = async (env: ActiveEnvSummary, minutes?: number) => {
    if (!session || !sessionApi) return
    if (isRemoteOwner) {
      toast.error(remoteTip!)
      return
    }
    setExtending(env.name)
    try {
      await sessionApi.extend_session_environment(session, env.name, minutes ?? null)
      invalidate(env.name, session)
      toast.success(`Extended auto-off for ${env.title || env.name}`)
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setExtending(null)
    }
  }

  const signIn = async (env: ActiveEnvSummary) => {
    if (!ownerApi) return
    if (isRemoteOwner) {
      toast.error(remoteTip!)
      return
    }
    setSigningIn(env.name)
    try {
      const def = await ownerApi.get_environment(env.name)
      const logins = def.primitives.filter((p) => p.kind === 'login')
      if (logins.length === 0) {
        toast.error(`No sign-in flow configured for ${env.title || env.name}`)
        return
      }
      let targetLogin = logins[0]!.name
      try {
        const checked = await ownerApi.check_environment_logins(env.name)
        const expired = checked.logins.find((l) => l.state === 'expired')
        if (expired) targetLogin = expired.name
      } catch {
        // Fall back to first declared login
      }
      const outcome = await ownerApi.run_environment_login(env.name, targetLogin, session ?? undefined)
      invalidate(env.name, session ?? undefined)
      if (outcome.state === 'ok') {
        toast.success(`Signed in to ${env.title || env.name}`)
      } else if (outcome.device) {
        toast.info(`Open ${outcome.device.url} and enter code ${outcome.device.code}`)
      } else {
        toast.error(`Sign-in for ${env.title || env.name} did not complete (${outcome.state})`)
      }
    } catch (e) {
      toast.error(formatEnvError(e, ownerLabel))
    } finally {
      setSigningIn(null)
    }
  }

  const isDraft = session === null

  return (
    <>
      <div
        data-env-chips=""
        className={cn(
          'mx-auto flex w-full max-w-[768px] shrink-0 flex-wrap items-center gap-1.5 px-4 pb-1 text-xs',
          className,
        )}
      >
        {active.map((env) => {
          const isPendingOff = pendingOffSet.has(env.name)
          const chip = getEnvChipState(env, now, { pendingOff: isPendingOff })
          const paused = chip.variant === 'paused'
          const askAll = chip.variant === 'ask_all'
          const amber = chip.variant === 'needs_login'
          const busy = turningOff === env.name
          const isSigningIn = signingIn === env.name
          const isReactivating = reactivating === env.name
          const isInherited = inheritedSet.has(env.name)
          const fence = resolveFence(env.fence)

          return (
            <span
              key={env.name}
              data-env-chip-variant={chip.variant}
              data-env-chip-pending={isDraft ? 'true' : undefined}
              data-env-pending-off={chip.pendingOff ? 'true' : undefined}
              title={[
                env.title,
                isDraft ? 'switches on when you send the first message' : null,
                env.guard === 'sandboxed' ? 'Sandboxed' : null,
                env.rules !== 'normal' ? env.rules.replace('_', ' ') : null,
                FENCE_META[fence].shortLabel,
                isInherited ? 'inherited from parent session' : null,
                paused ? 'paused — environment archived or deleted' : null,
                chip.pendingOff ? 'turning off after current job' : null,
                chip.autoOffLabel ? `auto-off in ${chip.autoOffLabel}` : null,
                chip.loginExpiresLabel ? `credentials: ${chip.loginExpiresLabel}` : null,
                chip.needsLogin ? 'sign-in required' : null,
              ]
                .filter(Boolean)
                .join(' · ')}
              className={cn(
                'inline-flex items-center gap-1.5 rounded-full border py-0.5 pr-1.5 pl-2 text-xs font-medium transition-colors',
                isDraft && 'border-dashed',
                paused
                  ? PAUSED_CHIP_CLASS
                  : amber
                    ? NEEDS_LOGIN_CHIP_CLASS
                    : askAll
                      ? ASK_ALL_CHIP_CLASS
                      : 'border-border-subtle bg-layer-1 text-foreground hover:bg-layer-2/70',
                busy && 'opacity-60',
              )}
            >
              {paused ? <PauseCircle className="size-3 shrink-0" /> : <EnvColorDot color={env.color} />}
              <Link
                to="/vault/environments/$name"
                params={{ name: env.name }}
                onClick={selectOwnerMachine}
                className="max-w-[160px] truncate hover:underline"
              >
                {env.title || env.name}
              </Link>

              {!paused && env.name !== MACHINE_ENV_NAME && <EnvSandboxedBadge guard={env.guard} compact />}

              {paused && (
                <>
                  <span className="text-[11px] font-normal opacity-90">paused</span>
                  <button
                    type="button"
                    disabled={isReactivating || busy || isRemoteOwner}
                    title={remoteTip}
                    onClick={() => void reactivate(env)}
                    className="inline-flex items-center gap-1 rounded-full bg-danger/15 px-1.5 py-0.5 text-[11px] font-semibold text-danger transition-colors hover:bg-danger/25 disabled:opacity-50"
                  >
                    <ArchiveRestore className="size-2.5" />
                    {isReactivating ? 'Re-activating…' : 'Re-activate'}
                  </button>
                  <EnvironmentsPopover
                    session={session}
                    side="top"
                    align="start"
                    trigger={
                      <button
                        type="button"
                        disabled={busy}
                        data-env-pick-another={env.name}
                        className="inline-flex items-center gap-1 rounded-full border border-danger-border/60 bg-layer-1/80 px-1.5 py-0.5 text-[11px] font-medium text-foreground transition-colors hover:bg-layer-2 disabled:opacity-50 pointer-coarse:min-h-9"
                      >
                        <Layers className="size-2.5" />
                        Pick another
                      </button>
                    }
                  />
                </>
              )}

              {!paused && chip.pendingOff && (
                <span className="inline-flex items-center gap-0.5 rounded-full bg-layer-2/80 px-1.5 py-0.5 text-[10px] font-medium text-fg-secondary">
                  <Clock className="size-2.5" />
                  pending off
                </span>
              )}

              {!paused && chip.loginExpiresLabel && !chip.needsLogin && (
                <span
                  className={cn(
                    'inline-flex items-center gap-0.5 font-normal tabular-nums',
                    chip.loginExpiringSoon
                      ? 'text-amber-700 dark:text-amber-300'
                      : askAll
                        ? 'text-orange-700/80 dark:text-orange-300/80'
                        : 'text-fg-tertiary',
                  )}
                >
                  <KeyRound className="size-2.5" />
                  {chip.loginExpiresLabel}
                </span>
              )}

              {!paused && chip.autoOffLabel && (
                <span
                  className={cn(
                    'font-normal tabular-nums',
                    amber
                      ? 'text-amber-800/80 dark:text-amber-300/80'
                      : askAll
                        ? 'text-orange-700/80 dark:text-orange-300/80'
                        : 'text-fg-tertiary',
                  )}
                >
                  {chip.autoOffLabel}
                </span>
              )}

              {chip.showSignIn && (
                <button
                  type="button"
                  disabled={isSigningIn || busy || isRemoteOwner}
                  title={remoteTip}
                  onClick={() => void signIn(env)}
                  className="inline-flex items-center gap-1 rounded-full bg-amber-600/20 px-1.5 py-0.5 text-[11px] font-semibold text-amber-950 transition-colors hover:bg-amber-600/30 disabled:opacity-50 dark:bg-amber-500/25 dark:text-amber-100 dark:hover:bg-amber-500/35"
                >
                  <LogIn className="size-2.5" />
                  {isSigningIn ? 'Signing in…' : 'Sign in'}
                </button>
              )}

              {!paused && (
                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <button
                      type="button"
                      disabled={busy || extending === env.name}
                      data-env-chip-menu={env.name}
                      aria-label={`Actions for ${env.title || env.name}`}
                      className={cn(
                        'inline-flex size-4 items-center justify-center rounded-full transition-colors',
                        amber
                          ? 'text-amber-800/80 hover:bg-amber-500/25 hover:text-amber-950 dark:text-amber-300/80 dark:hover:text-amber-100'
                          : askAll
                            ? 'text-orange-700/80 hover:bg-orange-500/20 hover:text-orange-900 dark:text-orange-300/80 dark:hover:text-orange-100'
                            : 'text-fg-tertiary hover:bg-layer-3 hover:text-foreground',
                      )}
                    >
                      <ChevronDown className="size-3" />
                    </button>
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="end" className="min-w-[160px]">
                    {env.expires_at_ms != null && (
                      <>
                        <DropdownMenuItem
                          data-env-chip-extend={env.name}
                          disabled={extending === env.name || isRemoteOwner}
                          title={remoteTip}
                          onSelect={() => void extendAutoOff(env)}
                        >
                          <Clock className="size-3.5" />
                          <span>Extend</span>
                        </DropdownMenuItem>
                        <DropdownMenuSeparator />
                      </>
                    )}
                    <DropdownMenuItem
                      onSelect={() => {
                        selectOwnerMachine()
                        void navigate({
                          to: '/vault/environments/$name',
                          params: { name: env.name },
                        })
                      }}
                    >
                      <Settings2 className="size-3.5" />
                      <span>Settings</span>
                    </DropdownMenuItem>
                    <DropdownMenuItem onSelect={() => requestDeactivate(env)}>
                      <X className="size-3.5" />
                      <span>Turn off</span>
                    </DropdownMenuItem>
                  </DropdownMenuContent>
                </DropdownMenu>
              )}

              <button
                type="button"
                disabled={busy}
                aria-label={`Turn off ${env.title || env.name}`}
                onClick={() => requestDeactivate(env)}
                className={cn(
                  'ml-0.5 inline-flex size-4 items-center justify-center rounded-full transition-colors',
                  paused
                    ? 'text-danger/80 hover:bg-danger/20 hover:text-danger'
                    : amber
                      ? 'text-amber-800/80 hover:bg-amber-500/25 hover:text-amber-950 dark:text-amber-300/80 dark:hover:text-amber-100'
                      : askAll
                        ? 'text-orange-700/80 hover:bg-orange-500/20 hover:text-orange-900 dark:text-orange-300/80 dark:hover:text-orange-100'
                        : 'text-fg-tertiary hover:bg-layer-3 hover:text-foreground',
                )}
              >
                <X className="size-3" />
              </button>
            </span>
          )
        })}
      </div>

      <ToggleOffDialog
        prompt={toggleOffPrompt}
        busy={turningOff !== null}
        onOpenChange={(open) => !open && setToggleOffPrompt(null)}
        onConfirm={(when) => {
          if (toggleOffPrompt) void performDeactivate(toggleOffPrompt.name, when)
        }}
      />
    </>
  )
}

/** Pending environment chips above a new-chat composer (`session === null`). */
export function DraftEnvChipsBar({
  draftProject,
  targetEngine,
}: {
  draftProject?: string | null
  targetEngine?: string | null
}) {
  const supported = useEnvironmentsSupport()
  const ownerEngine = useSessionOwnerEngine(null, targetEngine)
  const { activeNames, toggleDraftEnv } = useDraftEnvironments(null, draftProject, targetEngine, supported)
  const list = useEnvironmentsList(supported && activeNames.length > 0, ownerEngine)
  if (!supported || activeNames.length === 0) return null
  const byName = new Map((list.data ?? []).map((e) => [e.name, e]))
  const active: ActiveEnvSummary[] = activeNames.map((name) => {
    const env: EnvironmentSummary | undefined = byName.get(name)
    return {
      name,
      title: env?.title || name,
      parent: env?.parent,
      color: env?.color ?? 'neutral',
      rules: env?.rules ?? 'normal',
      fence: env?.fence,
      guard: env?.guard ?? (name === MACHINE_ENV_NAME ? 'off' : 'sandboxed'),
      expires_at_ms: null,
      needs_login: env?.needs_login,
    }
  })
  return (
    <EnvChipsBar
      session={null}
      active={active}
      targetEngine={targetEngine}
      className="px-0 pb-1.5"
      onToggleOff={(name) => toggleDraftEnv(name, false)}
    />
  )
}
