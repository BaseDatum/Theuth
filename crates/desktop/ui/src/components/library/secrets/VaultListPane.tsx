import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import {
  observeElementRect as defaultObserveElementRect,
  useVirtualizer,
  type Virtualizer,
} from '@tanstack/react-virtual'
import {
  ChevronDown,
  ChevronRight,
  Cloud,
  KeyRound,
  Lock,
  Plus,
  Search,
  Send,
  Shield,
  X,
} from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { describeExpiry } from '@/components/chat/secret-expiry'
import { ScrollableChipRow } from '@/components/library/ScrollableChipRow'
import { errorText } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { ConnInfo, ExtEntry, SecretInfo, SendRecord } from '@/rpc/bindings/method.secrets.output'
import { backendLabel, statusLabel } from './labels'
import {
  connectionMatchesQuery,
  filterConnections,
  filterExternalEntries,
  filterLocalSecrets,
  filterSends,
  formatRelativeTime,
  formatSendCountdown,
  groupLocalSecrets,
  hasExpiryData,
  isRecentlyChanged,
  keyStoreLabel,
  secretHealth,
  sendDisplayTitle,
  type VaultFilter,
  type VaultSelection,
} from './vaultFilter'

/** Switch local list to `@tanstack/react-virtual` above this many flattened rows. */
export const VIRTUALIZE_THRESHOLD = 150
export const GROUP_HEADER_HEIGHT = 32
export const SECRET_ROW_HEIGHT = 52
const INITIAL_VIEWPORT = { width: 320, height: 520 }

function observeListRect(
  instance: Virtualizer<HTMLDivElement, Element>,
  cb: (rect: { width: number; height: number }) => void,
) {
  return defaultObserveElementRect(instance, (rect) => {
    if (rect.height === 0 && rect.width === 0) cb(INITIAL_VIEWPORT)
    else cb(rect)
  })
}

type FlatLocalRow =
  | { kind: 'header'; id: string; label: string; count: number; collapsed: boolean }
  | { kind: 'secret'; secret: SecretInfo }

function SecretRow({
  secret,
  selected,
  onSelect,
}: {
  secret: SecretInfo
  selected: boolean
  onSelect: () => void
}) {
  const health = secretHealth(secret)
  const expText = secret.expires ? describeExpiry(secret.expires) : null
  return (
    <button
      type="button"
      data-vault-row="local"
      data-selected={selected || undefined}
      onClick={onSelect}
      className={cn(
        'flex h-[52px] w-full items-center justify-between gap-2.5 rounded-lg border px-2.5 text-left transition-colors focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
        selected
          ? 'border-border bg-background text-foreground shadow-2xs'
          : 'border-transparent bg-transparent text-foreground hover:bg-layer-2/60',
      )}
    >
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <span className="truncate font-mono text-[12.5px] font-medium text-foreground">{secret.name}</span>
          {secret.current > 1 && (
            <span className="shrink-0 rounded bg-layer-2 px-1 py-0.2 font-mono text-[10px] font-medium text-fg-secondary tabular-nums">
              v{secret.current}
            </span>
          )}
        </div>
        <div className="mt-0.5 flex items-center gap-1.5 truncate text-[11px] text-fg-tertiary">
          <span className="shrink-0 tabular-nums">{formatRelativeTime(secret.updated)}</span>
          {expText && health !== null && (
            <>
              <span aria-hidden>·</span>
              <span
                className={cn(
                  'truncate font-medium',
                  health === 'expired' ? 'text-danger' : 'text-[var(--share-amber)]',
                )}
              >
                {expText}
              </span>
            </>
          )}
        </div>
      </div>
      {health === 'expired' && (
        <span
          className="size-2 shrink-0 rounded-full bg-danger"
          title="Expired"
          aria-label="Expired"
        />
      )}
      {health === 'expiring' && (
        <span
          className="size-2 shrink-0 rounded-full bg-[var(--share-amber)]"
          title="Expiring within 7 days"
          aria-label="Expiring soon"
        />
      )}
    </button>
  )
}

