import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  ArrowLeft,
  Clock,
  Cloud,
  Copy,
  Download,
  FolderOpen,
  KeyRound,
  Lock,
  Plus,
  RotateCcw,
  Send,
  ShieldCheck,
  Trash2,
} from 'lucide-react'
import { useEffect, useState } from 'react'
import { describeExpiry } from '@/components/chat/secret-expiry'
import { errorText, useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { notify } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { ConnInfo, ExtEntry, SecretInfo, SendRecord } from '@/rpc/bindings/method.secrets.output'
import { RotateSecretModal } from './AddSecretModal'
import { AskSwitches, ConnSettingsCards } from './ConnSettings'
import { backendLabel, placeholderOf, statusDetail, statusLabel, valueRefs } from './labels'
import { Reveal } from './Reveal'
import { copySendLink, type SendSource } from './SendDialog'
import { LoginCard, UnlockCard } from './UnlockCard'
import {
  defaultExternalKey,
  formatDateTime,
  formatRelativeTime,
  formatSendCountdown,
  keyStoreLabel,
  namespaceOf,
  secretHealth,
  sendDisplayTitle,
  suggestImportName,
  validateSecretName,
  type VaultSelection,
} from './vaultFilter'

const accountOf = (info: ConnInfo) => info.summary.split(' · ')[0] ?? info.conn

function copyPlaceholderText(placeholder: string) {
  void navigator.clipboard.writeText(placeholder).then(
    () => notify.success('Reference copied'),
    (err) => notify.error(errorText(err)),
  )
}

function EmptyDetail({
  localCount,
  connCount,
  keyStore,
  canConns,
  onAddSecret,
  onAddConnection,
}: {
  localCount: number
  connCount: number
  keyStore?: string
  canConns: boolean
  onAddSecret: () => void
  onAddConnection: () => void
}) {
  return (
    <div className="flex h-full min-h-[320px] flex-col items-center justify-center px-6 py-12 text-center">
      <div className="relative mb-5 flex items-center justify-center">
        <div className="flex size-16 items-center justify-center rounded-2xl border border-border-subtle bg-layer-1 shadow-xs">
          <Lock className="size-7 text-fg-secondary" aria-hidden />
        </div>
        <div className="absolute -top-2 -right-3 flex size-7 items-center justify-center rounded-full border border-border-subtle bg-background shadow-2xs">
          <KeyRound className="size-3.5 text-fg-tertiary" aria-hidden />
        </div>
        <div className="absolute -bottom-2 -left-3 flex size-7 items-center justify-center rounded-full border border-success-border/35 bg-success-bg">
          <ShieldCheck className="size-3.5 text-success" aria-hidden />
        </div>
      </div>

      <h2 className="text-base font-semibold tracking-tight text-foreground">Keychain Vault</h2>
      <p className="mt-1.5 max-w-sm text-[13px] text-fg-secondary">
        Select a secret, external connection, or Bitwarden Send from the list to inspect metadata, manage versions, or rotate credentials.
      </p>

      <div className="mt-4 flex flex-wrap items-center justify-center gap-2 text-xs text-fg-secondary">
        <span className="rounded-full border border-border-subtle bg-layer-1 px-2.5 py-1 tabular-nums">
          {localCount} local {localCount === 1 ? 'secret' : 'secrets'}
        </span>
        {canConns && (
          <span className="rounded-full border border-border-subtle bg-layer-1 px-2.5 py-1 tabular-nums">
            {connCount} external {connCount === 1 ? 'connection' : 'connections'}
          </span>
        )}
        <span className="rounded-full border border-border-subtle bg-layer-1 px-2.5 py-1">
          {keyStoreLabel(keyStore)}
        </span>
      </div>

      <div className="mt-6 flex flex-wrap items-center justify-center gap-2">
        <Button size="sm" onClick={onAddSecret}>
          <Plus className="size-3.5" aria-hidden />
          Add secret
        </Button>
        {canConns && (
          <Button size="sm" variant="outline" onClick={onAddConnection}>
            Add connection
          </Button>
        )}
      </div>
    </div>
  )
}

/**
 * Local secret detail pane.
 * SECURITY: renders ONLY safe metadata from `SecretInfo` (`name`, `current`, `versions`, `note`, `updated`, `expires`).
 * Never reads or renders any value field; displays a fixed-dot masked placeholder.
 */
function LocalSecretDetail({
  secret,
  keyStore,
  canSend,
  onStartSend,
  onDeleted,
}: {
  secret: SecretInfo
  keyStore?: string
  canSend: boolean
  onStartSend: (source: SendSource) => void
  onDeleted: () => void
}) {
  const api = useApi()
  const [rotateOpen, setRotateOpen] = useState(false)
  const [selectedVerIdx, setSelectedVerIdx] = useState(0)

  useEffect(() => {
    setSelectedVerIdx(0)
  }, [secret.name, secret.current])

  const restore = useAction(
    (v: { name: string; back: number }) => api.restore_secret(v.name, v.back),
    {
      keys: [queryKeys.secrets],
      onSuccess: (s) => {
        setSelectedVerIdx(0)
        notify.success(`${s.name}: v${s.current} restored`)
      },
    },
  )

  const remove = useAction((name: string) => api.delete_secret(name), {
    keys: [queryKeys.secrets],
    onSuccess: () => {
      notify.success(`Deleted ${secret.name}`)
      onDeleted()
    },
  })

  const ns = namespaceOf(secret.name)
  const health = secretHealth(secret)
  const placeholder = placeholderOf(secret.name)
  const safeIdx = Math.min(selectedVerIdx, Math.max(0, secret.versions.length - 1))
  const activeVer = secret.versions[safeIdx]

  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-5 px-5 py-5">
      <RotateSecretModal secret={secret} open={rotateOpen} onOpenChange={setRotateOpen} />

      {/* Header & namespace breadcrumb */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="mb-1 flex items-center gap-1.5 text-xs text-fg-tertiary">
            <span>Local vault</span>
            <span aria-hidden>/</span>
            <span className={cn(ns ? 'font-mono' : undefined)}>{ns ? `${ns}.*` : 'Other'}</span>
          </div>
          <h2 className="font-mono text-lg font-semibold tracking-tight break-all text-foreground">
            {secret.name}
          </h2>
          <div className="mt-2 flex flex-wrap items-center gap-1.5">
            <span className="inline-flex items-center gap-1 rounded-full border border-info-border/35 bg-info-bg px-2 py-0.5 text-[11px] font-medium text-info">
              <Lock className="size-3" aria-hidden />
              {keyStoreLabel(keyStore)}
            </span>
            {secret.expires ? (
              <span
                title={formatDateTime(secret.expires)}
                className={cn(
                  'inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] font-medium',
                  health === 'expired'
                    ? 'border-danger-border/35 bg-danger-bg text-danger'
                    : health === 'expiring'
                      ? 'border-[var(--share-amber)]/35 bg-[var(--share-amber)]/12 text-[var(--share-amber)]'
                      : 'border-border-subtle bg-layer-1 text-fg-secondary',
                )}
              >
                <Clock className="size-3" aria-hidden />
                {describeExpiry(secret.expires)}
              </span>
            ) : (
              <span className="inline-flex items-center rounded-full border border-border-subtle bg-layer-1 px-2 py-0.5 text-[11px] text-fg-secondary">
                No expiry
              </span>
            )}
            <button
              type="button"
              onClick={() => copyPlaceholderText(placeholder)}
              title="Copy placeholder reference"
              className="inline-flex items-center gap-1 rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-[11px] text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground"
            >
              <Copy className="size-3 shrink-0" aria-hidden />
              <span>{placeholder}</span>
            </button>
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-2">
          <Button variant="outline" size="sm" onClick={() => setRotateOpen(true)}>
            <RotateCcw className="size-3.5" aria-hidden />
            Rotate
          </Button>
          {canSend && (
            <Button
              variant="outline"
              size="sm"
              onClick={() => onStartSend({ kind: 'text', source: secret.name, label: `local ${secret.name}` })}
            >
              <Send className="size-3.5" aria-hidden />
              Send
            </Button>
          )}
        </div>
      </div>

      {/* Masked value well — write-only, fixed dots, never a value */}
      <section className="rounded-xl border border-border-subtle bg-layer-1/75 px-4 py-3">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-3">
            <span className="text-xs font-medium text-fg-tertiary">Value</span>
            <span
              aria-label="Masked secret value"
              className="font-mono text-sm tracking-[0.2em] text-fg-secondary select-none"
            >
              ••••••••••••••••
            </span>
          </div>
          <span className="text-[11px] text-fg-tertiary">Write-only · never returned to the UI</span>
        </div>
      </section>

      {/* Version timeline v1...vN */}
      <section className="flex flex-col gap-2">
        <div className="flex items-center justify-between">
          <h3 className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
            Version history ({secret.versions.length} kept)
          </h3>
          <span className="font-mono text-[11px] text-fg-tertiary tabular-nums">current v{secret.current}</span>
        </div>

        <div className="flex flex-wrap items-center gap-1.5" role="group" aria-label="Version timeline">
          {secret.versions.map((ver, idx) => {
            const isSelected = idx === safeIdx
            const isCurrent = idx === 0
            return (
              <button
                key={ver.v}
                type="button"
                aria-pressed={isSelected}
                onClick={() => setSelectedVerIdx(idx)}
                className={cn(
                  'inline-flex h-7 items-center gap-1 rounded-lg border px-2.5 font-mono text-xs transition-colors focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
                  isSelected
                    ? 'border-info-border bg-info-bg font-semibold text-info'
                    : 'border-border-subtle bg-background text-fg-secondary hover:bg-layer-1 hover:text-foreground',
                )}
              >
                <span>v{ver.v}</span>
                {isCurrent && <span className="font-sans text-[10.5px] font-normal opacity-80">· current</span>}
              </button>
            )
          })}
        </div>

        {activeVer && (
          <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border-subtle bg-layer-1/60 px-3.5 py-2.5 text-xs text-fg-secondary">
            <div className="flex flex-wrap items-center gap-1.5">
              <strong className="font-mono text-foreground">v{activeVer.v}</strong>
              <span aria-hidden>·</span>
              <span title={formatDateTime(activeVer.created)}>{formatDateTime(activeVer.created)}</span>
              <span aria-hidden>·</span>
              <span className="font-mono text-fg-tertiary">{activeVer.source}</span>
            </div>
            {safeIdx > 0 ? (
              <Button
                variant="outline"
                size="xs"
                disabled={restore.isPending}
                onClick={() => restore.mutate({ name: secret.name, back: safeIdx })}
              >
                <RotateCcw className="size-3" aria-hidden />
                Restore v{activeVer.v}
              </Button>
            ) : (
              <span className="text-[11px] text-fg-tertiary">Active version</span>
            )}
          </div>
        )}
      </section>

      {/* Note & metadata */}
      <section className="rounded-xl border border-border-subtle bg-layer-1/60 px-4 py-3.5">
        <h3 className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Note</h3>
        <p className={cn('mt-1.5 text-[13px]', secret.note ? 'text-foreground' : 'text-fg-tertiary')}>
          {secret.note || 'No note attached. Add or update the note when rotating this secret.'}
        </p>
        <div className="mt-3 grid grid-cols-2 gap-3 border-t border-border-subtle pt-3 text-xs">
          <div>
            <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">Updated</div>
            <div className="mt-0.5 text-foreground" title={formatDateTime(secret.updated)}>
              {formatRelativeTime(secret.updated)} · {formatDateTime(secret.updated)}
            </div>
          </div>
          <div>
            <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">Expiry</div>
            <div className="mt-0.5 text-foreground">
              {secret.expires ? formatDateTime(secret.expires) : 'Never'}
            </div>
          </div>
        </div>
      </section>

      {/* Danger zone */}
      <section className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger-border/30 bg-danger-bg/40 px-4 py-3">
        <div>
          <div className="text-xs font-semibold text-foreground">Danger zone</div>
          <div className="text-xs text-fg-secondary">
            Permanently delete <span className="font-mono">{secret.name}</span> and all {secret.versions.length} kept{' '}
            {secret.versions.length === 1 ? 'version' : 'versions'}.
          </div>
        </div>
        <Button
          variant="outline"
          size="xs"
          className="border-danger-border/40 text-danger hover:bg-danger-bg hover:text-danger"
          disabled={remove.isPending}
          onClick={() =>
            confirm(`Delete ${secret.name} and all ${secret.versions.length} versions?`) &&
            remove.mutate(secret.name)
          }
        >
          <Trash2 className="size-3.5" aria-hidden />
          Delete secret
        </Button>
      </section>
    </div>
  )
}

/** External item detail pane (Bitwarden / AWS Secrets Manager). */
function ExternalItemDetail({
  conn,
  entry,
  deleted,
  canSend,
  onStartSend,
  onSelectConnection,
  onRemovedOrRestored,
}: {
  conn: ConnInfo
  entry: ExtEntry
  deleted: boolean
  canSend: boolean
  onStartSend: (source: SendSource) => void
  onSelectConnection: (conn: string) => void
  onRemovedOrRestored: () => void
}) {
  const api = useApi()
  const [importName, setImportName] = useState(() => suggestImportName(entry.name))
  const [importTouched, setImportTouched] = useState(false)

  useEffect(() => {
    setImportName(suggestImportName(entry.name))
    setImportTouched(false)
  }, [entry.ref, entry.name])

  const importValidation = validateSecretName(importName)
  const importRef = useAction(
    (v: { ref: string; name: string }) => api.import_external_secret(conn.conn, v.ref, v.name, null),
    {
      keys: [queryKeys.secrets],
      onSuccess: (s) => {
        notify.success(`Imported as ${s.name} v${s.current}; {{secret:${s.name}}}`)
      },
    },
  )

  const remove = useAction(
    (permanent: boolean) =>
      api.delete_external_secret(conn.conn, entry.ref, permanent ? 'permanent' : { recoverable: { days: null } }),
    {
      keys: [queryKeys.secretExternal],
      onSuccess: (out, permanent) => {
        notify.success(
          out.recoverable_until && !permanent
            ? `Deleted ${entry.ref}; restorable until ${formatDateTime(out.recoverable_until)}`
            : `Deleted ${entry.ref} permanently`,
        )
        onRemovedOrRestored()
      },
    },
  )

  const restore = useAction(() => api.restore_external_secret(conn.conn, entry.ref), {
    keys: [queryKeys.secretExternal],
    onSuccess: () => {
      notify.success(`Restored ${entry.ref}`)
      onRemovedOrRestored()
    },
  })

  const defaultKey = defaultExternalKey(entry, conn.backend)
  const placeholder = placeholderOf(entry.ref, defaultKey)
  const refs = valueRefs(entry, conn.backend)
  const Icon = conn.backend === 'aws' ? Cloud : KeyRound

  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-5 px-5 py-5">
      {/* Breadcrumb & header */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="mb-1 flex flex-wrap items-center gap-1.5 text-xs text-fg-tertiary">
            <button
              type="button"
              onClick={() => onSelectConnection(conn.conn)}
              className="inline-flex items-center gap-1 hover:text-foreground"
            >
              <Icon className="size-3" aria-hidden />
              <span>{backendLabel(conn.backend)}</span>
              <span aria-hidden>·</span>
              <span className="font-mono">{conn.conn}</span>
            </button>
            {entry.location && (
              <>
                <span aria-hidden>/</span>
                <span className="truncate">{entry.location}</span>
              </>
            )}
          </div>
          <h2 className="text-lg font-semibold tracking-tight break-words text-foreground">{entry.name}</h2>
          <div className="mt-2 flex flex-wrap items-center gap-1.5">
            <span className="rounded-full border border-border-subtle bg-layer-1 px-2 py-0.5 text-[11px] font-medium text-fg-secondary">
              {entry.kind}
            </span>
            {deleted && entry.recoverable_until && (
              <span className="inline-flex items-center gap-1 rounded-full border border-[var(--share-amber)]/35 bg-[var(--share-amber)]/12 px-2 py-0.5 text-[11px] font-medium text-[var(--share-amber)]">
                Restorable until {formatDateTime(entry.recoverable_until)}
              </span>
            )}
            <button
              type="button"
              onClick={() => copyPlaceholderText(placeholder)}
              aria-label={`Copy reference to ${entry.name}`}
              className="inline-flex items-center gap-1 rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-[11px] text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground"
            >
              <Copy className="size-3 shrink-0" aria-hidden />
              <span className="break-all">{placeholder}</span>
            </button>
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-2">
          {deleted ? (
            <Button variant="outline" size="sm" disabled={restore.isPending} onClick={() => restore.mutate(undefined)}>
              <RotateCcw className="size-3.5" aria-hidden />
              Restore
            </Button>
          ) : (
            <>
              <Button variant="outline" size="sm" onClick={() => copyPlaceholderText(placeholder)}>
                <Copy className="size-3.5" aria-hidden />
                Copy ref
              </Button>
              {canSend && entry.kind !== 'binary' && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => {
                    const ref = defaultKey ? `${entry.ref}#${defaultKey}` : entry.ref
                    onStartSend({ kind: 'text', source: ref, label: ref })
                  }}
                >
                  <Send className="size-3.5" aria-hidden />
                  Send
                </Button>
              )}
            </>
          )}
        </div>
      </div>

      {/* Reference metadata */}
      <div className="rounded-xl border border-border-subtle bg-layer-1/60 px-4 py-3 text-xs">
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
          <div>
            <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">Reference</div>
            <div className="mt-0.5 font-mono break-all text-foreground">{entry.ref}</div>
          </div>
          <div>
            <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">Location</div>
            <div className="mt-0.5 text-foreground">{entry.location || 'Root / No folder'}</div>
          </div>
        </div>
      </div>

      {/* Fields & per-field Reveal */}
      {!deleted && (
        <section className="flex flex-col gap-2">
          <div className="flex items-center justify-between">
            <h3 className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Fields</h3>
            {!conn.settings.allow_reveal && (
              <span className="text-[11px] text-fg-tertiary">Reveal disabled in connection settings</span>
            )}
          </div>

          {refs.length === 0 ? (
            <div className="rounded-xl border border-border-subtle bg-layer-1/60 px-4 py-3 text-xs text-fg-tertiary">
              {entry.kind === 'binary' ? 'Binary secret — no text fields to reveal.' : 'No field metadata reported.'}
            </div>
          ) : (
            <div className="flex flex-col gap-2">
              {refs.map((v) => (
                <div
                  key={v.ref}
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border-subtle bg-layer-1/70 px-3.5 py-2.5"
                >
                  <div className="flex min-w-0 items-center gap-2.5">
                    <span className="rounded-md border border-border-subtle bg-background px-2 py-0.5 font-mono text-[11px] text-fg-secondary">
                      #{v.label}
                    </span>
                    <span
                      aria-label={`Masked ${v.label}`}
                      className="font-mono text-xs tracking-[0.18em] text-fg-tertiary select-none"
                    >
                      ••••••••••••
                    </span>
                  </div>
                  <Reveal conn={conn.conn} refText={v.ref} label={v.label} allowed={conn.settings.allow_reveal} />
                </div>
              ))}
            </div>
          )}
        </section>
      )}

      {/* External versions */}
      {entry.versions.length > 0 && (
        <section className="flex flex-col gap-2">
          <h3 className="text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Revisions</h3>
          <div className="rounded-xl border border-border-subtle bg-layer-1/60 px-3.5 py-2">
            {entry.versions.map((ver) => (
              <div
                key={ver.id}
                className="flex flex-wrap items-center justify-between gap-2 border-b border-border-subtle py-1.5 text-xs last:border-0"
              >
                <span className="font-mono text-foreground">{ver.stages[0] ?? 'rev'}</span>
                <span className="text-fg-secondary">{formatDateTime(ver.changed ?? ver.id)}</span>
              </div>
            ))}
          </div>
        </section>
      )}

      {/* Import to local vault */}
      {!deleted && (
        <section className="rounded-xl border border-border-subtle bg-layer-1/60 px-4 py-3.5">
          <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
            <Download className="size-3.5 text-fg-secondary" aria-hidden />
            <span>Import snapshot to local vault</span>
          </div>
          <p className="mt-1 text-xs text-fg-secondary">
            Copies the current value into your local vault under a local name. Snapshots do not follow future rotations.
          </p>
          <form
            className="mt-3 flex flex-wrap items-center gap-2"
            onSubmit={(e) => {
              e.preventDefault()
              setImportTouched(true)
              if (!importValidation.ok) return
              const ref = defaultKey ? `${entry.ref}#${defaultKey}` : entry.ref
              importRef.mutate({ ref, name: importValidation.name })
            }}
          >
            <Input
              value={importName}
              onChange={(e) => setImportName(e.target.value)}
              onBlur={() => setImportTouched(true)}
              placeholder="Local secret name"
              aria-label={`Local name for ${entry.name}`}
              className="h-8 max-w-xs flex-1 font-mono text-xs"
              spellCheck={false}
            />
            <Button type="submit" variant="outline" size="sm" disabled={!importValidation.ok || importRef.isPending}>
              {importRef.isPending ? 'Importing…' : 'Import to vault'}
            </Button>
          </form>
          {importTouched && !importValidation.ok && (
            <p className="mt-1 text-xs text-danger">{importValidation.error}</p>
          )}
        </section>
      )}

      {/* Danger zone */}
      {!deleted && (
        <section className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger-border/30 bg-danger-bg/40 px-4 py-3">
          <div>
            <div className="text-xs font-semibold text-foreground">Danger zone</div>
            <div className="text-xs text-fg-secondary">
              {conn.backend === 'aws'
                ? `Delete schedules removal in AWS (${conn.settings.delete_recovery_days}-day recovery window).`
                : 'Delete moves this item to the Bitwarden trash.'}
            </div>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Button
              variant="outline"
              size="xs"
              className="border-danger-border/40 text-danger hover:bg-danger-bg hover:text-danger"
              disabled={remove.isPending}
              onClick={() =>
                confirm(
                  conn.backend === 'aws'
                    ? `Delete ${entry.name}? AWS keeps it for ${conn.settings.delete_recovery_days} days; Restore undoes it.`
                    : `Move ${entry.name} to the Bitwarden trash?`,
                ) && remove.mutate(false)
              }
            >
              <Trash2 className="size-3.5" aria-hidden />
              Delete
            </Button>
            {conn.settings.allow_permanent_delete && (
              <Button
                variant="outline"
                size="xs"
                className="border-danger-border/50 text-danger hover:bg-danger-bg hover:text-danger"
                disabled={remove.isPending}
                onClick={() =>
                  confirm(`Delete ${entry.name} permanently? This cannot be undone.`) && remove.mutate(true)
                }
              >
                Delete permanently
              </Button>
            )}
          </div>
        </section>
      )}
    </div>
  )
}

