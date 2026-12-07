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
  Search,
  Settings2,
  Shield,
  X,
} from 'lucide-react'
import { type ReactNode, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react'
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
import type { EnvironmentSummary, ToggleOffWhen } from './types'

type EnvFilter = 'all' | 'active' | 'approved'
const ENV_FILTERS: { id: EnvFilter; label: string }[] = [
  { id: 'all', label: 'All' },
  { id: 'active', label: 'Active' },
  { id: 'approved', label: 'Approved' },
]
/** More pinned one-tap defaults than this fold behind a one-line header. */
const AVAILABLE_FOLD_AT = 6

/**
 * Case-insensitive substring over what the summary carries: slug and title. (`list_environments` has no separate
 * account-id field; the account ids people search for live in the slug, e.g. `cust-4471-dev`.)
 */
const matchesEnvQuery = (e: EnvironmentSummary, q: string) =>
  e.name.toLowerCase().includes(q) || e.title.toLowerCase().includes(q)
/** Slugs are lowercase ASCII: a plain code-unit compare is the same on every device. */
const compareEnvNames = (a: EnvironmentSummary, b: EnvironmentSummary) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0)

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
  const rootRef = useRef<HTMLDivElement>(null)
  const searchRef = useRef<HTMLInputElement>(null)
  const rowRefs = useRef(new Map<string, HTMLLIElement>())
  /** Set when a key moved focus to a row: a re-sort that moves the row re-focuses it. */
  const keyboardFocus = useRef(false)
  const uid = useId()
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
  const [availableOpen, setAvailableOpen] = useState(false)
  const [query, setQuery] = useState('')
  const [filter, setFilter] = useState<EnvFilter>('all')
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set())
  const [roving, setRoving] = useState<string | null>(null)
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

  // Desktop focuses the search on open; a touch device must not pop the soft keyboard.
  useEffect(() => {
    if (open && !isMobile && !coarse) searchRef.current?.focus()
  }, [open, isMobile, coarse, list.isPending])

  // Escape in a non-empty search clears it instead of closing. Radix listens for Escape on `document` in the capture
  // phase, so this has to sit on `window` (earlier in the capture path) to win.
  const queryRef = useRef(query)
  queryRef.current = query
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || !queryRef.current) return
      if (!(e.target instanceof Node) || !rootRef.current?.contains(e.target)) return
      e.preventDefault()
      e.stopPropagation()
      setQuery('')
      searchRef.current?.focus()
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [])

  // A key-driven toggle re-sorts the list (active first): React moves the row's node, which drops its focus, so
  // hand focus back to the row the keyboard was on.
  useLayoutEffect(() => {
    if (keyboardFocus.current && document.activeElement === document.body && roving) rowRefs.current.get(roving)?.focus()
  })

  const all = list.data
  const approved = useMemo(
    () => (all ?? []).filter((e) => e.status === 'approved' && !e.archived),
    [all],
  )
  const drafts = (all ?? []).filter((e) => e.status === 'draft' && !e.archived)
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

  // Search + chips + ordering. Active (this chat, or the draft) first, then A to Z by name; the chip and the search
  // narrow the same set, and the chip counts follow the search.
  const q = query.trim().toLowerCase()
  const searched = useMemo(() => (q ? approved.filter((e) => matchesEnvQuery(e, q)) : approved), [approved, q])
  const activeCount = searched.filter((e) => isEnvOn(e.name)).length
  const chipCounts: Record<EnvFilter, number> = {
    all: searched.length,
    active: activeCount,
    approved: searched.length - activeCount,
  }
  const visible = searched
    .filter((e) => filter === 'all' || (filter === 'active') === isEnvOn(e.name))
    .sort((a, b) => Number(isEnvOn(b.name)) - Number(isEnvOn(a.name)) || compareEnvNames(a, b))
  const rovingName = visible.some((e) => e.name === roving) ? roving : (visible[0]?.name ?? null)
  const showToolbar = !list.isError && (list.isPending || approved.length > 0)
  // Many pinned defaults would eat the viewport: past this many they fold behind a one-line header.
  const availableShown = q ? availableEnvs.filter((e) => matchesEnvQuery(e, q)) : availableEnvs
  const availableFolded = availableShown.length > AVAILABLE_FOLD_AT && !availableOpen && !q

  const focusRow = (name: string | undefined) => {
    if (!name) return
    keyboardFocus.current = true
    setRoving(name)
    rowRefs.current.get(name)?.focus()
  }
  const toggleExpanded = (name: string) =>
    setExpanded((prev) => {
      const next = new Set(prev)
      if (!next.delete(name)) next.add(name)
      return next
    })

  return (
    <>
      <div
        ref={rootRef}
        data-environments-popover=""
        onPointerDownCapture={() => {
          keyboardFocus.current = false
        }}
        className="flex min-h-0 flex-1 flex-col text-sm"
      >
        <div className="shrink-0 border-b border-border-subtle px-3 py-2">
          {onBack ? (
            <div className="flex items-center gap-1">
              <Button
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

        {showToolbar && (
          <div data-environments-toolbar="" className="flex shrink-0 flex-col gap-2 border-b border-border-subtle px-3 py-2">
            <div className="relative">
              <Search aria-hidden="true" className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-fg-tertiary" />
              <input
                ref={searchRef}
                type="text"
                inputMode="search"
                enterKeyHint="search"
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                aria-label="Search environments"
                placeholder={`Search ${approved.length} environment${approved.length === 1 ? '' : 's'}`}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'ArrowDown') {
                    e.preventDefault()
                    focusRow(visible[0]?.name)
                  }
                }}
                className="h-9 w-full min-w-0 rounded-lg border border-border-strong bg-layer-1/60 pr-8 pl-8 text-[13px] text-foreground outline-none placeholder:text-fg-secondary focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/40 pointer-coarse:h-11 pointer-coarse:text-base"
              />
              {query && (
                <button
                  type="button"
                  aria-label="Clear search"
                  onClick={() => {
                    setQuery('')
                    searchRef.current?.focus()
                  }}
                  className="absolute top-1/2 right-1 flex size-7 -translate-y-1/2 items-center justify-center rounded-md text-fg-secondary hover:bg-layer-2 hover:text-foreground pointer-coarse:size-10"
                >
                  <X className="size-3.5" />
                </button>
              )}
            </div>
            <div role="group" aria-label="Filter environments" className="flex items-center gap-1.5">
              {ENV_FILTERS.map((f) => (
                <button
                  key={f.id}
                  type="button"
                  data-env-filter={f.id}
                  aria-pressed={filter === f.id}
                  onClick={() => setFilter(f.id)}
                  className={cn(
                    'inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-[11px] font-medium transition-colors pointer-coarse:min-h-11 pointer-coarse:px-3.5 pointer-coarse:text-xs',
                    filter === f.id
                      ? 'border-foreground/40 bg-foreground text-background'
                      : 'border-border-strong bg-layer-1 text-foreground hover:bg-layer-2',
                  )}
                >
                  {f.label}
                  <span className="tabular-nums opacity-80">{chipCounts[f.id]}</span>
                </button>
              ))}
            </div>
          </div>
        )}

        {/* The one scroll body. It is a plain block, not a flex column: as a flex column its children (the list had
            `overflow-hidden`, so a min-height of 0) shrank to the cap instead of overflowing it, the body never had
            anything to scroll and the list was clipped to its first rows. */}
        <div
          data-environments-scroll=""
          className="max-h-[min(28rem,calc(var(--visible-band,100dvh)-17rem))] min-h-0 flex-1 overflow-y-auto overscroll-contain p-2 [-webkit-overflow-scrolling:touch]"
        >
          {list.isPending && <p className="px-1 py-3 text-xs text-fg-tertiary">Loading environments…</p>}
          {list.isError && <p className="px-1 py-2 text-xs text-danger">{list.error.message}</p>}

          {/* Pinned available environments as one-tap chips (§22); folded behind one line when there are many. */}
          {availableShown.length > 0 && (
            <div
              data-available-envs=""
              className="mb-2 flex flex-col gap-1 rounded-xl border border-border-subtle bg-layer-1/50 px-2 py-1.5"
            >
              {availableShown.length > AVAILABLE_FOLD_AT && !q && (
                <button
                  type="button"
                  aria-expanded={availableOpen}
                  onClick={() => setAvailableOpen((v) => !v)}
                  className="flex items-center gap-1.5 text-left text-[11px] font-semibold tracking-wider text-fg-secondary uppercase pointer-coarse:min-h-11"
                >
                  {availableOpen ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                  Available (one-tap)
                  <span className="font-medium tabular-nums">{availableShown.length}</span>
                </button>
              )}
              {!availableFolded && (
                <div className="flex flex-wrap items-center gap-1.5">
                  {(availableShown.length <= AVAILABLE_FOLD_AT || q) && (
                    <span className="text-[11px] font-semibold tracking-wider text-fg-secondary uppercase">Available (one-tap)</span>
                  )}
                  {availableShown.map((env) => {
                    const isOn = isEnvOn(env.name)
                    const isBusy = pendingName === env.name
                    return (
                      <button
                        key={env.name}
                        type="button"
                        disabled={isSwitchDisabled(isBusy)}
                        onClick={() => toggle(env.name, env.title, !isOn)}
                        className={cn(
                          'inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-medium transition-colors disabled:opacity-50 pointer-coarse:min-h-11',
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
              )}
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

          {approved.length > 0 && visible.length === 0 && (
            <p role="status" className="px-1 py-6 text-center text-xs text-fg-secondary">
              No environments match
            </p>
          )}

          {visible.length > 0 && (
            <ul
              data-environments-list=""
              aria-label="Environments"
              className="flex flex-col rounded-xl border border-border-subtle bg-layer-1/40"
            >
              {visible.map((env, index) => {
                const active = activeMap.get(env.name)
                const isOn = isEnvOn(env.name)
                const isBusy = pendingName === env.name
                const isSigningIn = signingInName === env.name
                const isAskAll = env.rules === 'ask_all'
                const isPendingOff = pendingOffSet.has(env.name)
                const needsLogin = Boolean(env.needs_login || active?.needs_login)
                const isExpanded = expanded.has(env.name)
                const detailsId = `${uid}-${env.name}`
                const switchDisabled = isSwitchDisabled(isBusy)
                const summary = summarizePrimitiveCounts(env.primitive_counts)
                return (
                  <li
                    key={env.name}
                    ref={(el) => {
                      if (el) rowRefs.current.set(env.name, el)
                      else rowRefs.current.delete(env.name)
                    }}
                    data-env-row={env.name}
                    data-active={isOn ? '' : undefined}
                    tabIndex={env.name === rovingName ? 0 : -1}
                    aria-label={`${env.title}${isOn ? ', on' : ', off'}`}
                    onFocus={() => setRoving(env.name)}
                    onKeyDown={(e) => {
                      const own = e.target === e.currentTarget
                      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                        e.preventDefault()
                        if (e.key === 'ArrowUp' && index === 0) {
                          searchRef.current?.focus()
                        } else {
                          focusRow(visible[e.key === 'ArrowDown' ? Math.min(index + 1, visible.length - 1) : index - 1]?.name)
                        }
                      } else if (e.key === 'Home' && own) {
                        e.preventDefault()
                        focusRow(visible[0]?.name)
                      } else if (e.key === 'End' && own) {
                        e.preventDefault()
                        focusRow(visible[visible.length - 1]?.name)
                      } else if (e.key === ' ' && own) {
                        e.preventDefault()
                        keyboardFocus.current = true
                        if (!switchDisabled) toggle(env.name, env.title, !isOn)
                      } else if (e.key === 'Enter' && own) {
                        e.preventDefault()
                        toggleExpanded(env.name)
                      }
                    }}
                    className="border-b border-border-subtle outline-none first:rounded-t-xl last:rounded-b-xl last:border-b-0 focus-visible:ring-2 focus-visible:ring-ring/60 focus-visible:ring-inset"
                  >
                    <div
                      onClick={(e) => {
                        if ((e.target as HTMLElement).closest('a,button,input,[role="switch"]')) return
                        toggleExpanded(env.name)
                      }}
                      className="flex min-h-10 cursor-pointer items-center gap-2 px-2.5 py-0.5 pointer-coarse:min-h-11 pointer-coarse:py-0"
                    >
                      <EnvColorDot color={env.color} className="size-2.5" />
                      <div className="min-w-0 flex-1">
                        <Link
                          to="/vault/environments/$name"
                          params={{ name: env.name }}
                          tabIndex={-1}
                          onClick={() => {
                            selectOwnerMachine()
                            onClose()
                          }}
                          className="block max-w-full truncate text-[13px] leading-[18px] font-medium text-foreground hover:underline"
                        >
                          {env.title}
                        </Link>
                        <div className="flex min-w-0 items-center gap-1.5 overflow-hidden text-[11px] leading-4 whitespace-nowrap text-fg-secondary">
                          {needsLogin && (
                            <>
                              <LoginStatusBadge state="expired" className="h-4 shrink-0 px-1.5 py-0 text-[10px]" />
                              <button
                                type="button"
                                data-env-sign-in={env.name}
                                disabled={isSigningIn || isBusy || isRemoteOwner || !ownerApi}
                                title={remoteTip}
                                onClick={() => void signIn(env.name, env.title)}
                                className="inline-flex shrink-0 items-center gap-1 rounded-full bg-amber-600/20 px-2 py-0 text-[11px] font-semibold text-amber-950 transition-colors hover:bg-amber-600/30 disabled:opacity-50 dark:bg-amber-500/25 dark:text-amber-100 dark:hover:bg-amber-500/35 pointer-coarse:min-h-8"
                              >
                                <LogIn className="size-2.5" />
                                {isSigningIn ? 'Signing in…' : 'Sign in'}
                              </button>
                            </>
                          )}
                          {active?.expires_at_ms != null && (
                            <span
                              data-env-auto-off-row=""
                              className={cn(
                                'inline-flex shrink-0 items-center gap-1 font-medium tabular-nums',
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
                                className="rounded px-1 py-0 text-[11px] font-semibold underline decoration-current/40 underline-offset-2 transition-colors hover:bg-layer-2 hover:decoration-current disabled:opacity-50 pointer-coarse:min-h-8"
                              >
                                {extendingName === env.name ? 'Extending…' : 'Extend'}
                              </button>
                            </span>
                          )}
                          <EnvSandboxedBadge compact guard={active?.guard ?? env.guard} className="h-4 shrink-0 leading-none" />
                          {env.rules !== 'normal' && <EnvRulesBadge rules={env.rules} className="h-4 shrink-0 px-1.5 py-0 text-[10px]" />}
                          <span className="min-w-0 truncate">{summary}</span>
                        </div>
                      </div>
                      <button
                        type="button"
                        tabIndex={-1}
                        aria-expanded={isExpanded}
                        aria-controls={detailsId}
                        aria-label={`${isExpanded ? 'Hide' : 'Show'} details for ${env.title}`}
                        onClick={() => toggleExpanded(env.name)}
                        className="flex size-6 shrink-0 items-center justify-center rounded-md text-fg-secondary hover:bg-layer-2 hover:text-foreground pointer-coarse:h-11 pointer-coarse:w-8"
                      >
                        <ChevronDown className={cn('size-3.5 transition-transform', isExpanded && 'rotate-180')} />
                      </button>
                      <div
                        onClick={(e) => e.stopPropagation()}
                        className="flex shrink-0 items-center justify-center pointer-coarse:min-h-11 pointer-coarse:min-w-11"
                      >
                        <Switch
                          size={coarse ? 'default' : 'sm'}
                          tabIndex={-1}
                          aria-label={`Toggle ${env.title}`}
                          checked={isOn}
                          disabled={switchDisabled}
                          onCheckedChange={(checked) => toggle(env.name, env.title, checked)}
                          className={cn(isOn && isAskAll && 'data-[state=checked]:bg-orange-600')}
                        />
                      </div>
                    </div>
                    {/* Always mounted, hidden until the row is expanded: network chip, full badges, inherited, pending-off. */}
                    <div
                      id={detailsId}
                      data-env-details=""
                      hidden={!isExpanded}
                      className={cn('flex-wrap items-center gap-1.5 pr-3 pb-2 pl-[26px]', isExpanded ? 'flex' : 'hidden')}
                    >
                      <EnvSandboxedBadge guard={active?.guard ?? env.guard} />
                      <EnvRulesBadge rules={env.rules} />
                      <EnvFenceBadge fence={env.fence} />
                      <span className="text-[11px] text-fg-secondary">
                        {summary}
                        {inheritedSet.has(env.name) ? ' · inherited' : ''}
                      </span>
                      {isPendingOff && (
                        <span className="inline-flex items-center gap-1 text-[11px] font-medium text-warning">
                          <Clock className="size-3" />
                          turning off after current job
                        </span>
                      )}
                    </div>
                  </li>
                )
              })}
            </ul>
          )}

          {/* Collapsed Drafts (N) footer per §10 */}
          {drafts.length > 0 && (
            <div className="mt-2 rounded-xl border border-border-subtle bg-layer-1/30">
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

        <div
          data-environments-footer=""
          className="flex shrink-0 items-center justify-between gap-1.5 border-t border-border-subtle px-2.5 py-2"
        >
          <div className="flex items-center gap-1">
            <Button
              size="sm"
              variant="outline"
              data-environments-popover-new=""
              className="h-7 px-2 text-xs pointer-coarse:min-h-11"
              onClick={() => requestDialog({ kind: 'new' })}
            >
              <Plus className="size-3.5" /> New
            </Button>
            <Button
              size="sm"
              variant="ghost"
              className="h-7 px-2 text-xs pointer-coarse:min-h-11"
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
            className="h-7 px-2 text-xs pointer-coarse:min-h-11"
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
  const coarse = usePointerCoarse()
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
        // The search field is the first tabbable: on a touch device Radix would focus it and raise the soft keyboard.
        onOpenAutoFocus={coarse ? (e) => e.preventDefault() : undefined}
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