function VirtualizedLocalRows({
  rows,
  selectedName,
  onToggleGroup,
  onSelectLocal,
}: {
  rows: readonly FlatLocalRow[]
  selectedName: string | null
  onToggleGroup: (id: string) => void
  onSelectLocal: (name: string) => void
}) {
  const parentRef = useRef<HTMLDivElement | null>(null)
  const virtualizer = useVirtualizer({
    count: rows.length,
    getScrollElement: () => parentRef.current,
    estimateSize: (i) => (rows[i]?.kind === 'header' ? GROUP_HEADER_HEIGHT : SECRET_ROW_HEIGHT),
    overscan: 8,
    observeElementRect: observeListRect,
  })

  return (
    <div
      ref={parentRef}
      data-vault-virtualized="true"
      className="max-h-[60vh] overflow-y-auto pr-0.5"
    >
      <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((vRow) => {
          const item = rows[vRow.index]
          if (!item) return null
          return (
            <div
              key={vRow.key}
              className="absolute top-0 left-0 w-full"
              style={{ height: vRow.size, transform: `translateY(${vRow.start}px)` }}
            >
              {item.kind === 'header' ? (
                <GroupHeader
                  label={item.label}
                  count={item.count}
                  collapsed={item.collapsed}
                  onToggle={() => onToggleGroup(item.id)}
                />
              ) : (
                <SecretRow
                  secret={item.secret}
                  selected={selectedName === item.secret.name}
                  onSelect={() => onSelectLocal(item.secret.name)}
                />
              )}
            </div>
          )
        })}
      </div>
    </div>
  )
}

function GroupHeader({
  label,
  count,
  collapsed,
  onToggle,
}: {
  label: string
  count: number
  collapsed: boolean
  onToggle: () => void
}) {
  return (
    <button
      type="button"
      aria-expanded={!collapsed}
      onClick={onToggle}
      className="flex h-8 w-full items-center justify-between gap-2 rounded-md px-2 text-left text-[11px] font-semibold text-fg-tertiary transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
    >
      <span className="flex min-w-0 items-center gap-1">
        {collapsed ? <ChevronRight className="size-3 shrink-0" aria-hidden /> : <ChevronDown className="size-3 shrink-0" aria-hidden />}
        <span className={cn('truncate', label !== 'Other' && 'font-mono')}>{label}</span>
      </span>
      <span className="shrink-0 font-mono text-[10.5px] font-normal tabular-nums">{count}</span>
    </button>
  )
}

function ConnStatusDot({ state }: { state: ConnInfo['status']['state'] }) {
  const color =
    state === 'ready'
      ? 'bg-success'
      : state === 'locked' || state === 'logged_out'
        ? 'bg-[var(--share-amber)]'
        : 'bg-danger'
  return <span className={cn('inline-block size-2 shrink-0 rounded-full', color)} aria-hidden />
}

