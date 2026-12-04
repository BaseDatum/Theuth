import { Link } from '@tanstack/react-router'
import { ArrowRight, Check, Clock, Copy, Laptop, MessageSquarePlus, RefreshCw } from 'lucide-react'
import { useState } from 'react'
import { Section, errorText } from '@/components/settings/shared'
import type { TabProps } from '@/components/settings/types'
import { Button } from '@/components/ui/button'
import { notify } from '@/lib/notify'
import { Unavailable } from '@/rpc/capabilities'
import { isEnvUnsupported, useMachineInventory } from './api'
import { MACHINE_ENV_NAME, RESCAN_MACHINE_PROMPT } from './helpers'

/**
 * Settings › Security › Environments: global / machine-wide environment settings
 * (Machine inventory scan status & rescan prompt) plus a direct link to Vault › Environments
 * where individual environments are created, edited, approved, and archived.
 */
export function EnvironmentsSettings(_props: TabProps) {
  const inventoryQuery = useMachineInventory()
  const [rescanOpen, setRescanOpen] = useState(false)
  const [copied, setCopied] = useState(false)

  if (inventoryQuery.isError && isEnvUnsupported(inventoryQuery.error)) return <Unavailable />

  const inv = inventoryQuery.data
  const invCount = inv?.items.length ?? 0
  const invScanned =
    inv && inv.scanned_at_ms > 0
      ? new Date(inv.scanned_at_ms).toLocaleString()
      : 'Not scanned yet'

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

  return (
    <>
      <Section
        title="Environments in Vault"
        actions={
          <Button size="sm" asChild>
            <Link to="/vault/environments">
              Manage environments in Vault <ArrowRight className="size-3.5" />
            </Link>
          </Button>
        }
      >
        <p className="py-2 text-[13px] text-fg-secondary">
          Create, edit, approve, archive, and delete environments in <strong>Vault › Environments</strong>. Environments belong to one machine and narrow what an agent can touch starting from <strong>Machine</strong>.
        </p>
      </Section>

      <Section
        title="Machine inventory"
        actions={
          <div className="flex items-center gap-1.5">
            <Button size="sm" variant="outline" onClick={() => setRescanOpen((v) => !v)}>
              <RefreshCw className="size-3.5" /> Ask agent to rescan
            </Button>
            <Button size="sm" variant="ghost" asChild>
              <Link to="/vault/environments/$name" params={{ name: MACHINE_ENV_NAME }}>
                View Machine
              </Link>
            </Button>
          </div>
        }
      >
        <div className="flex flex-col gap-3 py-2">
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-fg-secondary">
            <span className="inline-flex items-center gap-1.5 font-medium text-foreground">
              <Laptop className="size-3.5 text-fg-tertiary" />
              {inv?.engine ? <span className="font-mono">{inv.engine}</span> : 'This machine'}
            </span>
            <span>·</span>
            <span>
              {inventoryQuery.isPending
                ? 'Loading inventory…'
                : `${invCount} discovered item${invCount === 1 ? '' : 's'}`}
            </span>
            <span>·</span>
            <span className="inline-flex items-center gap-1">
              <Clock className="size-3" />
              {invScanned}
            </span>
          </div>

          {inventoryQuery.isError && (
            <p className="text-xs text-danger">
              Could not load Machine inventory: {errorText(inventoryQuery.error)}
            </p>
          )}

          <p className="text-xs text-fg-tertiary">
            Discovered inventory records local profile, key, path, and MCP server metadata (never secret values) so child environments can narrow from Machine.
          </p>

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
        </div>
      </Section>
    </>
  )
}
