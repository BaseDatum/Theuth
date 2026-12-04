import { useQuery } from '@tanstack/react-query'
import { open as pickFile } from '@tauri-apps/plugin-dialog'
import { KeyRound, Layers } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import { VaultEnvironmentsView } from '@/components/environments/VaultEnvironmentsView'
import { environmentsRequirements } from '@/components/environments/requirements'
import { errorText } from '@/components/settings/shared'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { notify } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { isTauri } from '@/lib/tauri'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { AddConnectionModal, AddSecretModal } from './AddSecretModal'
import { SendDialog, type SendSource } from './SendDialog'
import { VaultDetailPane } from './VaultDetailPane'
import { VaultListPane } from './VaultListPane'
import type { VaultFilter, VaultSelection } from './vaultFilter'

export type VaultTab = 'secrets' | 'environments'

/** Methods the external connections surface needs before rendering (matches legacy `Connections.tsx`). */
export const CONNECTION_METHODS = [
  'list_secret_connections',
  'add_secret_connection',
  'remove_secret_connection',
  'connection_unlock',
  'connection_lock',
  'list_external_secrets',
  'set_connection_setting',
] as const

/**
 * Vault content host with top-level tabs (`Secrets` and `Environments`).
 * `Secrets` renders the Keychain Split View (local vault, external managers, Bitwarden Sends).
 * `Environments` renders per-machine environment management controls.
 */
export function VaultView({
  tab,
  onTabChange,
}: {
  tab?: VaultTab
  onTabChange?: (next: VaultTab) => void
}) {
  const [localTab, setLocalTab] = useState<VaultTab>(tab ?? 'secrets')
  const activeTab = tab ?? localTab
  const showEnvironments = useConnection(
    (s) => s.discovery.phase !== 'ready' || supports(s.discovery, environmentsRequirements),
  )

  const handleTabChange = useCallback(
    (next: string) => {
      if (next !== 'secrets' && next !== 'environments') return
      if (onTabChange) onTabChange(next)
      else setLocalTab(next)
    },
    [onTabChange],
  )

  return (
    <div data-vault-view className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      <Tabs
        value={activeTab}
        onValueChange={handleTabChange}
        data-vault-tabs=""
        className="shrink-0 gap-0 border-b border-border-subtle"
      >
        <TabsList
          variant="line"
          className="h-10 w-full justify-start gap-1 rounded-none bg-transparent px-3 py-0"
        >
          <TabsTrigger
            value="secrets"
            className="h-full flex-none rounded-none px-3 text-fg-tertiary hover:text-foreground data-[state=active]:text-foreground dark:text-fg-tertiary dark:hover:text-foreground group-data-[orientation=horizontal]/tabs:after:bottom-0"
          >
            <KeyRound className="size-3.5" />
            <span>Secrets</span>
          </TabsTrigger>
          {(showEnvironments || activeTab === 'environments') && (
            <TabsTrigger
              value="environments"
              className="h-full flex-none rounded-none px-3 text-fg-tertiary hover:text-foreground data-[state=active]:text-foreground dark:text-fg-tertiary dark:hover:text-foreground group-data-[orientation=horizontal]/tabs:after:bottom-0"
            >
              <Layers className="size-3.5" />
              <span>Environments</span>
            </TabsTrigger>
          )}
        </TabsList>
      </Tabs>

      {activeTab === 'environments' ? <VaultEnvironmentsView /> : <VaultSecretsView />}
    </div>
  )
}

/**
 * Design A — Keychain Split View for `/vault` and `/secrets`.
 * Left pane: search, filter chips, namespace-grouped local vault (virtualized for large lists),
 * lazy-loaded external connections, and Bitwarden Sends.
 * Right pane: contextual detail view (local secret, external item, connection settings/auth, Send, or empty state).
 * Collapses to list -> detail with a Back button on narrow panes / iPad.
 */