/** Lazy-loaded list of external items for an expanded, ready connection. */
function ExternalConnectionItems({
  info,
  searchQuery,
  selection,
  onSelectEntry,
}: {
  info: ConnInfo
  searchQuery: string
  selection: VaultSelection
  onSelectEntry: (conn: string, entry: ExtEntry, deleted: boolean) => void
}) {
  const api = useApi()
  const [deleted, setDeleted] = useState(false)
  const [debouncedQuery, setDebouncedQuery] = useState(searchQuery.trim())

  useEffect(() => {
    const trimmed = searchQuery.trim()
    if (trimmed === debouncedQuery) return
    const t = setTimeout(() => setDebouncedQuery(trimmed), 220)
    return () => clearTimeout(t)
  }, [searchQuery, debouncedQuery])

  const list = useInfiniteQuery({
    queryKey: queryKeys.secretExternalList(info.conn, debouncedQuery, deleted),
    queryFn: ({ pageParam }) =>
      api.list_external_secrets(info.conn, { query: debouncedQuery || null, cursor: pageParam, deleted }),
    initialPageParam: null as string | null,
    getNextPageParam: (page) => page.next,
  })

  const allEntries = useMemo(() => list.data?.pages.flatMap((p) => p.entries) ?? [], [list.data])
  const entries = useMemo(() => filterExternalEntries(allEntries, searchQuery), [allEntries, searchQuery])

  return (
    <div className="mt-1 ml-3 flex flex-col gap-0.5 border-l border-border-subtle pl-2">
      <div className="flex items-center justify-between px-2 py-1 text-[11px] text-fg-tertiary">
        <span>{deleted ? 'Deleted items' : 'Items'}</span>
        <label className="flex cursor-pointer items-center gap-1.5">
          <span>Deleted</span>
          <Switch
            size="sm"
            aria-label={`Show deleted entries of ${info.conn}`}
            checked={deleted}
            onCheckedChange={setDeleted}
          />
        </label>
      </div>
      {list.isLoading && <div className="px-2 py-2 text-xs text-fg-tertiary">Loading items…</div>}
      {list.isError && <div className="px-2 py-1.5 text-xs text-danger">{errorText(list.error)}</div>}
      {list.isSuccess && entries.length === 0 && (
        <div className="px-2 py-2 text-xs text-fg-tertiary">
          {deleted ? 'No deleted items.' : searchQuery.trim() ? 'No matching items.' : 'No entries.'}
        </div>
      )}
      {entries.map((entry) => {
        const isSelected = selection?.kind === 'external' && selection.conn === info.conn && selection.ref === entry.ref && selection.deleted === deleted
        return (
          <button
            key={entry.ref}
            type="button"
            data-vault-row="external"
            data-selected={isSelected || undefined}
            onClick={() => onSelectEntry(info.conn, entry, deleted)}
            className={cn(
              'flex h-12 w-full items-center justify-between gap-2 rounded-lg border px-2 text-left transition-colors focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
              isSelected
                ? 'border-border bg-background text-foreground shadow-2xs'
                : 'border-transparent bg-transparent text-foreground hover:bg-layer-2/60',
            )}
          >
            <div className="min-w-0 flex-1">
              <div className="truncate text-[12.5px] font-medium text-foreground">{entry.name}</div>
              <div className="truncate text-[11px] text-fg-tertiary">
                {entry.kind}
                {entry.location && <> · {entry.location}</>}
              </div>
            </div>
            {entry.keys.length > 0 && (
              <span className="shrink-0 rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[10px] text-fg-secondary tabular-nums">
                {entry.keys.length}
              </span>
            )}
          </button>
        )
      })}
      {list.hasNextPage && (
        <Button
          variant="ghost"
          size="xs"
          className="mt-1 self-start text-fg-secondary"
          disabled={list.isFetchingNextPage}
          onClick={() => void list.fetchNextPage()}
        >
          {list.isFetchingNextPage ? 'Loading…' : 'Load more'}
        </Button>
      )}
    </div>
  )
}