/** External connection detail pane: status, Unlock/Login, Browse toggle, Ask rules, tidy Settings cards, Remove. */
function ConnectionDetail({
  info,
  isExpanded,
  onToggleBrowse,
  canSendFile,
  onSendFile,
  onRemoved,
}: {
  info: ConnInfo
  isExpanded: boolean
  onToggleBrowse: () => void
  canSendFile: boolean
  onSendFile?: () => void
  onRemoved: () => void
}) {
  const api = useApi()
  const qc = useQueryClient()
  const [authPanel, setAuthPanel] = useState<'unlock' | 'login' | null>(null)

  useEffect(() => {
    setAuthPanel(null)
  }, [info.conn, info.status.state])

  const lock = useAction(() => api.connection_lock(info.conn), { keys: [queryKeys.secretConnections] })
  const remove = useAction(() => api.remove_secret_connection(info.conn), {
    keys: [queryKeys.secretConnections, ['always-ask']],
    onSuccess: () => {
      notify.success(`Removed ${info.conn}`)
      onRemoved()
    },
  })

  const refresh = () => void qc.invalidateQueries({ queryKey: queryKeys.secretConnections })
  const state = info.status.state
  const detail = statusDetail(info.status)
  const Icon = info.backend === 'aws' ? Cloud : KeyRound

  const showUnlock = authPanel === 'unlock' || state === 'locked'
  const showLogin = authPanel === 'login' || (state === 'logged_out' && info.backend === 'bw')

  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-5 px-5 py-5">
      {/* Header */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1">
          <div className="mb-1 flex items-center gap-1.5 text-xs text-fg-tertiary">
            <Icon className="size-3.5" aria-hidden />
            <span>External connection</span>
            <span aria-hidden>/</span>
            <span>{backendLabel(info.backend)}</span>
          </div>
          <h2 className="font-mono text-lg font-semibold tracking-tight text-foreground">{info.conn}</h2>
          <p className="mt-0.5 text-[13px] text-fg-secondary">{info.summary}</p>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            <span
              className={cn(
                'inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11px] font-medium',
                state === 'ready'
                  ? 'border-success-border/35 bg-success-bg text-success'
                  : state === 'locked' || state === 'logged_out'
                    ? 'border-[var(--share-amber)]/35 bg-[var(--share-amber)]/12 text-[var(--share-amber)]'
                    : 'border-danger-border/35 bg-danger-bg text-danger',
              )}
            >
              <span
                className={cn(
                  'size-1.5 rounded-full',
                  state === 'ready'
                    ? 'bg-success'
                    : state === 'locked' || state === 'logged_out'
                      ? 'bg-[var(--share-amber)]'
                      : 'bg-danger',
                )}
              />
              {statusLabel(info.status)}
            </span>
            {detail && <span className="text-xs text-fg-tertiary">{detail}</span>}
          </div>
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-2">
          {state === 'ready' && (
            <Button variant="outline" size="sm" onClick={onToggleBrowse}>
              <FolderOpen className="size-3.5" aria-hidden />
              {isExpanded ? 'Hide items' : 'Browse items'}
            </Button>
          )}
          {info.backend === 'bw' && state === 'ready' && (
            <Button variant="outline" size="sm" disabled={lock.isPending} onClick={() => lock.mutate(undefined)}>
              <Lock className="size-3.5" aria-hidden />
              Lock
            </Button>
          )}
          {info.backend === 'bw' && canSendFile && onSendFile && (
            <Button variant="outline" size="sm" onClick={onSendFile}>
              <Send className="size-3.5" aria-hidden />
              Send a file…
            </Button>
          )}
        </div>
      </div>

      {/* Unlock / Login cards */}
      {showUnlock && (
        <UnlockCard
          conn={info.conn}
          account={accountOf(info)}
          onUnlock={async (pw) => {
            await api.connection_unlock(info.conn, pw)
            setAuthPanel(null)
            refresh()
          }}
        />
      )}
      {showLogin && !showUnlock && (
        <LoginCard
          conn={info.conn}
          email={accountOf(info)}
          method={info.login ?? 'api_key'}
          onDone={() => {
            setAuthPanel('unlock')
            refresh()
          }}
        />
      )}

      {/* Ask before every ... */}
      <section className="rounded-xl border border-border-subtle bg-layer-1/70 px-4 py-3.5">
        <h3 className="mb-2 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Approval prompts</h3>
        <AskSwitches info={info} />
      </section>

      {/* Per-connection settings as tidy cards (no accordions) */}
      <ConnSettingsCards info={info} />

      {/* Danger zone */}
      <section className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger-border/30 bg-danger-bg/40 px-4 py-3">
        <div>
          <div className="text-xs font-semibold text-foreground">Remove connection</div>
          <div className="text-xs text-fg-secondary">
            Removes stored credentials, config, and always-ask rules from theuth. Your secrets in {backendLabel(info.backend)} stay untouched.
          </div>
        </div>
        <Button
          variant="outline"
          size="xs"
          className="border-danger-border/40 text-danger hover:bg-danger-bg hover:text-danger"
          disabled={remove.isPending}
          onClick={() =>
            confirm(
              `Remove ${info.conn}? Its stored credentials, its config and its always-ask entries go; the secrets in ${backendLabel(info.backend)} stay.`,
            ) && remove.mutate(undefined)
          }
        >
          <Trash2 className="size-3.5" aria-hidden />
          Remove {info.conn}
        </Button>
      </section>
    </div>
  )
}