function VaultSecretsView() {
  const api = useApi()
  const canLocal = useQuerySupport(['list_secrets'])
  const canConns = useQuerySupport(CONNECTION_METHODS)
  const canSend = useQuerySupport(['create_send'])
  const canSends = useQuerySupport(['list_sends', 'revoke_send', 'copy_send_link'])

  const list = useQuery({
    enabled: canLocal,
    queryKey: queryKeys.secrets,
    queryFn: () => api.list_secrets(),
  })
  const conns = useQuery({
    enabled: canConns,
    queryKey: queryKeys.secretConnections,
    queryFn: () => api.list_secret_connections(),
  })

  const secrets = list.data?.secrets ?? []
  const connections = conns.data ?? []
  const hasBw = connections.some((c) => c.backend === 'bw')

  const [filter, setFilter] = useState<VaultFilter>({ kind: 'all' })
  const [query, setQuery] = useState('')
  const [selection, setSelection] = useState<VaultSelection>(null)
  const [expandedConns, setExpandedConns] = useState<ReadonlySet<string>>(() => new Set())
  const [addSecretOpen, setAddSecretOpen] = useState(false)
  const [addConnOpen, setAddConnOpen] = useState(false)
  const [sending, setSending] = useState<SendSource | null>(null)

  const toggleConnExpand = useCallback((conn: string) => {
    setExpandedConns((prev) => {
      const next = new Set(prev)
      if (next.has(conn)) next.delete(conn)
      else next.add(conn)
      return next
    })
  }, [])

  const handleFilterChange = useCallback((next: VaultFilter) => {
    setFilter(next)
    if (next.kind === 'conn') {
      setExpandedConns((prev) => {
        if (prev.has(next.conn)) return prev
        const updated = new Set(prev)
        updated.add(next.conn)
        return updated
      })
    }
  }, [])

  const handleSendFile = useCallback(() => {
    void pickFile({ multiple: false, directory: false }).then(
      (path) => {
        if (typeof path === 'string') {
          setSending({ kind: 'file', file: path, label: path, bytes: null })
        }
      },
      (e) => notify.error(errorText(e)),
    )
  }, [])

  const existingNames = useMemo(() => secrets.map((s) => s.name), [secrets])
  const existingConns = useMemo(() => connections.map((c) => c.conn), [connections])
  const canSendNow = canSend && hasBw
  const canSendFile = canSendNow && isTauri()

  return (
    <div data-vault-split-view className="flex min-h-0 min-w-0 flex-1 overflow-hidden">
      <AddSecretModal
        open={addSecretOpen}
        onOpenChange={setAddSecretOpen}
        existingNames={existingNames}
        keyStore={list.data?.key_store}
        onCreated={(name) => setSelection({ kind: 'local', name })}
      />

      {canConns && (
        <AddConnectionModal
          open={addConnOpen}
          onOpenChange={setAddConnOpen}
          existing={existingConns}
        />
      )}

      {sending && (
        <SendDialog
          open
          initial={sending}
          onOpenChange={(o) => !o && setSending(null)}
        />
      )}

      <VaultListPane
        secrets={secrets}
        keyStore={list.data?.key_store}
        connections={connections}
        canConns={canConns}
        canSends={canSends}
        canSendFile={canSendFile}
        filter={filter}
        onFilterChange={handleFilterChange}
        query={query}
        onQueryChange={setQuery}
        selection={selection}
        onSelect={setSelection}
        expandedConns={expandedConns}
        onToggleConnExpand={toggleConnExpand}
        onOpenAddSecret={() => setAddSecretOpen(true)}
        onOpenAddConnection={() => setAddConnOpen(true)}
        onSendFile={canSendFile ? handleSendFile : undefined}
        className={selection !== null ? 'hidden md:flex' : 'flex w-full'}
      />

      <VaultDetailPane
        selection={selection}
        secrets={secrets}
        connections={connections}
        keyStore={list.data?.key_store}
        canConns={canConns}
        canSend={canSendNow}
        canSendFile={canSendFile}
        expandedConns={expandedConns}
        onToggleConnExpand={toggleConnExpand}
        onSelect={setSelection}
        onBack={() => setSelection(null)}
        onOpenAddSecret={() => setAddSecretOpen(true)}
        onOpenAddConnection={() => setAddConnOpen(true)}
        onStartSend={setSending}
        onSendFile={canSendFile ? handleSendFile : undefined}
        className={selection === null ? 'hidden md:flex' : 'flex'}
      />
    </div>
  )
}