/** Lazy-loaded Sends list for one Bitwarden connection. */
function ConnectionSendsRows({
  conn,
  filter,
  query,
  selection,
  onSelectSend,
}: {
  conn: string
  filter: VaultFilter
  query: string
  selection: VaultSelection
  onSelectSend: (conn: string, send: SendRecord) => void
}) {
  const api = useApi()
  const list = useQuery({
    queryKey: queryKeys.secretSends(conn),
    queryFn: () => api.list_sends(conn),
  })
  const rows = useMemo(() => filterSends(list.data ?? [], filter, query), [list.data, filter, query])

  if (list.isLoading) return <div className="px-2.5 py-1.5 text-xs text-fg-tertiary">Loading sends for {conn}…</div>
  if (list.isError) return <div className="px-2.5 py-1.5 text-xs text-danger">{errorText(list.error)}</div>
  if (rows.length === 0) return null

  return (
    <>
      {rows.map((s) => {
        const { title, size } = sendDisplayTitle(s)
        const countdown = s.status === 'active' ? formatSendCountdown(s.expiration_ms ?? s.deletion_ms) : null
        const isSelected = selection?.kind === 'send' && selection.conn === s.conn && selection.id === s.id
        const active = s.status === 'active'
        return (
          <button
            key={`${s.conn}:${s.id}`}
            type="button"
            data-vault-row="send"
            data-selected={isSelected || undefined}
            onClick={() => onSelectSend(s.conn, s)}
            className={cn(
              'flex h-[52px] w-full items-center justify-between gap-2 rounded-lg border px-2.5 text-left transition-colors focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
              isSelected
                ? 'border-border bg-background text-foreground shadow-2xs'
                : 'border-transparent bg-transparent text-foreground hover:bg-layer-2/60',
            )}
          >
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-1.5">
                <Send className="size-3 shrink-0 text-fg-tertiary" aria-hidden />
                <span className="truncate font-mono text-[12px] font-medium text-foreground">
                  {title}
                  {size && <span className="font-sans font-normal text-fg-tertiary"> · {size}</span>}
                </span>
              </div>
              <div className="mt-0.5 flex items-center gap-1.5 truncate text-[11px] text-fg-tertiary tabular-nums">
                <span>{s.conn}</span>
                <span aria-hidden>·</span>
                <span>{active && countdown ? countdown : s.status.replace(/_/g, ' ')}</span>
                <span aria-hidden>·</span>
                <span>
                  {s.access_count}
                  {s.max_access !== null ? `/${s.max_access}` : ''} opens
                </span>
              </div>
            </div>
            <span
              className={cn('size-2 shrink-0 rounded-full', active ? 'bg-success' : 'bg-fg-tertiary/40')}
              title={s.status.replace(/_/g, ' ')}
              aria-hidden
            />
          </button>
        )
      })}
    </>
  )
}

export interface VaultListPaneProps {
  secrets: readonly SecretInfo[]
  keyStore?: string
  connections: readonly ConnInfo[]
  canConns: boolean
  canSends: boolean
  canSendFile: boolean
  filter: VaultFilter
  onFilterChange: (next: VaultFilter) => void
  query: string
  onQueryChange: (next: string) => void
  selection: VaultSelection
  onSelect: (next: VaultSelection) => void
  expandedConns: ReadonlySet<string>
  onToggleConnExpand: (conn: string) => void
  onOpenAddSecret: () => void
  onOpenAddConnection: () => void
  onSendFile?: () => void
  className?: string
}

