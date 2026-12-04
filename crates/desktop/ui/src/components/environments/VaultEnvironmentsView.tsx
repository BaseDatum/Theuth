import { Link, useNavigate } from '@tanstack/react-router'
import {
  Archive,
  ArchiveRestore,
  Check,
  ChevronDown,
  ChevronRight,
  Laptop,
  Plus,
  Trash2,
} from 'lucide-react'
import { useState } from 'react'
import { MachinePicker } from '@/components/settings/MachinePicker'
import { isRemote, useSettingsMachines } from '@/components/settings/machine-target'
import { Empty, Section, errorText, useAction } from '@/components/settings/shared'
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
import { notify } from '@/lib/notify'
import { Unavailable } from '@/rpc/capabilities'
import {
  formatEnvError,
  isEnvUnsupported,
  remotePressTooltip,
  useEnvironmentsApi,
  useEnvironmentsList,
  useInvalidateEnvironments,
  useMachineInventory,
} from './api'
import {
  EnvChecksBadge,
  EnvColorDot,
  EnvFenceBadge,
  EnvRulesBadge,
  EnvSandboxedBadge,
  EnvStatusBadge,
  LoginStatusBadge,
} from './Badges'
import { PickedMachineScope } from './EnvironmentDetailPage'
import { MACHINE_ENV_NAME, parentDisplayName, summarizePrimitiveCounts } from './helpers'
import { NewFromParentDialog } from './NewFromParentDialog'
import type { EnvironmentSummary } from './types'

/**
 * 232 §10, §20, §21.3, §25: Vault › Environments tab (`/vault/environments`).
 * Wraps the environments manager in `PickedMachineScope` and displays the per-machine
 * `MachinePicker` when multiple machines are available so every action targets the picked engine.
 */
export function VaultEnvironmentsView() {
  return (
    <PickedMachineScope>
      <div data-vault-environments-view className="min-h-0 min-w-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-[820px] px-4 pt-4 pb-8 md:px-6">
          <VaultEnvironmentsToolbar />
          <EnvironmentsList />
        </div>
      </div>
    </PickedMachineScope>
  )
}

function VaultEnvironmentsToolbar() {
  const machines = useSettingsMachines()
  if (!machines || machines.machines.length < 2) return null
  return (
    <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
      <span className="text-xs text-fg-secondary">
        Environments are per machine.
      </span>
      <MachinePicker className="h-7 w-auto max-w-[240px] text-xs" />
    </div>
  )
}

/**
 * Per-machine environments list and management controls (Machine root, approved environments,
 * drafts, collapsible archived section, create/narrow/approve/archive/unarchive/delete).
 * Clicking any row opens `/vault/environments/$name` (or `/vault/environments/machine`).
 */