/** Bitwarden Send detail pane. */
function SendDetail({
  conn,
  id,
  onRevoked,
}: {
  conn: string
  id: string
  onRevoked: () => void
}) {
  const api = useApi()
  const list = useQuery({
    queryKey: queryKeys.secretSends(conn),
    queryFn: () => api.list_sends(conn),
  })
  const revoke = useAction((sendId: string) => api.revoke_send(sendId), {
    keys: [queryKeys.secretSends(conn)],
    onSuccess: () => {
      notify.success('Send revoked')
      onRevoked()
    },
  })

  const send: SendRecord | undefined = list.data?.find((s) => s.id === id)
  if (list.isLoading) {
    return <div className="p-6 text-sm text-fg-tertiary">Loading Send details…</div>
  }
  if (!send) {
    return <div className="p-6 text-sm text-fg-tertiary">This Send is no longer available.</div>
  }

  const { title, size } = sendDisplayTitle(send)
  const active = send.status === 'active'
  const countdown = active ? formatSendCountdown(send.expiration_ms ?? send.deletion_ms) : null
  const pct = send.max_access ? Math.min(100, Math.round((send.access_count / send.max_access) * 100)) : null

  return (
    <div className="mx-auto flex w-full max-w-2xl flex-col gap-5 px-5 py-5">
      <div>
        <div className="mb-1 flex items-center gap-1.5 text-xs text-fg-tertiary">
          <Send className="size-3" aria-hidden />
          <span>Bitwarden Send</span>
          <span aria-hidden>/</span>
          <span className="font-mono">bw/{send.conn}</span>
        </div>
        <h2 className="font-mono text-lg font-semibold tracking-tight break-all text-foreground">
          {title}
          {size && <span className="font-sans text-sm font-normal text-fg-secondary"> · {size}</span>}
        </h2>
        <div className="mt-2 flex flex-wrap items-center gap-1.5">
          <span
            className={cn(
              'rounded-full border px-2 py-0.5 text-[11px] font-medium',
              active
                ? 'border-success-border/35 bg-success-bg text-success'
                : 'border-border-subtle bg-layer-1 text-fg-secondary',
            )}
          >
            {send.status.replace(/_/g, ' ')}
          </span>
          <span className="rounded-full border border-border-subtle bg-layer-1 px-2 py-0.5 text-[11px] text-fg-secondary">
            {send.has_password ? 'Password protected' : 'No password'}
          </span>
          <span className="rounded-full border border-border-subtle bg-layer-1 px-2 py-0.5 text-[11px] text-fg-secondary">
            {send.kind}
          </span>
        </div>
      </div>

      {/* Link well (never rendered) */}
      <section className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border-subtle bg-layer-1/75 px-4 py-3">
        <div>
          <div className="text-xs font-medium text-foreground">Encrypted Send link</div>
          <div className="text-[11px] text-fg-tertiary">Never rendered on screen · copied clipboard clears after 60 s</div>
        </div>
        <Button
          variant="outline"
          size="sm"
          disabled={!active}
          onClick={() => void copySendLink(api, send.id)}
        >
          <Copy className="size-3.5" aria-hidden />
          Copy link
        </Button>
      </section>

      {/* Details card */}
      <section className="grid grid-cols-1 gap-4 rounded-xl border border-border-subtle bg-layer-1/60 p-4 text-xs sm:grid-cols-2">
        <div>
          <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">
            {send.expiration_ms !== null ? 'Expires' : 'Deletes'}
          </div>
          <div className="mt-1 font-mono text-sm font-medium text-foreground">
            {countdown ?? formatDateTime(send.expiration_ms ?? send.deletion_ms)}
          </div>
          <div className="mt-0.5 text-[11px] text-fg-secondary">
            {formatDateTime(send.expiration_ms ?? send.deletion_ms)}
          </div>
        </div>

        <div>
          <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">Opens</div>
          <div className="mt-1 flex items-center gap-2">
            <span className="font-mono text-sm font-medium text-foreground tabular-nums">
              {send.access_count}
              {send.max_access !== null ? ` of ${send.max_access}` : ''}
            </span>
            {pct !== null && (
              <div className="h-1.5 w-20 overflow-hidden rounded-full bg-layer-2">
                <div className="h-full rounded-full bg-info" style={{ width: `${pct}%` }} />
              </div>
            )}
          </div>
        </div>

        <div>
          <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">Source</div>
          <div className="mt-1 inline-flex rounded-md border border-border-subtle bg-background px-2 py-0.5 font-mono text-[11px] text-fg-secondary">
            {send.source_ref}
          </div>
        </div>

        {send.link_secret && (
          <div>
            <div className="text-[10.5px] tracking-wider text-fg-tertiary uppercase">Vault link record</div>
            <div className="mt-1 font-mono text-[11px] text-fg-secondary">{send.link_secret}</div>
          </div>
        )}
      </section>

      {/* Danger zone */}
      {active && (
        <section className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-danger-border/30 bg-danger-bg/40 px-4 py-3">
          <div>
            <div className="text-xs font-semibold text-foreground">Revoke Send</div>
            <div className="text-xs text-fg-secondary">
              Deletes the Send in Bitwarden and removes its link secret immediately.
            </div>
          </div>
          <Button
            variant="outline"
            size="xs"
            className="border-danger-border/40 text-danger hover:bg-danger-bg hover:text-danger"
            disabled={revoke.isPending}
            onClick={() => confirm(`Revoke ${send.link_secret ?? send.name}?`) && revoke.mutate(send.id)}
          >
            <Trash2 className="size-3.5" aria-hidden />
            Revoke Send
          </Button>
        </section>
      )}
    </div>
  )
}