export function VaultListPane({
  secrets,
  keyStore,
  connections,
  canConns,
  canSends,
  canSendFile,
  filter,
  onFilterChange,
  query,
  onQueryChange,
  selection,
  onSelect,
  expandedConns,
  onToggleConnExpand,
  onOpenAddSecret,
  onOpenAddConnection,
  onSendFile,
  className,
}: VaultListPaneProps) {
  const [collapsedGroups, setCollapsedGroups] = useState<ReadonlySet<string>>(() => new Set())

  const showExpiringChip = useMemo(() => hasExpiryData(secrets), [secrets])
  const expiringCount = useMemo(() => secrets.filter((s) => secretHealth(s) !== null).length, [secrets])
  const recentCount = useMemo(() => secrets.filter((s) => isRecentlyChanged(s.updated)).length, [secrets])

  const filteredLocal = useMemo(() => filterLocalSecrets(secrets, filter, query), [secrets, filter, query])
  const groups = useMemo(() => groupLocalSecrets(filteredLocal), [filteredLocal])

  const flatLocalRows = useMemo<FlatLocalRow[]>(() => {
    const out: FlatLocalRow[] = []
    for (const g of groups) {
      const collapsed = collapsedGroups.has(g.id)
      out.push({ kind: 'header', id: g.id, label: g.label, count: g.secrets.length, collapsed })
      if (!collapsed) {
        for (const s of g.secrets) out.push({ kind: 'secret', secret: s })
      }
    }
    return out
  }, [groups, collapsedGroups])

  const visibleConnections = useMemo(() => {
    if (!canConns) return []
    const byChip = filterConnections(connections, filter)
    if (!query.trim()) return byChip
    // Keep connections visible during search if either the connection metadata matches or it is expanded (searching its items).
    return byChip.filter((c) => connectionMatchesQuery(c, query) || expandedConns.has(c.conn))
  }, [canConns, connections, filter, query, expandedConns])

  const bwConnections = useMemo(
    () => connections.filter((c) => c.backend === 'bw' && (filter.kind === 'all' || (filter.kind === 'conn' && filter.conn === c.conn))),
    [connections, filter],
  )

  const toggleGroup = (id: string) => {
    setCollapsedGroups((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  const chipClass = (active: boolean) =>
    cn(
      'inline-flex h-6.5 shrink-0 items-center gap-1.5 rounded-full border px-2.5 text-[11.5px] transition-colors focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
      active
        ? 'border-foreground bg-foreground font-medium text-background'
        : 'border-border-subtle bg-transparent text-fg-secondary hover:bg-layer-2/70 hover:text-foreground',
    )

  const selectedLocalName = selection?.kind === 'local' ? selection.name : null
  const showLocalSection = filter.kind !== 'conn'
  const showExternalSection = canConns && (filter.kind === 'all' || filter.kind === 'conn')
  const showSendsSection = canSends && bwConnections.length > 0 && (filter.kind === 'all' || filter.kind === 'conn')

  return (
    <aside
      aria-label="Vault items"
      className={cn(
        'flex min-h-0 flex-col border-border-subtle bg-layer-1/55 md:w-[320px] md:shrink-0 md:border-r lg:w-[340px]',
        className,
      )}
    >
      {/* Top header: key store pill + Add secret CTA */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-3 py-2.5">
        <span className="inline-flex min-w-0 items-center gap-1.5 rounded-full border border-success-border/35 bg-success-bg px-2.5 py-0.5 text-[11px] font-medium text-success">
          <Lock className="size-3 shrink-0" aria-hidden />
          <span className="truncate">{keyStoreLabel(keyStore)}</span>
        </span>
        <Button size="xs" onClick={onOpenAddSecret} aria-label="Add secret">
          <Plus className="size-3.5" aria-hidden />
          Add secret
        </Button>
      </div>

      {/* Search box */}
      <div className="shrink-0 px-3 pt-2.5 pb-2">
        <div className="relative flex items-center">
          <Search className="pointer-events-none absolute left-2.5 size-3.5 text-fg-tertiary" aria-hidden />
          <Input
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
            placeholder="Search secrets, notes, connections…"
            aria-label="Search vault"
            className="h-8 bg-background/70 pr-7 pl-8 text-[12.5px]"
          />
          {query && (
            <button
              type="button"
              aria-label="Clear search"
              onClick={() => onQueryChange('')}
              className="absolute right-2 rounded p-0.5 text-fg-tertiary hover:text-foreground"
            >
              <X className="size-3.5" aria-hidden />
            </button>
          )}
        </div>
      </div>

      {/* Filter chips */}
      <ScrollableChipRow
        aria-label="Filter vault items"
        className="shrink-0 border-b border-border-subtle pb-2"
        trackClassName="gap-1.5 px-3"
        fadeColor="var(--bg-layer-1)"
        compact
      >
        <button type="button" className={chipClass(filter.kind === 'all')} onClick={() => onFilterChange({ kind: 'all' })}>
          All
        </button>
        <button type="button" className={chipClass(filter.kind === 'local')} onClick={() => onFilterChange({ kind: 'local' })}>
          Local
          <span className="font-mono text-[10.5px] opacity-75 tabular-nums">{secrets.length}</span>
        </button>
        {canConns &&
          connections.map((c) => {
            const Icon = c.backend === 'aws' ? Cloud : KeyRound
            const active = filter.kind === 'conn' && filter.conn === c.conn
            return (
              <button
                key={c.conn}
                type="button"
                className={chipClass(active)}
                onClick={() => onFilterChange({ kind: 'conn', conn: c.conn })}
              >
                <Icon className="size-3 shrink-0" aria-hidden />
                <span className="font-mono">{c.conn}</span>
              </button>
            )
          })}
        {showExpiringChip && (
          <button type="button" className={chipClass(filter.kind === 'expiring')} onClick={() => onFilterChange({ kind: 'expiring' })}>
            Expiring
            <span className="font-mono text-[10.5px] opacity-75 tabular-nums">{expiringCount}</span>
          </button>
        )}
        <button type="button" className={chipClass(filter.kind === 'recent')} onClick={() => onFilterChange({ kind: 'recent' })}>
          Recently changed
          <span className="font-mono text-[10.5px] opacity-75 tabular-nums">{recentCount}</span>
        </button>
      </ScrollableChipRow>

      {/* Scrollable list content */}
      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-2">
        {/* EXTERNAL CONNECTIONS */}
        {showExternalSection && (
          <section aria-label="External connections" className="mb-3 last:mb-0">
            <div className="flex items-center justify-between px-2 py-1">
              <span className="text-[10.5px] font-semibold tracking-wider text-fg-tertiary uppercase">External</span>
              <Button variant="ghost" size="xs" className="h-6 px-1.5 text-[11px] text-fg-secondary" onClick={onOpenAddConnection}>
                <Plus className="size-3" aria-hidden />
                Add connection
              </Button>
            </div>

            {visibleConnections.length === 0 ? (
              <div className="px-2.5 py-2 text-xs text-fg-tertiary">
                {connections.length === 0
                  ? 'No external managers connected.'
                  : 'No matching connections.'}
              </div>
            ) : (
              <div className="flex flex-col gap-1">
                {visibleConnections.map((c) => {
                  const Icon = c.backend === 'aws' ? Cloud : KeyRound
                  const expanded = expandedConns.has(c.conn)
                  const isSelected = selection?.kind === 'connection' && selection.conn === c.conn
                  const hasAsk = Boolean(c.ask.read || c.ask.write || c.ask.delete || c.ask.send)
                  return (
                    <div key={c.conn}>
                      <div
                        className={cn(
                          'flex h-12 items-center gap-1 rounded-lg border px-1.5 transition-colors',
                          isSelected
                            ? 'border-border bg-background text-foreground shadow-2xs'
                            : 'border-transparent hover:bg-layer-2/60',
                        )}
                      >
                        <button
                          type="button"
                          aria-label={`${expanded ? 'Collapse' : 'Expand'} ${c.conn}`}
                          aria-expanded={expanded}
                          onClick={() => onToggleConnExpand(c.conn)}
                          className="flex size-6 shrink-0 items-center justify-center rounded text-fg-tertiary hover:bg-layer-2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
                        >
                          {expanded ? <ChevronDown className="size-3.5" aria-hidden /> : <ChevronRight className="size-3.5" aria-hidden />}
                        </button>
                        <button
                          type="button"
                          data-vault-row="connection"
                          data-selected={isSelected || undefined}
                          onClick={() => onSelect({ kind: 'connection', conn: c.conn })}
                          className="flex min-w-0 flex-1 items-center justify-between gap-2 py-1 pr-1 text-left focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
                        >
                          <div className="flex min-w-0 items-center gap-2">
                            <Icon className="size-3.5 shrink-0 text-fg-secondary" aria-label={backendLabel(c.backend)} />
                            <div className="min-w-0">
                              <div className="flex items-center gap-1.5">
                                <span className="truncate font-mono text-[12.5px] font-medium text-foreground">{c.conn}</span>
                                {hasAsk && (
                                  <span
                                    className="inline-flex items-center gap-0.5 rounded bg-layer-2 px-1 py-0.2 text-[9.5px] font-medium text-fg-secondary"
                                    title="Approval prompts enabled"
                                  >
                                    <Shield className="size-2.5" aria-hidden />
                                    Ask
                                  </span>
                                )}
                              </div>
                              <div className="truncate text-[11px] text-fg-tertiary">
                                {backendLabel(c.backend)} · {statusLabel(c.status)}
                              </div>
                            </div>
                          </div>
                          <ConnStatusDot state={c.status.state} />
                        </button>
                      </div>

                      {expanded && (
                        c.status.state === 'ready' ? (
                          <ExternalConnectionItems
                            info={c}
                            searchQuery={query}
                            selection={selection}
                            onSelectEntry={(connName, entry, deleted) =>
                              onSelect({ kind: 'external', conn: connName, ref: entry.ref, deleted, entry })
                            }
                          />
                        ) : (
                          <div className="mt-1 ml-3 flex items-center justify-between gap-2 border-l border-border-subtle py-1.5 pl-3 text-xs text-fg-secondary">
                            <span className="truncate">Connection is {statusLabel(c.status)}.</span>
                            <Button
                              variant="outline"
                              size="xs"
                              onClick={() => onSelect({ kind: 'connection', conn: c.conn })}
                            >
                              {c.status.state === 'locked' ? 'Unlock…' : c.status.state === 'logged_out' ? 'Log in…' : 'Open'}
                            </Button>
                          </div>
                        )
                      )}
                    </div>
                  )
                })}
              </div>
            )}
          </section>
        )}

        {/* LOCAL SECRETS */}
        {showLocalSection && (
          <section
            aria-label="Local vault secrets"
            className={cn('mb-3 last:mb-0', showExternalSection && 'border-t border-border-subtle pt-2.5')}
          >
            <div className="flex items-center justify-between px-2 py-1 text-[10.5px] font-semibold tracking-wider text-fg-tertiary uppercase">
              <span>Local vault</span>
              <span className="font-mono font-normal tabular-nums">{filteredLocal.length}</span>
            </div>

            {filteredLocal.length === 0 ? (
              <div className="px-2.5 py-3 text-xs text-fg-tertiary">
                {secrets.length === 0 ? 'No local secrets yet.' : 'No local secrets match.'}
              </div>
            ) : flatLocalRows.length > VIRTUALIZE_THRESHOLD ? (
              <VirtualizedLocalRows
                rows={flatLocalRows}
                selectedName={selectedLocalName}
                onToggleGroup={toggleGroup}
                onSelectLocal={(name) => onSelect({ kind: 'local', name })}
              />
            ) : (
              <div className="flex flex-col gap-0.5">
                {groups.map((g) => {
                  const collapsed = collapsedGroups.has(g.id)
                  return (
                    <div key={g.id} className="mb-1 last:mb-0">
                      <GroupHeader
                        label={g.label}
                        count={g.secrets.length}
                        collapsed={collapsed}
                        onToggle={() => toggleGroup(g.id)}
                      />
                      {!collapsed && (
                        <div className="flex flex-col gap-0.5">
                          {g.secrets.map((s) => (
                            <SecretRow
                              key={s.name}
                              secret={s}
                              selected={selectedLocalName === s.name}
                              onSelect={() => onSelect({ kind: 'local', name: s.name })}
                            />
                          ))}
                        </div>
                      )}
                    </div>
                  )
                })}
              </div>
            )}
          </section>
        )}

        {/* SENDS */}
        {showSendsSection && (
          <section
            aria-label="Bitwarden Sends"
            className={cn((showExternalSection || showLocalSection) && 'border-t border-border-subtle pt-2.5')}
          >
            <div className="flex items-center justify-between px-2 py-1">
              <span className="text-[10.5px] font-semibold tracking-wider text-fg-tertiary uppercase">Sends</span>
              {canSendFile && onSendFile && (
                <Button variant="ghost" size="xs" className="h-6 px-1.5 text-[11px] text-fg-secondary" onClick={onSendFile}>
                  <Send className="size-3" aria-hidden />
                  Send file…
                </Button>
              )}
            </div>
            <div className="flex flex-col gap-0.5">
              {bwConnections.map((c) => (
                <ConnectionSendsRows
                  key={c.conn}
                  conn={c.conn}
                  filter={filter}
                  query={query}
                  selection={selection}
                  onSelectSend={(connName, send) => onSelect({ kind: 'send', conn: connName, id: send.id })}
                />
              ))}
            </div>
          </section>
        )}
      </div>
    </aside>
  )
}
