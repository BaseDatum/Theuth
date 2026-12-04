import { Link, useNavigate } from '@tanstack/react-router'
import { ArrowLeft, Check, Clock, Copy, Laptop, MessageSquarePlus, Plus, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { MachinePicker } from '@/components/settings/MachinePicker'
import { Empty, errorText } from '@/components/settings/shared'
import { useInsideTile } from '@/components/tiles/tile-context'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { notify } from '@/lib/notify'
import { Unavailable } from '@/rpc/capabilities'
import { isEnvUnsupported, useInvalidateEnvironments, useMachineInventory } from './api'
import { EnvFenceBadge } from './Badges'
import { FENCE_META, MACHINE_ENV_NAME, RESCAN_MACHINE_PROMPT, groupInventoryItems } from './helpers'
import { NewFromParentDialog } from './NewFromParentDialog'

/**
 * 232 §20.1 & §23.1: Machine environment page (`/vault/environments/machine`).
 * Shows the implicit top-level environment representing everything on this computer:
 * discovered inventory grouped by kind (metadata only, never values), scanned timestamp,
 * "Ask agent to rescan" prompt hand-off, and "New environment from Machine".
 */
export function MachineEnvironmentPage() {
  const insideTile = useInsideTile()
  const navigate = useNavigate()
  const invalidate = useInvalidateEnvironments()
  const inventoryQuery = useMachineInventory()

  const [creating, setCreating] = useState(false)
  const [rescanOpen, setRescanOpen] = useState(false)
  const [copied, setCopied] = useState(false)

  const inventory = inventoryQuery.data
  const groups = useMemo(() => groupInventoryItems(inventory?.items ?? []), [inventory?.items])

  const copyRescanPrompt = async () => {
    try {
      await navigator.clipboard.writeText(RESCAN_MACHINE_PROMPT)
      setCopied(true)
      notify.success('Copied rescan prompt — paste it into any chat')
      setTimeout(() => setCopied(false), 2000)
    } catch {
      notify.error('Could not copy prompt')
    }
  }

  if (inventoryQuery.isError && isEnvUnsupported(inventoryQuery.error)) return <Unavailable />

  const scannedLabel =
    inventory && inventory.scanned_at_ms > 0
      ? new Date(inventory.scanned_at_ms).toLocaleString()
      : 'Not scanned yet'

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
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
          <Laptop className="size-4 shrink-0 text-fg-secondary" />
          <h1 className="text-base font-semibold text-foreground">Machine</h1>
          <span className="font-mono text-xs text-fg-tertiary">{MACHINE_ENV_NAME}</span>
          <Badge variant="outline" className="border-border-subtle text-[11px] font-medium text-fg-secondary">
            root
          </Badge>
          <EnvFenceBadge fence="open" />

          <div className="ml-auto flex flex-wrap items-center gap-1.5">
            <Button size="sm" variant="outline" onClick={() => setRescanOpen((v) => !v)}>
              <RefreshCw className="size-3.5" /> Ask agent to rescan
            </Button>
            <Button size="sm" onClick={() => setCreating(true)}>
              <Plus className="size-3.5" /> New from Machine
            </Button>
          </div>
        </div>

        <div className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-xs text-fg-secondary">
          <span>Everything on this computer — a bare chat runs in Machine.</span>
          {inventory?.engine && (
            <span>
              engine: <strong className="font-mono font-medium text-foreground">{inventory.engine}</strong>
            </span>
          )}
          <span className="inline-flex items-center gap-1">
            <Clock className="size-3" /> scanned:{' '}
            <strong className="font-medium text-foreground">{scannedLabel}</strong>
          </span>
        </div>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4 md:px-6">
        <div className="mx-auto flex w-full max-w-[780px] flex-col gap-5">
          {rescanOpen && (
            <div className="flex flex-col gap-2.5 rounded-xl border border-info-border bg-info-bg/50 p-3.5 text-xs">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="font-semibold text-foreground">Ask an agent to rescan this machine</span>
                <div className="flex items-center gap-1.5">
                  <Button size="sm" variant="outline" className="h-7 text-xs" onClick={() => void copyRescanPrompt()}>
                    {copied ? <Check className="size-3 text-success" /> : <Copy className="size-3" />}
                    {copied ? 'Copied' : 'Copy prompt'}
                  </Button>
                  <Button size="sm" variant="ghost" className="h-7 text-xs" asChild>
                    <Link to="/new">
                      <MessageSquarePlus className="size-3" /> Open new chat
                    </Link>
                  </Button>
                </div>
              </div>
              <p className="text-fg-secondary">
                Paste this prompt into any chat to refresh the discovered inventory (metadata only — no secret values are ever read or stored):
              </p>
              <pre className="overflow-x-auto rounded-lg border border-border-subtle bg-layer-1 p-2.5 font-mono text-[11px] leading-5 text-foreground whitespace-pre-wrap">
                {RESCAN_MACHINE_PROMPT}
              </pre>
            </div>
          )}

          {inventoryQuery.isPending && <Empty>Loading Machine inventory…</Empty>}

          {inventoryQuery.isError && (
            <p className="text-sm text-danger">
              Could not load Machine inventory: {errorText(inventoryQuery.error)}
            </p>
          )}

          {!inventoryQuery.isPending && !inventoryQuery.isError && groups.length === 0 && (
            <div className="rounded-xl border border-border-subtle bg-layer-1/50 p-6 text-center">
              <Laptop className="mx-auto mb-2 size-6 text-fg-tertiary" />
              <p className="text-sm font-medium text-foreground">Machine inventory has not been scanned yet</p>
              <p className="mt-1 text-xs text-fg-secondary">
                Ask an agent to scan local credential locations, cloud profiles, kube contexts, SSH keys, and MCP servers so you can narrow them into focused child environments.
              </p>
              <Button size="sm" variant="outline" className="mt-3" onClick={() => setRescanOpen(true)}>
                <RefreshCw className="size-3.5" /> Ask agent to rescan
              </Button>
            </div>
          )}

          {groups.map((group) => (
            <section key={group.kind}>
              <div className="mb-2 flex items-center gap-2 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
                <span>
                  {group.label} · {group.items.length}
                </span>
              </div>
              <div className="overflow-hidden rounded-xl border border-border-subtle bg-layer-1/60">
                <ul className="divide-y divide-border-subtle text-xs">
                  {group.items.map(({ index, item }) => (
                    <li key={`${group.kind}-${index}`} className="flex flex-col gap-1 px-3.5 py-2.5">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono font-medium text-foreground">{item.name}</span>
                        {item.detail && <span className="text-fg-secondary">{item.detail}</span>}
                      </div>
                      {item.paths.length > 0 && (
                        <div className="flex flex-wrap gap-1.5">
                          {item.paths.map((p) => (
                            <span
                              key={p}
                              className="rounded border border-border-subtle bg-layer-2/60 px-1.5 py-0.5 font-mono text-[11px] text-fg-secondary"
                            >
                              {p}
                            </span>
                          ))}
                        </div>
                      )}
                    </li>
                  ))}
                </ul>
              </div>
            </section>
          ))}

          <section data-env-policy-card="" className="rounded-xl border border-border-subtle bg-layer-1/40 p-3.5 text-xs">
            <div className="mb-1.5 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Policy</div>
            <div data-env-confinement="" className="mb-2 text-xs font-medium text-fg-secondary">
              Not sandboxed
            </div>
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-fg-secondary">
              <span>
                Network: <strong className="font-medium text-foreground">{FENCE_META.open.label}</strong>
              </span>
            </div>
            <p className="mt-1.5 text-[11px] text-fg-tertiary">
              Everything on this computer is accessible — no credential locations are hidden in Machine.
            </p>
          </section>
        </div>
      </div>

      <NewFromParentDialog
        open={creating}
        onOpenChange={setCreating}
        initialParent={MACHINE_ENV_NAME}
        onCreated={(name) => {
          setCreating(false)
          invalidate(name)
          void navigate({ to: '/vault/environments/$name', params: { name } })
        }}
      />
    </article>
  )
}
