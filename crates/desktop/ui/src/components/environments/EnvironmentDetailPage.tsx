import { useQuery } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  ArrowLeft,
  Check,
  ChevronDown,
  ChevronRight,
  Clock,
  ExternalLink,
  FileCode2,
  FolderOpen,
  Globe,
  KeyRound,
  Layers,
  LogIn,
  Pencil,
  Play,
  Plug,
  Plus,
  Power,
  RefreshCw,
  Save,
  Server,
  Shield,
  ShieldAlert,
  ShieldCheck,
  Terminal,
  Trash2,
  X,
} from 'lucide-react'
import { type ReactNode, useEffect, useMemo, useState } from 'react'
import { MachinePicker } from '@/components/settings/MachinePicker'
import {
  MachineScope,
  SettingsMachinesProvider,
  isRemote,
  useSettingsMachines,
  useSettingsMachinesValue,
} from '@/components/settings/machine-target'
import { Empty, errorText, useAction } from '@/components/settings/shared'
import { useInsideTile } from '@/components/tiles/tile-context'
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
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { chatName } from '@/lib/attach'
import { notify } from '@/lib/notify'
import { isDraft, isFrame, usePanes } from '@/lib/panes'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { Unavailable, useQuerySupport } from '@/rpc/capabilities'
import {
  formatEnvError,
  isEnvUnsupported,
  remotePressTooltip,
  useEnvAllowPatterns,
  useEnvironment,
  useEnvironmentLogins,
  useEnvironmentsApi,
  useEnvironmentsList,
  useInvalidateEnvironments,
  useMachineInventory,
} from './api'
import { EnvColorDot, EnvFenceBadge, EnvRulesBadge, EnvSandboxedBadge, EnvStatusBadge, LoginStatusBadge } from './Badges'
import {
  FENCE_META,
  MACHINE_ENV_NAME,
  POLICY_RULES_LABEL,
  computeEnvParentDiff,
  computeMachineParentDiff,
  formatLoginRemaining,
  groupPrimitives,
  inventoryKindLabel,
  matchCheckForPrimitive,
  normalizeEnvForSave,
  parentDisplayName,
  parseExplainDetails,
  primitiveKey,
  resolveFence,
  type PrimitiveKind,
} from './helpers'
import { MachineEnvironmentPage } from './MachineEnvironmentPage'
import { NewFromParentDialog } from './NewFromParentDialog'
import { EnvironmentEditor } from './PrimitiveEditor'
import type {
  CheckItem,
  Environment,
  ExplainResult,
  ExplainTarget,
  GuardMode,
  InventoryItem,
  LoginOutcome,
  Primitive,
} from './types'

type DetailTab = 'composition' | 'effective' | 'checks' | 'history' | 'used-by'

const KIND_ICON: Record<PrimitiveKind, typeof Terminal> = {
  var: Terminal,
  secret: KeyRound,
  file: FileCode2,
  path: FolderOpen,
  host: Globe,
  mcp: Server,
  login: LogIn,
  socket: Plug,
  keychain: ShieldAlert,
}

/**
 * 232 §10, §20, §21.3, §23, §25: Detail view for `/vault/environments/$name`.
 * Dispatches `/vault/environments/machine` to `MachineEnvironmentPage`.
 * Wraps the page in `MachineScope` aimed at the machine picker's selected engine so both
 * `/vault/environments/$name` and `/vault/environments/machine` follow the picker.
 */
export function EnvironmentDetailPage({ name }: { name: string }) {
  return (
    <PickedMachineScope>
      {name === MACHINE_ENV_NAME ? <MachineEnvironmentPage /> : <ChildEnvironmentDetailPage name={name} />}
    </PickedMachineScope>
  )
}

export function PickedMachineScope({ children }: { children: ReactNode }) {
  const existing = useSettingsMachines()
  if (existing) {
    return (
      <MachineScope key={existing.target?.id ?? ''} machine={existing.target}>
        {children}
      </MachineScope>
    )
  }
  return <StandaloneMachineScope>{children}</StandaloneMachineScope>
}

function StandaloneMachineScope({ children }: { children: ReactNode }) {
  const machines = useSettingsMachinesValue(null, () => {})
  return (
    <SettingsMachinesProvider value={machines}>
      <MachineScope key={machines.target?.id ?? ''} machine={machines.target}>
        {children}
      </MachineScope>
    </SettingsMachinesProvider>
  )
}

