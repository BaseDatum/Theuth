import { Link, useNavigate } from '@tanstack/react-router'
import { Check, ChevronDown, ChevronRight, Clock, Layers, Plus, Settings2 } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { usePickedMachine } from '@/components/settings/machine-target'
import { Button } from '@/components/ui/button'
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from '@/components/ui/sheet'
import { Switch } from '@/components/ui/switch'
import { notify as toast } from '@/lib/notify'
import { cn } from '@/lib/utils'
import {
  formatEnvError,
  remotePressTooltip,
  useEnvironmentsList,
  useEnvironmentsSupport,
  useInvalidateEnvironments,
  useOptionalEnvironmentsApi,
  useRemoteMachineLabel,
  useSessionEnvironments,
  useSessionEnvironmentsSupport,
  useSessionOwnerEngine,
} from './api'
import { EnvColorDot, EnvFenceBadge, EnvRulesBadge, LoginStatusBadge } from './Badges'
import { formatAutoOffCountdown, summarizePrimitiveCounts } from './helpers'
import { NewFromParentDialog } from './NewFromParentDialog'
import { ToggleOffDialog, type ToggleOffPrompt } from './ToggleOffDialog'
import type { ToggleOffWhen } from './types'

/**
 * `+` menu entry in `Composer.tsx` (232 §10 + mock §1).
 * Hidden automatically on engines that do not advertise `list_environments`.
 */