export interface VaultDetailPaneProps {
  selection: VaultSelection
  secrets: readonly SecretInfo[]
  connections: readonly ConnInfo[]
  keyStore?: string
  canConns: boolean
  canSend: boolean
  canSendFile: boolean
  expandedConns: ReadonlySet<string>
  onToggleConnExpand: (conn: string) => void
  onSelect: (next: VaultSelection) => void
  onBack: () => void
  onOpenAddSecret: () => void
  onOpenAddConnection: () => void
  onStartSend: (source: SendSource) => void
  onSendFile?: () => void
  className?: string
}

export function VaultDetailPane({
  selection,
  secrets,
  connections,
  keyStore,
  canConns,
  canSend,
  canSendFile,
  expandedConns,
  onToggleConnExpand,
  onSelect,
  onBack,
  onOpenAddSecret,
  onOpenAddConnection,
  onStartSend,
  onSendFile,
  className,
}: VaultDetailPaneProps) {
  const localSecret = selection?.kind === 'local' ? secrets.find((s) => s.name === selection.name) : undefined
  const connInfo =
    selection?.kind === 'connection'
      ? connections.find((c) => c.conn === selection.conn)
      : selection?.kind === 'external'
        ? connections.find((c) => c.conn === selection.conn)
        : undefined

  return (
    <main
      aria-label="Vault item details"
      className={cn('flex min-h-0 min-w-0 flex-1 flex-col bg-background', className)}
    >
      {/* Narrow / mobile back bar */}
      {selection !== null && (
        <div className="flex h-10 shrink-0 items-center border-b border-border-subtle px-3 md:hidden">
          <Button variant="ghost" size="xs" onClick={onBack} aria-label="Back to Vault list">
            <ArrowLeft className="size-3.5" aria-hidden />
            Back to Vault
          </Button>
        </div>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto pb-[var(--safe-bottom)]">
        {selection?.kind === 'local' && localSecret ? (
          <LocalSecretDetail
            secret={localSecret}
            keyStore={keyStore}
            canSend={canSend}
            onStartSend={onStartSend}
            onDeleted={() => onSelect(null)}
          />
        ) : selection?.kind === 'external' && connInfo ? (
          <ExternalItemDetail
            conn={connInfo}
            entry={selection.entry}
            deleted={selection.deleted}
            canSend={canSend}
            onStartSend={onStartSend}
            onSelectConnection={(c) => onSelect({ kind: 'connection', conn: c })}
            onRemovedOrRestored={() => onSelect(null)}
          />
        ) : selection?.kind === 'connection' && connInfo ? (
          <ConnectionDetail
            info={connInfo}
            isExpanded={expandedConns.has(connInfo.conn)}
            onToggleBrowse={() => onToggleConnExpand(connInfo.conn)}
            canSendFile={canSendFile}
            onSendFile={onSendFile}
            onRemoved={() => onSelect(null)}
          />
        ) : selection?.kind === 'send' ? (
          <SendDetail
            conn={selection.conn}
            id={selection.id}
            onRevoked={() => onSelect(null)}
          />
        ) : (
          <EmptyDetail
            localCount={secrets.length}
            connCount={connections.length}
            keyStore={keyStore}
            canConns={canConns}
            onAddSecret={onOpenAddSecret}
            onAddConnection={onOpenAddConnection}
          />
        )}
      </div>
    </main>
  )
}