function ChildEnvironmentDetailPage({ name }: { name: string }) {
  const insideTile = useInsideTile()
  const focusedPane = usePanes((s) => s.focused)
  const chatSession =
    insideTile && focusedPane && !isDraft(focusedPane) && !isFrame(focusedPane) ? focusedPane : null

  const navigate = useNavigate()
  const machines = useSettingsMachines()
  const remoteTarget = isRemote(machines?.target ?? null) ? machines!.target : null
  const remoteTip = remoteTarget ? remotePressTooltip(remoteTarget.name) : undefined
  const api = useEnvironmentsApi()
  const invalidate = useInvalidateEnvironments()

  const detail = useEnvironment(name)
  const list = useEnvironmentsList()
  const summary = useMemo(() => list.data?.find((e) => e.name === name), [list.data, name])
  const activeSessions = summary?.active_sessions ?? []

  const parentName = detail.data?.parent || MACHINE_ENV_NAME
  const parentIsMachine = parentName === MACHINE_ENV_NAME
  const parentEnvQuery = useEnvironment(parentName, !!detail.data && !parentIsMachine)
  const machineInventoryQuery = useMachineInventory(!!detail.data && parentIsMachine)

  const [tab, setTab] = useState<DetailTab>('composition')
  const [editing, setEditing] = useState(false)
  const [draft, setDraft] = useState<Environment | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [creatingChild, setCreatingChild] = useState(false)

  useEffect(() => {
    setEditing(false)
    setDraft(null)
  }, [name])

  const approve = useAction(() => api.approve_environment(name), {
    onSuccess: (env) => {
      invalidate(env.name)
      notify.success(`Approved ${env.title}`)
    },
    onError: (e) => notify.error(formatEnvError(e, remoteTarget?.name)),
  })

  const archive = useAction(() => api.archive_environment(name), {
    onSuccess: (env) => {
      invalidate(env.name)
      setEditing(false)
      setDraft(null)
      notify.success(`Archived ${env.title}`)
    },
  })

  const unarchive = useAction(() => api.unarchive_environment(name), {
    onSuccess: (env) => {
      invalidate(env.name)
      notify.success(`Unarchived ${env.title}`)
    },
    onError: (e) => notify.error(formatEnvError(e, remoteTarget?.name)),
  })

  const save = useAction(
    async () => {
      if (!draft) throw new Error('nothing to save')
      return api.put_environment(normalizeEnvForSave(draft))
    },
    {
      onSuccess: (saved) => {
        invalidate(saved.name)
        setEditing(false)
        setDraft(null)
        notify.success(
          saved.status === 'draft'
            ? `Saved ${saved.title} as draft — approve to activate changes`
            : `Saved ${saved.title}`,
        )
      },
    },
  )

  const runChecks = useAction(() => api.test_environment(name), {
    onSuccess: (report) => {
      invalidate(name)
      setTab('checks')
      if (report.passed) notify.success(`All ${report.items.length} checks passed`)
      else notify.error('Some environment checks failed')
    },
  })

  const remove = useAction(() => api.delete_environment(name), {
    onSuccess: () => {
      invalidate(name)
      setConfirmDelete(false)
      notify.success(`Deleted ${name}`)
      void navigate({ to: '/vault/environments' })
    },
  })

  if (detail.isError && isEnvUnsupported(detail.error)) return <Unavailable />

  if (detail.isPending) {
    return (
      <div className="mx-auto w-full max-w-[820px] p-6">
        <Empty>Loading environment {name}…</Empty>
      </div>
    )
  }

  if (detail.isError || !detail.data) {
    return (
      <div className="mx-auto w-full max-w-[820px] p-6">
        <Link to="/vault/environments" className="mb-4 inline-flex items-center gap-1.5 text-xs text-fg-secondary hover:text-foreground">
          <ArrowLeft className="size-3.5" /> Back to Environments
        </Link>
        <p className="text-sm text-danger">
          Could not load environment <span className="font-mono">{name}</span>: {detail.error ? errorText(detail.error) : 'not found'}
        </p>
      </div>
    )
  }

  const env = detail.data
  const archived = env.status === 'archived'
  const fence = resolveFence(env.policy.fence)
  const effectiveGuard: GuardMode =
    env.name === MACHINE_ENV_NAME ? 'off' : (env.guard ?? summary?.guard ?? 'off')
  const hiddenPaths = env.hidden_paths ?? summary?.hidden_paths ?? []
  const minFence = parentIsMachine ? 'open' : resolveFence(parentEnvQuery.data?.policy.fence)
  const minRules = parentIsMachine ? 'normal' : (parentEnvQuery.data?.policy.rules ?? 'normal')

  const startEditing = () => {
    setDraft(structuredClone(env))
    setEditing(true)
    setTab('composition')
  }

  const cancelEditing = () => {
    setEditing(false)
    setDraft(null)
  }

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      {/* Header matching mock §7 */}
      <header className="shrink-0 border-b border-border-subtle px-4 py-3 md:px-6">
        {!insideTile && (
          <div className="mb-2 flex items-center justify-between gap-2">
            <Link
              to="/vault/environments"
              className="inline-flex items-center gap-1 text-xs text-fg-secondary hover:text-foreground"
            >
              <ArrowLeft className="size-3.5" /> Vault › Environments
            </Link>
            <MachinePicker className="h-7 w-auto max-w-[220px] text-xs" />
          </div>
        )}

        <div className="flex flex-wrap items-center gap-2">
          <EnvColorDot color={env.color} className="size-2.5" />
          <h1 className="text-base font-semibold text-foreground">{env.title}</h1>
          {env.title !== env.name && <span className="font-mono text-xs text-fg-tertiary">{env.name}</span>}
          <EnvStatusBadge status={env.status} />
          <EnvSandboxedBadge guard={effectiveGuard} />
          <EnvRulesBadge rules={env.policy.rules} />
          <EnvFenceBadge fence={fence} />

          <div className="ml-auto flex flex-wrap items-center gap-1.5">
            {editing ? (
              <>
                <Button size="sm" variant="outline" disabled={save.isPending} onClick={cancelEditing}>
                  Cancel
                </Button>
                <Button size="sm" disabled={save.isPending} onClick={() => save.mutate()}>
                  <Save className="size-3.5" /> {save.isPending ? 'Saving…' : 'Save draft'}
                </Button>
              </>
            ) : (
              <>
                {env.status === 'draft' && (
                  <Button
                    size="sm"
                    disabled={approve.isPending || remoteTarget !== null}
                    title={remoteTip}
                    onClick={() => approve.mutate()}
                  >
                    <Check className="size-3.5" /> {approve.isPending ? 'Approving…' : 'Approve'}
                  </Button>
                )}
                {archived ? (
                  <Button
                    size="sm"
                    variant="default"
                    disabled={unarchive.isPending || remoteTarget !== null}
                    title={remoteTip}
                    onClick={() => unarchive.mutate()}
                  >
                    <ArchiveRestore className="size-3.5" /> {unarchive.isPending ? 'Unarchiving…' : 'Unarchive'}
                  </Button>
                ) : (
                  <>
                    <Button size="sm" variant="outline" onClick={() => setCreatingChild(true)}>
                      <Plus className="size-3.5" /> Narrow
                    </Button>
                    <Button size="sm" variant="outline" disabled={runChecks.isPending} onClick={() => runChecks.mutate()}>
                      <Play className="size-3.5" /> {runChecks.isPending ? 'Checking…' : 'Run checks'}
                    </Button>
                    <Button size="sm" variant="outline" onClick={startEditing}>
                      <Pencil className="size-3.5" /> Edit
                    </Button>
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={archive.isPending}
                      onClick={() => archive.mutate()}
                    >
                      <Archive className="size-3.5" /> {archive.isPending ? 'Archiving…' : 'Archive'}
                    </Button>
                  </>
                )}
                <Button
                  size="icon"
                  variant="ghost"
                  className="size-8 text-fg-tertiary hover:text-danger"
                  aria-label={`Delete ${env.name}`}
                  onClick={() => setConfirmDelete(true)}
                >
                  <Trash2 className="size-3.5" />
                </Button>
              </>
            )}
          </div>
        </div>

        <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-xs text-fg-secondary">
          <span>
            from{' '}
            <Link
              to="/vault/environments/$name"
              params={{ name: parentName }}
              className="font-medium text-foreground hover:underline"
            >
              {parentDisplayName(parentName)}
            </Link>
          </span>
          <span>·</span>
          <span>{FENCE_META[fence].description}</span>
          {env.policy.auto_off && (
            <span className="inline-flex items-center gap-1">
              · <Clock className="size-3" /> auto-off after <strong className="font-medium text-foreground">{env.policy.auto_off}</strong>
            </span>
          )}
          <span>· subagents {env.policy.inherit_to_subagents ? 'inherit' : "don't inherit"}</span>
        </div>

        {archived && (
          <div className="mt-2.5 rounded-lg border border-warning-border bg-warning-bg px-3 py-2 text-xs text-warning">
            This environment is <strong>archived</strong>. It cannot be activated or resolved as a default, and any live session using it is paused fail-closed until you unarchive it or pick another environment.
          </div>
        )}
      </header>

      {/* Five tabs matching mock §7 & §10 */}
      <Tabs
        value={tab}
        onValueChange={(v) => setTab(v as DetailTab)}
        className="flex min-h-0 flex-1 flex-col gap-0"
      >
        <div className="shrink-0 border-b border-border-subtle px-4 md:px-6">
          <TabsList className="h-auto w-full justify-start gap-1 rounded-none bg-transparent p-0">
            {(
              [
                { id: 'composition', label: 'Composition' },
                { id: 'effective', label: 'Effective access' },
                {
                  id: 'checks',
                  label: env.checks ? `Checks (${env.checks.items.filter((i) => i.ok).length}/${env.checks.items.length})` : 'Checks',
                },
                { id: 'history', label: 'History' },
                {
                  id: 'used-by',
                  label: `Used by${activeSessions.length > 0 ? ` ${activeSessions.length} session${activeSessions.length === 1 ? '' : 's'}` : ''}`,
                },
              ] as const
            ).map((t) => (
              <TabsTrigger
                key={t.id}
                value={t.id}
                className="rounded-none border-b-2 border-transparent px-3 py-2 text-xs font-medium text-fg-secondary shadow-none data-[state=active]:border-foreground data-[state=active]:bg-transparent data-[state=active]:text-foreground data-[state=active]:shadow-none"
              >
                {t.label}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>

        <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4 md:px-6">
          <div className="mx-auto w-full max-w-[780px]">
            <TabsContent value="composition" className="mt-0">
              {editing && draft ? (
                <>
                  {env.status === 'approved' && (
                    <div className="mb-4 rounded-lg border border-warning-border bg-warning-bg px-3 py-2 text-xs text-warning">
                      Saving edits to an approved environment moves it back to <strong>draft</strong> until you approve it again. Active sessions keep their pinned approved revision until you approve the new revision.
                    </div>
                  )}
                  <EnvironmentEditor draft={draft} onChange={setDraft} minFence={minFence} minRules={minRules} />
                </>
              ) : (
                <CompositionTab
                  env={env}
                  effectiveGuard={effectiveGuard}
                  hiddenPaths={hiddenPaths}
                  parentEnv={parentIsMachine ? null : (parentEnvQuery.data ?? null)}
                  machineItems={parentIsMachine ? (machineInventoryQuery.data?.items ?? null) : null}
                  chatSession={chatSession}
                  onEdit={startEditing}
                />
              )}
            </TabsContent>

            <TabsContent value="effective" className="mt-0">
              <EffectiveAccessTab env={env} />
            </TabsContent>

            <TabsContent value="checks" className="mt-0">
              <ChecksTab env={env} running={runChecks.isPending} onRun={() => runChecks.mutate()} />
            </TabsContent>

            <TabsContent value="history" className="mt-0">
              <HistoryTab env={env} />
            </TabsContent>

            <TabsContent value="used-by" className="mt-0">
              <UsedByTab envName={env.name} activeSessions={activeSessions} />
            </TabsContent>
          </div>
        </div>
      </Tabs>

      <NewFromParentDialog
        open={creatingChild}
        initialParent={env.name}
        onOpenChange={setCreatingChild}
        onCreated={(childName) => {
          setCreatingChild(false)
          invalidate(childName)
          void navigate({ to: '/vault/environments/$name', params: { name: childName } })
        }}
      />

      <AlertDialog open={confirmDelete} onOpenChange={setConfirmDelete}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete “{env.title}”?</AlertDialogTitle>
            <AlertDialogDescription>
              Deletes <span className="font-mono">{env.name}.yaml</span> from the mesh
              {activeSessions.length > 0 ? ` and pauses ${activeSessions.length} active session${activeSessions.length === 1 ? '' : 's'} fail-closed.` : '.'}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={remove.isPending}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              disabled={remove.isPending}
              onClick={() => remove.mutate()}
              className="bg-danger text-white hover:bg-danger/90"
            >
              {remove.isPending ? 'Deleting…' : 'Delete'}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </article>
  )
}

function CompositionTab({
  env,
  effectiveGuard,
  hiddenPaths,
  parentEnv,
  machineItems,
  chatSession,
  onEdit,
}: {
  env: Environment
  effectiveGuard: GuardMode
  hiddenPaths: readonly string[]
  parentEnv: Environment | null
  machineItems: readonly InventoryItem[] | null
  chatSession: string | null
  onEdit: () => void
}) {
  const [hiddenOpen, setHiddenOpen] = useState(false)
  const machines = useSettingsMachines()
  const remoteTarget = isRemote(machines?.target ?? null) ? machines!.target : null
  const remoteTip = remoteTarget ? remotePressTooltip(remoteTarget.name) : undefined
  const api = useEnvironmentsApi()
  const invalidate = useInvalidateEnvironments()
  const groups = useMemo(() => groupPrimitives(env.primitives), [env.primitives])
  const hasLogins = useMemo(() => env.primitives.some((p) => p.kind === 'login'), [env.primitives])
  const loginsQuery = useEnvironmentLogins(env.name, hasLogins && remoteTarget === null)
  const checks = env.checks?.items

  const parentLabel = parentDisplayName(env.parent)
  const envDiff = useMemo(
    () => (parentEnv ? computeEnvParentDiff(env.primitives, parentEnv.primitives) : null),
    [env.primitives, parentEnv],
  )
  const machineDiff = useMemo(
    () => (!parentEnv && machineItems ? computeMachineParentDiff(env.primitives, machineItems) : null),
    [env.primitives, parentEnv, machineItems],
  )

  const isInheritedPrimitive = (index: number, primitive: Primitive): boolean => {
    if (envDiff) return envDiff.inheritedKeys.has(primitiveKey(primitive))
    if (machineDiff) return machineDiff.inheritedPrimitiveIndices.has(index)
    return false
  }

  // 232 §17.4 L6: Active allow-patterns for the current chat session when opened beside a chat (hidden otherwise).
  const allowPatternsQuery = useEnvAllowPatterns(chatSession, !!chatSession)
  const envAllowPatterns = useMemo(
    () => (allowPatternsQuery.data ?? []).filter((p) => p.env === env.name),
    [allowPatternsQuery.data, env.name],
  )
  const [revokingId, setRevokingId] = useState<string | null>(null)
  const revokePattern = async (id: string) => {
    if (!chatSession) return
    setRevokingId(id)
    try {
      await api.revoke_env_allow_pattern(chatSession, id)
      invalidate(env.name, chatSession)
      notify.success('Revoked allow pattern')
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    } finally {
      setRevokingId(null)
    }
  }

  const [signingInName, setSigningInName] = useState<string | null>(null)
  const [loginOutcomes, setLoginOutcomes] = useState<Record<string, LoginOutcome>>({})

  const loginStateMap = useMemo(() => {
    const m = new Map<string, (typeof loginsQuery.data extends { logins: (infer T)[] } | undefined ? T : never)>()
    for (const row of loginsQuery.data?.logins ?? []) {
      m.set(row.name, row)
    }
    return m
  }, [loginsQuery.data])

  const triggerLogin = async (loginName: string) => {
    if (remoteTarget) {
      notify.error(remoteTip!)
      return
    }
    setSigningInName(loginName)
    try {
      const outcome = await api.run_environment_login(env.name, loginName, chatSession)
      setLoginOutcomes((prev) => ({ ...prev, [loginName]: outcome }))
      invalidate(env.name, chatSession ?? undefined)
      void loginsQuery.refetch()
      if (outcome.state === 'ok') {
        notify.success(`Signed in (${loginName})`)
      } else {
        notify.error(`Sign-in ${loginName} ended with state: ${outcome.state}`)
      }
    } catch (e) {
      notify.error(formatEnvError(e))
    } finally {
      setSigningInName(null)
    }
  }

  const removedEnvPrimitives = envDiff?.removed ?? []
  const removedMachineItems = machineDiff?.removedItems ?? []
  const hasRemoved = removedEnvPrimitives.length > 0 || removedMachineItems.length > 0
  const fence = resolveFence(env.policy.fence)

  return (
    <div className="flex flex-col gap-5">
      {/* Active allow patterns — shown only when opened beside a chat (§17.4 L6, §23.2) */}
      {chatSession && (
        <section className="rounded-xl border border-border-subtle bg-layer-1/50 p-3.5 text-xs">
          <div className="mb-2 flex items-center justify-between gap-2">
            <span className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
              Active allow patterns (this chat)
            </span>
            {envAllowPatterns.length > 0 && (
              <span className="text-[11px] text-fg-secondary">{envAllowPatterns.length} active</span>
            )}
          </div>
          {allowPatternsQuery.isPending ? (
            <p className="text-fg-tertiary">Loading allow patterns…</p>
          ) : envAllowPatterns.length === 0 ? (
            <p className="text-fg-tertiary">
              No temporary command allow patterns active in this chat for <span className="font-mono">{env.name}</span>.
            </p>
          ) : (
            <ul className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
              {envAllowPatterns.map((pat) => (
                <li key={pat.id} className="flex items-center justify-between gap-3 px-3 py-2">
                  <div className="min-w-0 flex-1">
                    <div className="truncate font-mono font-medium text-foreground">{pat.prefix}</div>
                    <div className="text-[11px] text-fg-tertiary tabular-nums">
                      expires in {formatLoginRemaining(pat.expires_at_ms, Date.now())}
                    </div>
                  </div>
                  <Button
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    disabled={revokingId === pat.id}
                    onClick={() => void revokePattern(pat.id)}
                  >
                    {revokingId === pat.id ? 'Revoking…' : 'Revoke'}
                  </Button>
                </li>
              ))}
            </ul>
          )}
        </section>
      )}

      {groups.length === 0 && (
        <div className="rounded-xl border border-border-subtle bg-layer-1/50 p-6 text-center">
          <Layers className="mx-auto mb-2 size-6 text-fg-tertiary" />
          <p className="text-sm font-medium text-foreground">No primitives in this environment yet</p>
          <p className="mt-1 text-xs text-fg-secondary">
            Add variables, secret references, generated config files, path/host rules, MCP servers, or sign-in flows.
          </p>
          <Button size="sm" variant="outline" className="mt-3" onClick={onEdit}>
            <Pencil className="size-3.5" /> Edit composition
          </Button>
        </div>
      )}

      {groups.map((group) => {
        const Icon = KIND_ICON[group.kind]
        return (
          <section key={group.kind}>
            <div className="mb-2 flex items-center gap-2 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
              <Icon className="size-3.5" />
              <span>
                {group.label} · {group.items.length}
              </span>
              {group.kind === 'login' && (
                <button
                  type="button"
                  disabled={loginsQuery.isFetching || remoteTarget !== null}
                  title={remoteTip}
                  onClick={() => void loginsQuery.refetch()}
                  className="ml-auto inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] font-medium tracking-normal text-fg-secondary normal-case hover:bg-layer-2 hover:text-foreground disabled:opacity-50"
                >
                  <RefreshCw className={cn('size-3', loginsQuery.isFetching && 'animate-spin')} />
                  Check status
                </button>
              )}
            </div>

            {group.kind === 'var' || group.kind === 'secret' ? (
              <div className="overflow-hidden rounded-xl border border-border-subtle bg-layer-1/60">
                <div className="divide-y divide-border-subtle font-mono text-xs">
                  {group.items.map(({ index, primitive }) => {
                    const hit = matchCheckForPrimitive(primitive, checks)
                    const inherited = isInheritedPrimitive(index, primitive)
                    return (
                      <div key={index} className="grid grid-cols-[minmax(140px,auto)_1fr_auto] items-center gap-3 px-3 py-2">
                        <span className="truncate font-medium text-foreground">{primitive.kind === 'var' || primitive.kind === 'secret' ? primitive.key : ''}</span>
                        <span className={cn('truncate', primitive.kind === 'secret' ? 'text-purple-700 dark:text-purple-300' : 'text-fg-secondary')}>
                          {primitive.kind === 'var' ? primitive.value : primitive.kind === 'secret' ? primitive.ref : ''}
                        </span>
                        <div className="flex items-center gap-2">
                          {inherited && <InheritedTag parentLabel={parentLabel} />}
                          <CheckMark hit={hit} label={primitive.kind === 'secret' ? 'secret ref' : 'plain'} />
                        </div>
                      </div>
                    )
                  })}
                </div>
              </div>
            ) : group.kind === 'host' ? (
              <div className="overflow-hidden rounded-xl border border-border-subtle bg-layer-1/60">
                <div className="divide-y divide-border-subtle font-mono text-xs">
                  {group.items.map(({ index, primitive }) => {
                    if (primitive.kind !== 'host') return null
                    const deny = primitive.rule.startsWith('!')
                    const hit = matchCheckForPrimitive(primitive, checks)
                    const inherited = isInheritedPrimitive(index, primitive)
                    return (
                      <div key={index} className="grid grid-cols-[20px_1fr_auto] items-center gap-2 px-3 py-2">
                        <span className={cn('font-sans font-semibold', deny ? 'text-danger' : 'text-success')}>
                          {deny ? '✕' : '✓'}
                        </span>
                        <span className="truncate text-foreground">{deny ? primitive.rule.slice(1) : primitive.rule}</span>
                        <div className="flex items-center gap-2">
                          {inherited && <InheritedTag parentLabel={parentLabel} />}
                          <CheckMark hit={hit} label={deny ? 'deny beats allow' : 'allow'} />
                        </div>
                      </div>
                    )
                  })}
                </div>
              </div>
            ) : group.kind === 'login' ? (
              <div className="overflow-hidden rounded-xl border border-border-subtle bg-layer-1/60">
                <div className="divide-y divide-border-subtle text-xs">
                  {group.items.map(({ index, primitive }) => {
                    if (primitive.kind !== 'login') return null
                    const live = loginStateMap.get(primitive.name)
                    const lastRun = loginOutcomes[primitive.name]
                    const isRunning = signingInName === primitive.name
                    const inherited = isInheritedPrimitive(index, primitive)
                    const effectiveState = isRunning
                      ? 'running'
                      : live?.state ?? lastRun?.state ?? 'unknown'
                    const expiresAt = live?.expires_at_ms ?? lastRun?.expires_at_ms ?? null
                    const expiresLabel =
                      expiresAt != null ? formatLoginRemaining(expiresAt, Date.now()) : null
                    return (
                      <div key={index} className="flex flex-col gap-2 px-3.5 py-3">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="font-mono font-semibold text-foreground">{primitive.name}</span>
                          <LoginStatusBadge state={effectiveState} />
                          {inherited && <InheritedTag parentLabel={parentLabel} />}
                          {primitive.device_code && (
                            <Badge variant="outline" className="text-[10px] font-normal text-fg-secondary">
                              device code
                            </Badge>
                          )}
                          {primitive.interactive !== false && !primitive.device_code && (
                            <Badge variant="outline" className="text-[10px] font-normal text-fg-secondary">
                              interactive PTY
                            </Badge>
                          )}
                          {expiresLabel && effectiveState === 'ok' && (
                            <span className="text-[11px] text-fg-secondary tabular-nums">
                              expires in <strong className="font-mono text-foreground">{expiresLabel}</strong>
                            </span>
                          )}
                          <Button
                            size="sm"
                            variant={effectiveState === 'expired' ? 'default' : 'outline'}
                            disabled={isRunning || remoteTarget !== null}
                            title={remoteTip}
                            onClick={() => void triggerLogin(primitive.name)}
                            className="ml-auto h-7 text-xs"
                          >
                            <LogIn className="size-3" />
                            {isRunning ? 'Signing in…' : 'Sign in'}
                          </Button>
                        </div>
                        <div className="font-mono text-[11px] text-fg-secondary">
                          <span className="text-fg-tertiary">$ </span>
                          {primitive.command}
                        </div>
                        {primitive.check && (
                          <div className="font-mono text-[11px] text-fg-tertiary">
                            check: {primitive.check}
                          </div>
                        )}
                        {live?.detail && (
                          <div className="text-[11px] text-fg-secondary">{live.detail}</div>
                        )}
                        {lastRun?.device && (
                          <div className="flex flex-wrap items-center gap-2 rounded-lg border border-amber-600/40 bg-amber-500/10 px-2.5 py-1.5 text-xs">
                            <a
                              href={lastRun.device.url}
                              target="_blank"
                              rel="noreferrer"
                              className="inline-flex items-center gap-1 font-mono text-fg-accent hover:underline"
                            >
                              {lastRun.device.url}
                              <ExternalLink className="size-3" />
                            </a>
                            <span className="rounded bg-layer-1 px-2 py-0.5 font-mono font-semibold text-foreground">
                              {lastRun.device.code}
                            </span>
                          </div>
                        )}
                        {lastRun?.output_tail && lastRun.output_tail.trim().length > 0 && (
                          <pre className="max-h-32 overflow-auto rounded-lg bg-layer-2 p-2 font-mono text-[11px] leading-4 text-fg-secondary wrap-anywhere whitespace-pre-wrap">
                            {lastRun.output_tail}
                          </pre>
                        )}
                      </div>
                    )
                  })}
                </div>
              </div>
            ) : (
              <div className="flex flex-wrap gap-2">
                {group.items.map(({ index, primitive }) => {
                  const hit = matchCheckForPrimitive(primitive, checks)
                  const inherited = isInheritedPrimitive(index, primitive)
                  return (
                    <PrimitivePill
                      key={index}
                      primitive={primitive}
                      hit={hit}
                      inheritedFrom={inherited ? parentLabel : null}
                    />
                  )
                })}
              </div>
            )}
          </section>
        )
      })}

      {/* Removed from parent (§20.1: inherited vs removed per item) */}
      {hasRemoved && (
        <section>
          <div className="mb-2 flex items-center gap-2 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
            <span>
              Removed from {parentLabel} · {removedEnvPrimitives.length + removedMachineItems.length}
            </span>
          </div>
          <div className="overflow-hidden rounded-xl border border-border-subtle bg-layer-1/30">
            <ul className="divide-y divide-border-subtle text-xs">
              {removedEnvPrimitives.map((p, i) => (
                <li key={`rm-prim-${i}`} className="flex items-center justify-between gap-3 px-3 py-2 text-fg-tertiary">
                  <span className="truncate font-mono line-through">{describeRemovedPrimitive(p)}</span>
                  <Badge variant="outline" className="shrink-0 border-danger-border/60 bg-danger-bg/50 text-[10px] font-medium text-danger">
                    removed
                  </Badge>
                </li>
              ))}
              {removedMachineItems.map((item, i) => (
                <li key={`rm-inv-${i}`} className="flex items-center justify-between gap-3 px-3 py-2 text-fg-tertiary">
                  <div className="min-w-0 flex-1">
                    <span className="mr-1.5 rounded bg-layer-2 px-1.5 py-0.5 font-sans text-[10px] font-medium text-fg-secondary">
                      {inventoryKindLabel(item.kind)}
                    </span>
                    <span className="font-mono line-through">{item.name}</span>
                    {item.paths.length > 0 && (
                      <span className="ml-2 font-mono text-[10px] text-fg-tertiary">{item.paths.join(', ')}</span>
                    )}
                  </div>
                  <Badge variant="outline" className="shrink-0 border-danger-border/60 bg-danger-bg/50 text-[10px] font-medium text-danger">
                    removed
                  </Badge>
                </li>
              ))}
            </ul>
          </div>
        </section>
      )}

      {/* Policy summary footer */}
      <section data-env-policy-card="" className="rounded-xl border border-border-subtle bg-layer-1/40 p-3.5 text-xs">
        <div className="mb-1.5 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Policy</div>
        <div data-env-confinement="" className="mb-2 flex items-center gap-1.5 text-xs font-medium text-foreground">
          {effectiveGuard === 'sandboxed' ? (
            <>
              <Shield className="size-3.5 shrink-0 text-info" />
              <span>Sandboxed — a chat with this on is confined to it</span>
            </>
          ) : effectiveGuard === 'vm' ? (
            <>
              <Shield className="size-3.5 shrink-0 text-info" />
              <span>VM — a chat with this on runs inside a sandbox VM</span>
            </>
          ) : (
            <span className="text-fg-secondary">Not sandboxed</span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-fg-secondary">
          <span>
            Rules: <strong className="font-medium text-foreground">{POLICY_RULES_LABEL[env.policy.rules]}</strong>
          </span>
          <span>
            Network: <strong className="font-medium text-foreground">{FENCE_META[fence].label}</strong>
          </span>
          <span>
            Auto-off: <strong className="font-medium text-foreground">{env.policy.auto_off ?? 'none'}</strong>
          </span>
          <span>
            Subagents: <strong className="font-medium text-foreground">{env.policy.inherit_to_subagents ? 'inherit' : 'isolated'}</strong>
          </span>
        </div>
        <p className="mt-1.5 text-[11px] text-fg-tertiary">{FENCE_META[fence].description}</p>
        {hiddenPaths.length > 0 && (
          <div data-env-hidden-paths="" className="mt-3 border-t border-border-subtle pt-2.5">
            <button
              type="button"
              aria-expanded={hiddenOpen}
              onClick={() => setHiddenOpen((v) => !v)}
              className="flex w-full items-center gap-1.5 text-left text-xs font-medium text-foreground hover:text-foreground/80"
            >
              {hiddenOpen ? (
                <ChevronDown className="size-3.5 shrink-0 text-fg-tertiary" />
              ) : (
                <ChevronRight className="size-3.5 shrink-0 text-fg-tertiary" />
              )}
              <span>Hidden from the chat</span>
              <span className="font-mono text-[11px] font-normal text-fg-tertiary">({hiddenPaths.length})</span>
            </button>
            <p className="mt-1 pl-5 text-[11px] text-fg-tertiary">
              Credential locations on this machine this environment doesn&apos;t list. Add a path to keep one.
            </p>
            {hiddenOpen && (
              <ul className="mt-2 ml-5 flex flex-wrap gap-1.5">
                {hiddenPaths.map((p) => (
                  <li
                    key={p}
                    className="rounded border border-border-subtle bg-layer-2/60 px-1.5 py-0.5 font-mono text-[11px] text-fg-secondary"
                  >
                    {p}
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </section>
    </div>
  )
}

function InheritedTag({ parentLabel }: { parentLabel: string }) {
  return (
    <span className="rounded border border-border-subtle bg-layer-2/70 px-1.5 py-0.5 font-sans text-[10px] font-normal text-fg-secondary">
      inherited from {parentLabel}
    </span>
  )
}

function describeRemovedPrimitive(p: Primitive): string {
  switch (p.kind) {
    case 'var':
      return `${p.key}=${p.value}`
    case 'secret':
      return `${p.key} ← ${p.ref}`
    case 'file':
      return `${p.filename}${p.env ? ` (${p.env})` : ''}`
    case 'path':
      return `${p.glob} [${p.access}]`
    case 'host':
      return p.rule
    case 'mcp':
      return `mcp: ${p.server}`
    case 'login':
      return `login: ${p.name}`
    case 'socket':
      return p.path
    case 'keychain':
      return 'OS Keychain'
  }
}

function PrimitivePill({
  primitive,
  hit,
  inheritedFrom,
}: {
  primitive: Primitive
  hit: CheckItem | null
  inheritedFrom: string | null
}) {
  return (
    <div className="inline-flex max-w-full items-center gap-2 rounded-lg border border-border-subtle bg-layer-1/70 px-2.5 py-1.5 text-xs">
      {primitive.kind === 'file' && (
        <>
          <span className="truncate font-mono font-medium text-foreground">{primitive.filename}</span>
          {primitive.env && <span className="font-mono text-[11px] text-fg-tertiary">{primitive.env}</span>}
        </>
      )}
      {primitive.kind === 'path' && (
        <>
          <span className="truncate font-mono font-medium text-foreground">{primitive.glob}</span>
          <span className="text-[11px] text-fg-tertiary">{primitive.access === 'readwrite' ? 'read-write' : 'read'}</span>
        </>
      )}
      {primitive.kind === 'mcp' && (
        <>
          <span className="truncate font-medium text-foreground">{primitive.server}</span>
          {primitive.env && Object.keys(primitive.env).length > 0 && (
            <span className="font-mono text-[11px] text-fg-tertiary">
              {Object.keys(primitive.env).length} env override{Object.keys(primitive.env).length === 1 ? '' : 's'}
            </span>
          )}
        </>
      )}
      {primitive.kind === 'socket' && (
        <>
          <span className="truncate font-mono font-medium text-foreground">{primitive.path}</span>
          <span className="text-[11px] text-fg-tertiary">
            {primitive.path.includes('docker.sock') ? 'equivalent to root' : 'unix socket'}
          </span>
        </>
      )}
      {primitive.kind === 'keychain' && (
        <>
          <span className="font-medium text-warning">OS Keychain</span>
          <span className="text-[11px] text-fg-tertiary">high risk</span>
        </>
      )}
      {inheritedFrom && <InheritedTag parentLabel={inheritedFrom} />}
      {hit && (
        <span
          title={hit.detail}
          className={cn('font-semibold', hit.ok ? 'text-success' : 'text-danger')}
        >
          {hit.ok ? '✓' : '✗'}
        </span>
      )}
    </div>
  )
}

function CheckMark({ hit, label }: { hit: CheckItem | null; label: string }) {
  if (hit) {
    return (
      <span
        title={hit.detail}
        className={cn('inline-flex items-center gap-1 font-sans text-[11px] font-medium', hit.ok ? 'text-success' : 'text-danger')}
      >
        {hit.ok ? <Check className="size-3" /> : <X className="size-3" />}
        {hit.detail}
      </span>
    )
  }
  return <span className="font-sans text-[11px] text-fg-tertiary">{label}</span>
}

function EffectiveAccessTab({ env }: { env: Environment }) {
  const api = useEnvironmentsApi()
  const [kind, setKind] = useState<'host' | 'path'>('host')
  const [write, setWrite] = useState(false)
  const [target, setTarget] = useState('')
  const [result, setResult] = useState<{ query: ExplainTarget; res: ExplainResult } | null>(null)

  const explain = useAction(
    async (query: ExplainTarget) => {
      const res = await api.explain_environment(env.name, query)
      return { query, res }
    },
    {
      onSuccess: (out) => setResult(out),
    },
  )

  const submit = (rawTarget?: string, overrideKind?: 'host' | 'path', overrideWrite?: boolean) => {
    const t = (rawTarget ?? target).trim()
    if (!t) return
    const k = overrideKind ?? kind
    const w = overrideWrite ?? write
    const query: ExplainTarget = k === 'host' ? { kind: 'host', target: t } : { kind: 'path', target: t, write: w }
    if (rawTarget !== undefined) setTarget(rawTarget)
    if (overrideKind !== undefined) setKind(overrideKind)
    if (overrideWrite !== undefined) setWrite(overrideWrite)
    explain.mutate(query)
  }

  const samples: { label: string; kind: 'host' | 'path'; target: string; write?: boolean }[] = [
    { label: '169.254.169.254:80 (metadata)', kind: 'host', target: '169.254.169.254:80' },
    { label: '~/.ssh/id_ed25519', kind: 'path', target: '~/.ssh/id_ed25519', write: false },
  ]
  const firstHost = env.primitives.find((p): p is Extract<Primitive, { kind: 'host' }> => p.kind === 'host' && !p.rule.startsWith('!'))
  if (firstHost) {
    const example = firstHost.rule.replace(/^\*\./, 'api.')
    samples.unshift({ label: example, kind: 'host', target: example })
  }

  return (
    <div className="flex flex-col gap-4">
      <p className="text-xs text-fg-secondary">
        Test whether a host or filesystem path is allowed or denied by <span className="font-mono text-foreground">{env.name}</span>, using the exact same evaluator as <span className="font-mono">env_test</span> and the guard proxy.
      </p>

      <form
        className="flex flex-wrap items-center gap-2"
        onSubmit={(e) => {
          e.preventDefault()
          submit()
        }}
      >
        <div className="inline-flex overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
          <button
            type="button"
            onClick={() => setKind('host')}
            className={cn(
              'px-3 py-1.5 text-xs font-medium',
              kind === 'host' ? 'bg-foreground text-background' : 'text-fg-secondary hover:bg-layer-2',
            )}
          >
            Host
          </button>
          <button
            type="button"
            onClick={() => setKind('path')}
            className={cn(
              'border-l border-border-subtle px-3 py-1.5 text-xs font-medium',
              kind === 'path' ? 'bg-foreground text-background' : 'text-fg-secondary hover:bg-layer-2',
            )}
          >
            Path
          </button>
        </div>

        {kind === 'path' && (
          <div className="inline-flex overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
            <button
              type="button"
              onClick={() => setWrite(false)}
              className={cn(
                'px-2.5 py-1.5 text-xs font-medium',
                !write ? 'bg-layer-3 text-foreground' : 'text-fg-secondary hover:bg-layer-2',
              )}
            >
              read
            </button>
            <button
              type="button"
              onClick={() => setWrite(true)}
              className={cn(
                'border-l border-border-subtle px-2.5 py-1.5 text-xs font-medium',
                write ? 'bg-layer-3 text-foreground' : 'text-fg-secondary hover:bg-layer-2',
              )}
            >
              write
            </button>
          </div>
        )}

        <Input
          placeholder={kind === 'host' ? 'sts.us-east-1.amazonaws.com:443' : '~/work/acme-infra/main.tf'}
          className="min-w-[220px] flex-1 font-mono text-xs"
          value={target}
          onChange={(e) => setTarget(e.target.value)}
        />

        <Button type="submit" size="sm" disabled={!target.trim() || explain.isPending}>
          {explain.isPending ? 'Checking…' : 'Explain'}
        </Button>
      </form>

      <div className="flex flex-wrap items-center gap-1.5 text-xs">
        <span className="text-fg-tertiary">Try:</span>
        {samples.map((s) => (
          <button
            key={`${s.kind}:${s.target}`}
            type="button"
            onClick={() => submit(s.target, s.kind, s.write ?? false)}
            className="rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-[11px] text-fg-secondary hover:bg-layer-2 hover:text-foreground"
          >
            {s.label}
          </button>
        ))}
      </div>

      {result && (() => {
        const details = parseExplainDetails(result.res)
        return (
          <div
            className={cn(
              'rounded-xl border p-4',
              result.res.decision === 'allow'
                ? 'border-success-border bg-success-bg'
                : 'border-danger-border bg-danger-bg',
            )}
          >
            <div className="flex flex-wrap items-center gap-2">
              {result.res.decision === 'allow' ? (
                <ShieldCheck className="size-4 text-success" />
              ) : (
                <ShieldAlert className="size-4 text-danger" />
              )}
              <span className={cn('text-sm font-semibold uppercase', result.res.decision === 'allow' ? 'text-success' : 'text-danger')}>
                {result.res.decision}
              </span>
              <span className="font-mono text-xs text-foreground">
                {result.query.target}
                {result.query.kind === 'path' ? ` (${result.query.write ? 'write' : 'read'})` : ''}
              </span>
              {details.relayLabel && (
                <Badge
                  variant="outline"
                  className="ml-auto border-info-border bg-info-bg font-mono text-[11px] font-medium text-info"
                >
                  {details.relayLabel}
                </Badge>
              )}
            </div>
            <dl className="mt-2.5 grid grid-cols-[max-content_1fr] gap-x-3 gap-y-1 text-xs">
              <dt className="text-fg-secondary">Matching rule</dt>
              <dd className="font-mono text-foreground">{result.res.rule ?? '—'}</dd>
              <dt className="text-fg-secondary">Reason</dt>
              <dd className="text-foreground">{result.res.reason}</dd>
              {details.relayLabel && (
                <>
                  <dt className="text-fg-secondary">Relay</dt>
                  <dd className="font-mono text-foreground">{details.relayLabel}</dd>
                </>
              )}
            </dl>
            {details.isPortWide && (
              <div
                data-port-wide-warning=""
                className="mt-3 flex items-start gap-2 rounded-lg border border-warning-border bg-warning-bg px-3 py-2 text-xs text-warning"
              >
                <AlertTriangle className="mt-0.5 size-3.5 shrink-0" />
                <span>
                  <strong>Port-wide enforcement:</strong> this host rule is enforced at the port level rather than exact-host. Prefer an explicit <span className="font-mono">host:port</span> rule so the loopback relay can enforce the exact host.
                </span>
              </div>
            )}
          </div>
        )
      })()}
    </div>
  )
}

function ChecksTab({ env, running, onRun }: { env: Environment; running: boolean; onRun: () => void }) {
  const report = env.checks
  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="text-xs text-fg-secondary">
          {report ? (
            <>
              Last run <span className="font-mono text-foreground">{new Date(report.ran_at).toLocaleString()}</span> ·{' '}
              <span className={cn('font-semibold', report.passed ? 'text-success' : 'text-danger')}>
                {report.passed ? 'passed' : 'failed'}
              </span>
            </>
          ) : (
            'No checks have been run on this environment yet.'
          )}
        </div>
        <Button size="sm" variant="outline" disabled={running} onClick={onRun}>
          <Play className="size-3.5" /> {running ? 'Running checks…' : 'Run checks'}
        </Button>
      </div>

      {report && report.items.length > 0 ? (
        <div className="overflow-hidden rounded-xl border border-border-subtle bg-layer-1/60">
          <div className="divide-y divide-border-subtle">
            {report.items.map((item, i) => (
              <div key={`${item.kind}-${item.target}-${i}`} className="flex items-start gap-3 px-3.5 py-2.5 text-xs">
                <span className={cn('mt-0.5 shrink-0 font-semibold', item.ok ? 'text-success' : 'text-danger')}>
                  {item.ok ? <Check className="size-3.5" /> : <X className="size-3.5" />}
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <Badge variant="outline" className="font-mono text-[10px] font-normal">
                      {item.kind}
                    </Badge>
                    <span className="break-all font-mono text-foreground">{item.target}</span>
                  </div>
                  <div className="mt-1 text-fg-secondary">{item.detail}</div>
                </div>
              </div>
            ))}
          </div>
        </div>
      ) : (
        <Empty>Run checks to verify command probes, denied paths, and denied hosts in an isolated test materialization.</Empty>
      )}
    </div>
  )
}

function HistoryTab({ env }: { env: Environment }) {
  const createdByAgent = env.created_by.startsWith('agent:')
  const creatorSession = createdByAgent ? env.created_by.slice('agent:'.length) : null

  return (
    <div className="flex flex-col gap-3 rounded-xl border border-border-subtle bg-layer-1/60 p-4 text-xs">
      <dl className="grid grid-cols-[140px_1fr] gap-x-4 gap-y-2.5">
        <dt className="text-fg-secondary">Name</dt>
        <dd className="font-mono text-foreground">{env.name}</dd>

        <dt className="text-fg-secondary">Parent</dt>
        <dd>
          <Link
            to="/vault/environments/$name"
            params={{ name: env.parent || MACHINE_ENV_NAME }}
            className="font-mono text-fg-accent hover:underline"
          >
            {parentDisplayName(env.parent)}
          </Link>
        </dd>

        <dt className="text-fg-secondary">Storage file</dt>
        <dd className="font-mono text-foreground">environments/{env.name}.yaml (mesh-replicated)</dd>

        <dt className="text-fg-secondary">Status</dt>
        <dd>
          <EnvStatusBadge status={env.status} />
        </dd>

        <dt className="text-fg-secondary">Created by</dt>
        <dd className="font-mono text-foreground">
          {creatorSession ? (
            <Link to="/c/$session" params={{ session: creatorSession }} className="text-fg-accent hover:underline">
              {env.created_by}
            </Link>
          ) : (
            env.created_by || 'human'
          )}
        </dd>

        <dt className="text-fg-secondary">Last checks</dt>
        <dd className="text-foreground">
          {env.checks ? `${new Date(env.checks.ran_at).toLocaleString()} (${env.checks.passed ? 'passed' : 'failed'})` : 'never run'}
        </dd>

        {(env.revision != null || env.approved_revision != null) && (
          <>
            <dt className="text-fg-secondary">Revision</dt>
            <dd className="font-mono text-foreground">
              rev {env.revision ?? 0}
              {env.approved_revision != null ? ` · approved rev ${env.approved_revision}` : ''}
            </dd>
          </>
        )}
      </dl>
    </div>
  )
}

function UsedByTab({ envName, activeSessions }: { envName: string; activeSessions: readonly string[] }) {
  const machines = useSettingsMachines()
  const scopedApi = useApi()
  // 232 §25: `list_sessions` is mesh-wide (not forwardable via `engine_call`) and
  // `set_session_environments` already routes to the session's owner engine on the connected engine.
  const hubApi = machines?.api ?? scopedApi
  const invalidate = useInvalidateEnvironments()
  const canListSessions = useQuerySupport(['list_sessions'])
  const sessions = useQuery({
    enabled: canListSessions,
    queryKey: queryKeys.sessions,
    queryFn: () => hubApi.list_sessions(),
  })

  const turnOff = useAction((sessionId: string) => hubApi.set_session_environments(sessionId, envName, false), {
    onSuccess: (_state, sessionId) => {
      invalidate(envName, sessionId)
      notify.success(`Turned off ${envName} in session`)
    },
  })

  if (activeSessions.length === 0) {
    return <Empty>No sessions currently have {envName} turned on.</Empty>
  }

  return (
    <ul className="divide-y divide-border-subtle overflow-hidden rounded-xl border border-border-subtle bg-layer-1/60">
      {activeSessions.map((sessionId) => {
        const row = sessions.data?.find((s) => s.id === sessionId)
        const label = row ? chatName(row) : sessionId
        return (
          <li key={sessionId} className="flex items-center justify-between gap-3 px-3.5 py-2.5">
            <div className="min-w-0 flex-1">
              <Link
                to="/c/$session"
                params={{ session: sessionId }}
                className="block truncate text-sm font-medium text-fg-accent hover:underline"
              >
                {label}
              </Link>
              <div className="truncate font-mono text-[11px] text-fg-tertiary">{sessionId}</div>
            </div>
            <Button
              size="sm"
              variant="outline"
              disabled={turnOff.isPending}
              onClick={() => turnOff.mutate(sessionId)}
            >
              <Power className="size-3.5" /> Turn off
            </Button>
          </li>
        )
      })}
    </ul>
  )
}