export function EnvironmentsMenuEntry({
  session,
  onOpen,
}: {
  session: string | null
  onOpen: () => void
}) {
  const supported = useEnvironmentsSupport()
  const sessionEnvs = useSessionEnvironments(session, supported && !!session)
  if (!supported) return null
  const activeCount = sessionEnvs.data?.active.length ?? 0
  return (
    <Button variant="ghost" className="w-full justify-start" onClick={onOpen}>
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
 * 232 §10, §17.4 L5, §22: Environments toggle sheet opened from Composer `+` → Environments.
 * - Pins `available` environments (from `get_session_environments.available`) at the top as one-tap chips.
 * - Shows switches for all approved (non-archived) environments, prompting when `running_jobs[env] > 0`.
 * - Shows `pending_off` status, live auto-off timers, Fence & Rules badges, and a collapsed "Drafts (N)" footer.
 */
export function EnvironmentsSheet({
  session,
  targetEngine,
  open,
  onOpenChange,
}: {
  session: string | null
  targetEngine?: string | null
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const navigate = useNavigate()
  const ownerEngine = useSessionOwnerEngine(session, targetEngine)
  const ownerLabel = useRemoteMachineLabel(ownerEngine)
  const isRemoteOwner = ownerEngine !== null
  const remoteTip = isRemoteOwner ? remotePressTooltip(ownerLabel) : undefined
  // Session-scoped RPCs (`get/set_session_environments`, `extend_session_environment`) run on the
  // connected engine's session API; machine-scoped RPCs (`list_environments`) target the owner engine (§25).
  const sessionApi = useOptionalEnvironmentsApi()
  const invalidate = useInvalidateEnvironments()
  const canToggle = useSessionEnvironmentsSupport()
  const list = useEnvironmentsList(open, ownerEngine)
  const sessionEnvs = useSessionEnvironments(session, open && !!session)

  const [pendingName, setPendingName] = useState<string | null>(null)
  const [extendingName, setExtendingName] = useState<string | null>(null)
  const [draftsOpen, setDraftsOpen] = useState(false)
  const [creatingNew, setCreatingNew] = useState(false)
  const [toggleOffPrompt, setToggleOffPrompt] = useState<ToggleOffPrompt | null>(null)

  const activeList = sessionEnvs.data?.active ?? []
  const inheritedSet = new Set(sessionEnvs.data?.inherited ?? [])
  const pendingOffSet = new Set(sessionEnvs.data?.pending_off ?? [])
  const runningJobs = sessionEnvs.data?.running_jobs ?? {}
  const availableNames = sessionEnvs.data?.available ?? []
  const activeMap = new Map(activeList.map((a) => [a.name, a]))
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

  // Pinned `available` environments from project/workspace defaults (§22).
  const availableEnvs = useMemo(() => {
    if (availableNames.length === 0) return []
    const byName = new Map(approved.map((e) => [e.name, e]))
    return availableNames
      .map((name) => byName.get(name))
      .filter((e): e is (typeof approved)[number] => e !== undefined)
  }, [availableNames, approved])

  const performToggle = async (name: string, nextOn: boolean, when?: ToggleOffWhen) => {
    if (!session || !sessionApi) return
    setPendingName(name)
    try {
      await sessionApi.set_session_environments(session, name, nextOn, when)
      invalidate(name, session)
      setToggleOffPrompt(null)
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
    if (!session) return
    if (!nextOn) {
      const jobs = runningJobs[name] ?? 0
      if (jobs > 0) {
        setToggleOffPrompt({ name, title, runningJobs: jobs })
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

  const selectOwnerMachine = () => {
    usePickedMachine.getState().pick(ownerEngine ?? null)
  }

  return (
    <>
      <Sheet open={open} onOpenChange={onOpenChange}>
        <SheetContent className="flex w-full flex-col sm:w-[400px] sm:max-w-[400px]">
          <SheetHeader>
            <SheetTitle className="flex items-center gap-2">
              <Layers className="size-4" /> Environments
            </SheetTitle>
            <SheetDescription>
              {session
                ? 'Toggle approved access bundles for this chat. Changes take effect on the next tool call.'
                : 'Send the first message to start this chat, then toggle environments here.'}
            </SheetDescription>
          </SheetHeader>

          <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-4 pb-4">
            {list.isPending && <p className="py-4 text-xs text-fg-tertiary">Loading environments…</p>}
            {list.isError && <p className="py-2 text-xs text-danger">{list.error.message}</p>}

            {/* Pinned available environments as one-tap chips (§22) */}
            {availableEnvs.length > 0 && (
              <div data-available-envs="" className="flex flex-col gap-1.5 rounded-xl border border-border-subtle bg-layer-1/50 p-3">
                <div className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
                  Available (one-tap)
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {availableEnvs.map((env) => {
                    const isOn = activeMap.has(env.name)
                    const isBusy = pendingName === env.name
                    return (
                      <button
                        key={env.name}
                        type="button"
                        disabled={!session || !canToggle || isBusy}
                        onClick={() => toggle(env.name, env.title, !isOn)}
                        className={cn(
                          'inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium transition-colors disabled:opacity-50',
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
              <div className="rounded-xl border border-border-subtle bg-layer-1/50 p-4 text-xs text-fg-secondary">
                No approved environments yet.
                {drafts.length > 0
                  ? ' Approve a draft below or in Settings to make it available here.'
                  : ' Create one in Settings › Security › Environments, or ask an agent to draft one.'}
              </div>
            )}

            {approved.length > 0 && (
              <ul className="flex flex-col divide-y divide-border-subtle overflow-hidden rounded-xl border border-border-subtle bg-layer-1/40">
                {approved.map((env) => {
                  const active = activeMap.get(env.name)
                  const isOn = active !== undefined
                  const isBusy = pendingName === env.name
                  const isAskAll = env.rules === 'ask_all'
                  const isPendingOff = pendingOffSet.has(env.name)
                  return (
                    <li key={env.name} className="flex items-center gap-3 px-3 py-2.5">
                      <EnvColorDot color={env.color} className="size-2.5" />
                      <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <Link
                            to="/settings/environments/$name"
                            params={{ name: env.name }}
                            onClick={() => {
                              selectOwnerMachine()
                              onOpenChange(false)
                            }}
                            className="truncate text-sm font-medium text-foreground hover:underline"
                          >
                            {env.title}
                          </Link>
                          <EnvRulesBadge rules={env.rules} />
                          <EnvFenceBadge fence={env.fence} />
                          {(env.needs_login || active?.needs_login) && <LoginStatusBadge state="expired" />}
                        </div>
                        <div className="mt-0.5 truncate text-[11px] text-fg-tertiary">
                          {summarizePrimitiveCounts(env.primitive_counts)}
                          {inheritedSet.has(env.name) ? ' · inherited' : ''}
                        </div>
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
                              className="rounded px-1.5 py-0.5 text-[11px] font-semibold underline decoration-current/40 underline-offset-2 transition-colors hover:bg-layer-2 hover:decoration-current disabled:opacity-50"
                            >
                              {extendingName === env.name ? 'Extending…' : 'Extend'}
                            </button>
                          </div>
                        )}
                      </div>
                      <Switch
                        aria-label={`Toggle ${env.title}`}
                        checked={isOn}
                        disabled={!session || !canToggle || isBusy}
                        onCheckedChange={(checked) => toggle(env.name, env.title, checked)}
                        className={cn(isOn && isAskAll && 'data-[state=checked]:bg-orange-600')}
                      />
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
                  className="flex w-full items-center gap-2 px-3 py-2 text-xs font-medium text-fg-secondary hover:text-foreground"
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
                          to="/settings/environments/$name"
                          params={{ name: d.name }}
                          onClick={() => {
                            selectOwnerMachine()
                            onOpenChange(false)
                          }}
                          className="flex items-center gap-2.5 px-3 py-2 text-xs hover:bg-layer-2/60"
                        >
                          <EnvColorDot color={d.color} />
                          <span className="min-w-0 flex-1 truncate font-medium text-foreground">{d.title}</span>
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

          <div className="flex items-center justify-between gap-2 border-t border-border-subtle px-4 py-3">
            <div className="flex items-center gap-1.5">
              <Button
                size="sm"
                variant="outline"
                data-environments-sheet-new=""
                onClick={() => setCreatingNew(true)}
              >
                <Plus className="size-3.5" /> New
              </Button>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  selectOwnerMachine()
                  onOpenChange(false)
                  void navigate({ to: '/settings/$tab', params: { tab: 'environments' } })
                }}
              >
                <Settings2 className="size-3.5" /> Manage
              </Button>
            </div>
            <Button size="sm" variant="ghost" onClick={() => onOpenChange(false)}>
              Done
            </Button>
          </div>
        </SheetContent>
      </Sheet>

      <NewFromParentDialog
        open={creatingNew}
        engine={ownerEngine}
        onOpenChange={setCreatingNew}
        onCreated={(name) => {
          setCreatingNew(false)
          invalidate(name, session ?? undefined)
          selectOwnerMachine()
          onOpenChange(false)
          void navigate({ to: '/settings/environments/$name', params: { name } })
        }}
      />

      <ToggleOffDialog
        prompt={toggleOffPrompt}
        busy={pendingName !== null}
        onOpenChange={(open) => !open && setToggleOffPrompt(null)}
        onConfirm={(when) => {
          if (toggleOffPrompt) void performToggle(toggleOffPrompt.name, false, when)
        }}
      />
    </>
  )
}