export function EnvironmentsList() {
  const api = useEnvironmentsApi()
  const machines = useSettingsMachines()
  const remoteTarget = isRemote(machines?.target ?? null) ? machines!.target : null
  const remoteTip = remoteTarget ? remotePressTooltip(remoteTarget.name) : undefined
  const navigate = useNavigate()
  const invalidate = useInvalidateEnvironments()
  const list = useEnvironmentsList()
  const machineInventory = useMachineInventory()

  const [creatingParent, setCreatingParent] = useState<string | null>(null)
  const [deleting, setDeleting] = useState<EnvironmentSummary | null>(null)
  const [archivedOpen, setArchivedOpen] = useState(false)

  const approve = useAction((name: string) => api.approve_environment(name), {
    onSuccess: (env) => {
      invalidate(env.name)
      notify.success(`Approved ${env.title}`)
    },
    onError: (e) => notify.error(formatEnvError(e, remoteTarget?.name)),
  })

  const archive = useAction((name: string) => api.archive_environment(name), {
    onSuccess: (env) => {
      invalidate(env.name)
      notify.success(`Archived ${env.title}`)
    },
  })

  const unarchive = useAction((name: string) => api.unarchive_environment(name), {
    onSuccess: (env) => {
      invalidate(env.name)
      notify.success(`Unarchived ${env.title}`)
    },
    onError: (e) => notify.error(formatEnvError(e, remoteTarget?.name)),
  })

  const remove = useAction((name: string) => api.delete_environment(name), {
    onSuccess: (res, name) => {
      invalidate(name)
      setDeleting(null)
      const detached = res.detached_sessions.length
      notify.success(
        detached > 0
          ? `Deleted ${name} (paused or detached in ${detached} session${detached === 1 ? '' : 's'})`
          : `Deleted ${name}`,
      )
    },
  })

  if (list.isError && isEnvUnsupported(list.error)) return <Unavailable />

  const items = list.data ?? []
  const isArchived = (e: EnvironmentSummary) => e.status === 'archived' || Boolean(e.archived)
  const approved = items.filter((e) => !isArchived(e) && e.status === 'approved')
  const drafts = items.filter((e) => !isArchived(e) && e.status === 'draft')
  const archived = items.filter(isArchived)

  const inv = machineInventory.data
  const invCount = inv?.items.length ?? 0
  const invScanned =
    inv && inv.scanned_at_ms > 0
      ? `scanned ${new Date(inv.scanned_at_ms).toLocaleDateString()}`
      : 'not scanned yet'

  return (
    <>
      <p className="mb-6 rounded-lg border border-border-subtle px-3 py-2 text-[13px] text-fg-secondary">
        Environments narrow what an agent can touch — starting from <strong>Machine</strong> and removing credentials, paths, hosts, or MCP servers. Agents can draft them, but only you can approve or turn one on.
      </p>

      <Section
        title="Environments"
        actions={
          <Button size="sm" onClick={() => setCreatingParent(MACHINE_ENV_NAME)}>
            <Plus className="size-3.5" /> New environment
          </Button>
        }
      >
        {/* Machine root environment — always shown first (§20.1) */}
        <div className="divide-y divide-border-subtle">
          <div className="flex items-center gap-3 py-3">
            <Link
              to="/vault/environments/$name"
              params={{ name: MACHINE_ENV_NAME }}
              className="group flex min-w-0 flex-1 items-center gap-3 rounded-lg py-0.5 outline-none focus-visible:ring-2 focus-visible:ring-ring"
            >
              <Laptop className="size-4 shrink-0 text-fg-secondary" />
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="truncate text-sm font-medium text-foreground group-hover:underline">Machine</span>
                  <span className="font-mono text-xs text-fg-tertiary">machine</span>
                  <Badge variant="outline" className="border-border-subtle text-[11px] font-medium text-fg-secondary">
                    root
                  </Badge>
                  <EnvFenceBadge fence="open" />
                </div>
                <div className="mt-1 flex flex-wrap items-center gap-x-2.5 gap-y-0.5 text-xs text-fg-secondary">
                  <span>Everything on this computer</span>
                  {inv && (
                    <>
                      <span>·</span>
                      <span>
                        {invCount} discovered item{invCount === 1 ? '' : 's'}
                      </span>
                      <span>·</span>
                      <span>{invScanned}</span>
                    </>
                  )}
                </div>
              </div>
              <ChevronRight className="size-4 shrink-0 text-fg-tertiary transition-transform group-hover:translate-x-0.5" />
            </Link>
            <Button
              size="sm"
              variant="outline"
              onClick={() => setCreatingParent(MACHINE_ENV_NAME)}
            >
              <Plus className="size-3.5" /> New from Machine
            </Button>
          </div>

          {list.isPending && <Empty>Loading environments…</Empty>}
          {list.isError && (
            <p className="py-3 text-sm text-danger">Could not load environments: {errorText(list.error)}</p>
          )}
          {!list.isPending && !list.isError && approved.length === 0 && drafts.length === 0 && archived.length === 0 && (
            <Empty>
              No child environments yet. Create one from Machine above or ask an agent in any chat to discover your local profiles and draft one.
            </Empty>
          )}

          {approved.map((env) => (
            <EnvRow
              key={env.name}
              env={env}
              archiving={archive.isPending}
              onArchive={() => archive.mutate(env.name)}
              onNewChild={() => setCreatingParent(env.name)}
              onDelete={() => setDeleting(env)}
            />
          ))}
        </div>
      </Section>

      {drafts.length > 0 && (
        <Section title={`Drafts (${drafts.length})`}>
          <div className="divide-y divide-border-subtle">
            {drafts.map((env) => (
              <EnvRow
                key={env.name}
                env={env}
                approving={approve.isPending}
                archiving={archive.isPending}
                remoteTip={remoteTip}
                onApprove={() => approve.mutate(env.name)}
                onArchive={() => archive.mutate(env.name)}
                onDelete={() => setDeleting(env)}
              />
            ))}
          </div>
        </Section>
      )}

      {archived.length > 0 && (
        <div className="mt-6 rounded-xl border border-border-subtle bg-layer-1/30">
          <button
            type="button"
            aria-expanded={archivedOpen}
            onClick={() => setArchivedOpen((v) => !v)}
            className="flex w-full items-center gap-2 px-3.5 py-2.5 text-xs font-medium text-fg-secondary hover:text-foreground"
          >
            {archivedOpen ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
            <Archive className="size-3.5" />
            <span>Archived ({archived.length})</span>
            <span className="ml-auto text-[11px] text-fg-tertiary">cannot be activated until unarchived</span>
          </button>
          {archivedOpen && (
            <div className="divide-y divide-border-subtle border-t border-border-subtle px-3.5">
              {archived.map((env) => (
                <EnvRow
                  key={env.name}
                  env={env}
                  unarchiving={unarchive.isPending}
                  remoteTip={remoteTip}
                  onUnarchive={() => unarchive.mutate(env.name)}
                  onDelete={() => setDeleting(env)}
                />
              ))}
            </div>
          )}
        </div>
      )}

      <NewFromParentDialog
        open={creatingParent !== null}
        initialParent={creatingParent ?? MACHINE_ENV_NAME}
        onOpenChange={(open) => !open && setCreatingParent(null)}
        onCreated={(name) => {
          setCreatingParent(null)
          invalidate(name)
          void navigate({ to: '/vault/environments/$name', params: { name } })
        }}
      />

      <AlertDialog open={deleting !== null} onOpenChange={(open) => !open && setDeleting(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete environment “{deleting?.title}”?</AlertDialogTitle>
            <AlertDialogDescription>
              This removes <span className="font-mono">{deleting?.name}.yaml</span> from this machine.
              {deleting && deleting.active_sessions.length > 0
                ? ` It is currently active in ${deleting.active_sessions.length} session${deleting.active_sessions.length === 1 ? '' : 's'} — those sessions will pause fail-closed until another environment is chosen.`
                : ''}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={remove.isPending}>Cancel</AlertDialogCancel>
            <AlertDialogAction
              disabled={remove.isPending}
              onClick={() => deleting && remove.mutate(deleting.name)}
              className="bg-danger text-white hover:bg-danger/90"
            >
              {remove.isPending ? 'Deleting…' : 'Delete'}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}

function EnvRow({
  env,
  approving,
  archiving,
  unarchiving,
  remoteTip,
  onApprove,
  onArchive,
  onUnarchive,
  onNewChild,
  onDelete,
}: {
  env: EnvironmentSummary
  approving?: boolean
  archiving?: boolean
  unarchiving?: boolean
  remoteTip?: string
  onApprove?: () => void
  onArchive?: () => void
  onUnarchive?: () => void
  onNewChild?: () => void
  onDelete: () => void
}) {
  const activeCount = env.active_sessions.length
  const archived = env.status === 'archived' || Boolean(env.archived)
  return (
    <div className="flex items-center gap-3 py-3">
      <Link
        to="/vault/environments/$name"
        params={{ name: env.name }}
        className="group flex min-w-0 flex-1 items-center gap-3 rounded-lg py-0.5 outline-none focus-visible:ring-2 focus-visible:ring-ring"
      >
        <EnvColorDot color={env.color} className="size-2.5" />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <span className="truncate text-sm font-medium text-foreground group-hover:underline">{env.title}</span>
            {env.title !== env.name && <span className="font-mono text-xs text-fg-tertiary">{env.name}</span>}
            <EnvStatusBadge status={archived ? 'archived' : env.status} />
            <EnvSandboxedBadge guard={env.guard} />
            <EnvRulesBadge rules={env.rules} />
            <EnvFenceBadge fence={env.fence} />
            {env.needs_login && !archived && <LoginStatusBadge state="expired" />}
          </div>
          <div className="mt-1 flex flex-wrap items-center gap-x-2.5 gap-y-0.5 text-xs text-fg-secondary">
            <span>from {parentDisplayName(env.parent)}</span>
            <span>·</span>
            <span>{summarizePrimitiveCounts(env.primitive_counts)}</span>
            {env.auto_off && <span>· auto-off {env.auto_off}</span>}
            <span>·</span>
            <EnvChecksBadge passed={env.checks_passed} />
            {activeCount > 0 && (
              <span className="font-medium text-foreground">
                · active in {activeCount} session{activeCount === 1 ? '' : 's'}
              </span>
            )}
          </div>
        </div>
        <ChevronRight className="size-4 shrink-0 text-fg-tertiary transition-transform group-hover:translate-x-0.5" />
      </Link>

      <div className="flex shrink-0 items-center gap-1.5">
        {env.status === 'draft' && !archived && onApprove && (
          <Button size="sm" variant="default" disabled={approving || Boolean(remoteTip)} title={remoteTip} onClick={onApprove}>
            <Check className="size-3.5" /> Approve
          </Button>
        )}
        {!archived && onNewChild && (
          <Button
            size="sm"
            variant="ghost"
            title={`New environment from ${env.title}`}
            onClick={onNewChild}
            className="h-8 px-2 text-xs text-fg-secondary hover:text-foreground"
          >
            <Plus className="size-3.5" /> Narrow
          </Button>
        )}
        {archived && onUnarchive ? (
          <Button size="sm" variant="outline" disabled={unarchiving || Boolean(remoteTip)} title={remoteTip} onClick={onUnarchive}>
            <ArchiveRestore className="size-3.5" /> Unarchive
          </Button>
        ) : (
          !archived &&
          onArchive && (
            <Button
              size="icon"
              variant="ghost"
              aria-label={`Archive ${env.name}`}
              title={`Archive ${env.name}`}
              disabled={archiving}
              className="size-8 text-fg-tertiary hover:text-foreground"
              onClick={onArchive}
            >
              <Archive className="size-3.5" />
            </Button>
          )
        )}
        <Button
          size="icon"
          variant="ghost"
          aria-label={`Delete ${env.name}`}
          className="size-8 text-fg-tertiary hover:text-danger"
          onClick={onDelete}
        >
          <Trash2 className="size-3.5" />
        </Button>
      </div>
    </div>
  )
}
