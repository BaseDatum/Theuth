import { useQuery } from '@tanstack/react-query'
import { Row, useAction } from '@/components/settings/shared'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { queryKeys, useApi } from '@/lib/rpc'
import {
  SECRET_UX_DEFAULTS,
  type SecretUxSettings,
  useSecretShowApi,
  useSecretShowMethod,
} from '@/lib/secret-show-wire'
import { useQuerySupport } from '@/rpc/capabilities'
import type { ConnInfo, ConnSettings, ExternalSettings } from '@/rpc/bindings/method.secrets.output'
import { type Direction, alwaysAskKey } from './labels'
import { EXTERNAL_DEFAULTS } from './types'

type Flag = { [K in keyof ConnSettings]: ConnSettings[K] extends boolean ? K : never }[keyof ConnSettings]
type Count = { [K in keyof ConnSettings]: ConnSettings[K] extends number ? K : never }[keyof ConnSettings]
/** One `{ key, value }` write of a settings record, key and value in step. */
type Write<T> = { [K in keyof T]: { key: K; value: T[K] } }[keyof T]

/** D20's per-connection switches, each with its one-sentence cost (§8). `bw`: Bitwarden only. */
const FLAGS: { key: Flag; label: string; cost: string; bw?: boolean }[] = [
  { key: 'allow_reveal', label: 'Reveal', cost: 'Your Reveal button on this page shows values on this screen; each reveal is logged.' },
  { key: 'allow_permanent_delete', label: 'Allow permanent delete', cost: 'A delete may skip the recovery window or the trash; a mistake cannot be undone.' },
  { key: 'remember_unlock', label: 'Remember unlock', cost: "Bitwarden stays unlocked across restarts; this machine's key then protects your vault instead of your master password.", bw: true },
  { key: 'lock_on_sleep', label: 'Lock on sleep', cost: 'Locks when this Mac sleeps, its display sleeps or its screen locks (macOS app only); the next use asks for the master password.', bw: true },
  { key: 'agent_may_request_login', label: 'Agent may ask you to log in', cost: 'A logged-out connection shows you a login card for the agent’s call instead of failing it.', bw: true },
  { key: 'expose_password_history', label: 'Expose password history', cost: 'References may reach a login’s old passwords (#password:-1 … -4).', bw: true },
  { key: 'expose_totp_seed', label: 'Expose TOTP seed', cost: 'References may expand the TOTP seed itself, not only the current code.', bw: true },
  { key: 'mcp_config_refs', label: 'References in MCP config', cost: 'MCP servers expand this connection’s references at connect time; only while reads do not always ask.' },
  { key: 'send_owner_only', label: 'Only you answer Send cards', cost: 'Off: the double, an app press or a chat user may approve a Send.', bw: true },
  { key: 'send_link_to_agent', label: 'Send link to the agent', cost: 'The agent receives the Send link itself; it enters the transcript.', bw: true },
  { key: 'manage_all_sends', label: 'Manage all Sends', cost: 'List and revoke Sends theuth did not create.', bw: true },
]

/** `max`: the engine's own bound (AWS's 7–30 day window); none where the engine sets none. */
const COUNTS: { key: Count; label: string; cost: string; min: number; max?: number; aws?: boolean; bw?: boolean }[] = [
  { key: 'delete_recovery_days', label: 'Recovery window (days)', cost: 'How long AWS keeps a deleted secret before it purges it (7–30).', min: 7, max: 30, aws: true },
  { key: 'lock_after_idle_secs', label: 'Lock after idle (seconds)', cost: '0 locks only on quit; the unlock card reappears on the next use.', min: 0, bw: true },
]

/** §8: "Ask before every …" — a second view of the connection's `secret:` entries in `tools.always_ask`. */
export function AskSwitches({ info }: { info: ConnInfo }) {
  const api = useApi()
  const set = useAction((v: { dir: Direction; on: boolean }) => api.set_always_ask(null, alwaysAskKey(info.backend, info.conn, v.dir), v.on), {
    keys: [queryKeys.secretConnections, ['always-ask']],
  })
  const dirs: Direction[] = ['read', 'write', 'delete', ...(info.backend === 'bw' ? (['send'] as const) : [])]
  return (
    <span className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-fg-secondary">
      Ask before every
      {dirs.map((dir) => (
        <label key={dir} className="flex items-center gap-1.5">
          <Switch
            size="sm"
            aria-label={`Ask before every ${dir} on ${info.conn}`}
            checked={(dir === 'send' ? info.ask.send : info.ask[dir]) ?? false}
            disabled={set.isPending}
            onCheckedChange={(on) => set.mutate({ dir, on })}
          />
          {dir === 'send' ? 'Send' : dir}
        </label>
      ))}
    </span>
  )
}

/** §8's Settings disclosure on a connection row: every per-connection D20 key, written by `set_connection_setting`. */
export function ConnSettingsPanel({ info }: { info: ConnInfo }) {
  const api = useApi()
  const set = useAction((v: Write<ConnSettings>) => api.set_connection_setting(info.conn, v.key, v.value), {
    keys: [queryKeys.secretConnections],
  })
  const s = info.settings
  return (
    <div className="ml-4 border-l border-border-subtle pl-4">
      {FLAGS.filter((f) => !f.bw || info.backend === 'bw').map((f) => (
        <Row key={f.key} label={f.label} description={f.cost}>
          <Switch aria-label={`${f.label} on ${info.conn}`} checked={s[f.key]} disabled={set.isPending} onCheckedChange={(value) => set.mutate({ key: f.key, value })} />
        </Row>
      ))}
      {COUNTS.filter((c) => (!c.aws || info.backend === 'aws') && (!c.bw || info.backend === 'bw')).map((c) => (
        <Row key={c.key} label={c.label} description={c.cost}>
          <Input
            type="number"
            min={c.min}
            max={c.max}
            defaultValue={s[c.key]}
            aria-label={`${c.label} on ${info.conn}`}
            className="h-8 w-24"
            onBlur={(e) => {
              const n = Number(e.currentTarget.value)
              if (Number.isInteger(n) && n >= c.min && (c.max === undefined || n <= c.max) && n !== s[c.key]) set.mutate({ key: c.key, value: n })
            }}
          />
        </Row>
      ))}
      <Row label="Writes may reach organisations" description="Creates, updates and deletes may target organisation collections, not only your personal vault.">
        <Switch
          aria-label={`Writes may reach organisations on ${info.conn}`}
          checked={s.write_scope === 'personal_and_org'}
          disabled={set.isPending}
          onCheckedChange={(on) => set.mutate({ key: 'write_scope', value: on ? 'personal_and_org' : 'personal' })}
        />
      </Row>
    </div>
  )
}

const ACCESS_FLAGS: readonly Flag[] = ['allow_reveal', 'allow_permanent_delete', 'mcp_config_refs']
const SESSION_FLAGS: readonly Flag[] = ['remember_unlock', 'lock_on_sleep', 'agent_may_request_login']
const FIELDS_SENDS_FLAGS: readonly Flag[] = ['expose_password_history', 'expose_totp_seed', 'send_owner_only', 'send_link_to_agent', 'manage_all_sends']

/**
 * Tidy card-based connection settings for the Vault connection detail pane (replaces inline accordions).
 * Uses the same `set_connection_setting` RPC and D20 keys as `ConnSettingsPanel`.
 */
export function ConnSettingsCards({ info }: { info: ConnInfo }) {
  const api = useApi()
  const set = useAction((v: Write<ConnSettings>) => api.set_connection_setting(info.conn, v.key, v.value), {
    keys: [queryKeys.secretConnections],
  })
  const s = info.settings
  const byKey = new Map(FLAGS.map((f) => [f.key, f]))
  const countByKey = new Map(COUNTS.map((c) => [c.key, c]))

  const renderFlag = (key: Flag) => {
    const f = byKey.get(key)
    if (!f || (f.bw && info.backend !== 'bw')) return null
    return (
      <div key={f.key} className="flex items-start justify-between gap-4 border-b border-border-subtle py-3 last:border-0">
        <div className="min-w-0">
          <div className="text-[13px] font-medium text-foreground">{f.label}</div>
          <div className="mt-0.5 text-xs text-fg-secondary">{f.cost}</div>
        </div>
        <Switch
          aria-label={`${f.label} on ${info.conn}`}
          checked={s[f.key]}
          disabled={set.isPending}
          onCheckedChange={(value) => set.mutate({ key: f.key, value })}
        />
      </div>
    )
  }

  const renderCount = (key: Count) => {
    const c = countByKey.get(key)
    if (!c || (c.aws && info.backend !== 'aws') || (c.bw && info.backend !== 'bw')) return null
    return (
      <div key={c.key} className="flex items-start justify-between gap-4 border-b border-border-subtle py-3 last:border-0">
        <div className="min-w-0">
          <div className="text-[13px] font-medium text-foreground">{c.label}</div>
          <div className="mt-0.5 text-xs text-fg-secondary">{c.cost}</div>
        </div>
        <Input
          key={`${c.key}-${s[c.key]}`}
          type="number"
          min={c.min}
          max={c.max}
          defaultValue={s[c.key]}
          aria-label={`${c.label} on ${info.conn}`}
          className="h-8 w-24 shrink-0"
          onBlur={(e) => {
            const n = Number(e.currentTarget.value)
            if (Number.isInteger(n) && n >= c.min && (c.max === undefined || n <= c.max) && n !== s[c.key]) set.mutate({ key: c.key, value: n })
          }}
        />
      </div>
    )
  }

  return (
    <div className="flex flex-col gap-3">
      <section className="rounded-xl border border-border-subtle bg-layer-1/70 px-4 py-3">
        <h4 className="mb-1 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Access & Deletion</h4>
        {ACCESS_FLAGS.map(renderFlag)}
        {renderCount('delete_recovery_days')}
        <div className="flex items-start justify-between gap-4 border-b border-border-subtle py-3 last:border-0">
          <div className="min-w-0">
            <div className="text-[13px] font-medium text-foreground">Writes may reach organisations</div>
            <div className="mt-0.5 text-xs text-fg-secondary">Creates, updates and deletes may target organisation collections, not only your personal vault.</div>
          </div>
          <Switch
            aria-label={`Writes may reach organisations on ${info.conn}`}
            checked={s.write_scope === 'personal_and_org'}
            disabled={set.isPending}
            onCheckedChange={(on) => set.mutate({ key: 'write_scope', value: on ? 'personal_and_org' : 'personal' })}
          />
        </div>
      </section>

      {info.backend === 'bw' && (
        <>
          <section className="rounded-xl border border-border-subtle bg-layer-1/70 px-4 py-3">
            <h4 className="mb-1 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Session & Vault Lock</h4>
            {SESSION_FLAGS.map(renderFlag)}
            {renderCount('lock_after_idle_secs')}
          </section>

          <section className="rounded-xl border border-border-subtle bg-layer-1/70 px-4 py-3">
            <h4 className="mb-1 text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">Fields & Bitwarden Sends</h4>
            {FIELDS_SENDS_FLAGS.map(renderFlag)}
          </section>
        </>
      )}
    </div>
  )
}

/** The harness-wide D20 keys (Settings › Security › Secrets). */
export function ExternalSettingsPanel() {
  const api = useApi()
  const can = useQuerySupport(['get_external_settings', 'set_external_setting'])
  const q = useQuery({ enabled: can, queryKey: queryKeys.secretExternalSettings, queryFn: () => api.get_external_settings() })
  const set = useAction((v: Write<ExternalSettings>) => api.set_external_setting(v.key, v.value), {
    keys: [queryKeys.secretExternalSettings],
  })
  const s = q.data ?? EXTERNAL_DEFAULTS
  return (
    <Row label="Copying a Send link needs your press" description="Off: any owner connection (a script, the TUI) may copy a link without a card.">
      <Switch aria-label="Copying a Send link needs your press" checked={s.copy_link_needs_press} disabled={!q.data || set.isPending} onCheckedChange={(value) => set.mutate({ key: 'copy_link_needs_press', value })} />
    </Row>
  )
}

function useSecretUxEditor() {
  const api = useSecretShowApi()
  const canRead = useSecretShowMethod('get_secret_ux_settings')
  const canWrite = useSecretShowMethod('set_secret_ux_setting')
  const q = useQuery({
    enabled: canRead && api !== null,
    queryKey: queryKeys.secretUxSettings,
    queryFn: () => api!.getSecretUxSettings(),
    retry: false,
  })
  const set = useAction((v: Write<SecretUxSettings>) => api!.setSecretUxSetting(v.key, v.value), {
    keys: [queryKeys.secretUxSettings],
  })
  const s = q.data ?? SECRET_UX_DEFAULTS
  const disabled = !q.data || !canWrite || !api || set.isPending
  return { s, set, disabled }
}

/** Settings › Security › Secrets › Secret display cards (`secrets.ux` display timeouts & vault gate). */
export function SecretDisplaySettingsPanel() {
  const { s, set, disabled } = useSecretUxEditor()
  return (
    <>
      <Row
        label="Allow showing vault secrets"
        description="Agents may present a local vault secret on an owner-only card after you approve the read. Loosening requires confirmation."
      >
        <Switch
          aria-label="Allow showing vault secrets"
          checked={s.allow_vault_show}
          disabled={disabled}
          onCheckedChange={(value) => set.mutate({ key: 'allow_vault_show', value })}
        />
      </Row>
      <Row
        label="Auto-hide after reveal (seconds)"
        description="Revealed values re-mask automatically after this many seconds (5–120)."
      >
        <Input
          key={`reveal-${s.reveal_timeout_secs}`}
          type="number"
          min={5}
          max={120}
          defaultValue={s.reveal_timeout_secs}
          disabled={disabled}
          aria-label="Auto-hide after reveal (seconds)"
          className="h-8 w-24"
          onBlur={(e) => {
            const n = Number(e.currentTarget.value)
            if (Number.isInteger(n) && n >= 5 && n <= 120 && n !== s.reveal_timeout_secs) {
              set.mutate({ key: 'reveal_timeout_secs', value: n })
            }
          }}
        />
      </Row>
      <Row
        label="Clear clipboard after copy (seconds)"
        description="Copied secret values are cleared from the clipboard after this delay if unchanged (5–300)."
      >
        <Input
          key={`clipboard-${s.clipboard_clear_secs}`}
          type="number"
          min={5}
          max={300}
          defaultValue={s.clipboard_clear_secs}
          disabled={disabled}
          aria-label="Clear clipboard after copy (seconds)"
          className="h-8 w-24"
          onBlur={(e) => {
            const n = Number(e.currentTarget.value)
            if (Number.isInteger(n) && n >= 5 && n <= 300 && n !== s.clipboard_clear_secs) {
              set.mutate({ key: 'clipboard_clear_secs', value: n })
            }
          }}
        />
      </Row>
      <Row
        label="Card expiry (seconds)"
        description="How long a shown secret card can be revealed or copied before expiring (30–3600)."
      >
        <Input
          key={`ttl-${s.card_ttl_secs}`}
          type="number"
          min={30}
          max={3600}
          defaultValue={s.card_ttl_secs}
          disabled={disabled}
          aria-label="Card expiry (seconds)"
          className="h-8 w-24"
          onBlur={(e) => {
            const n = Number(e.currentTarget.value)
            if (Number.isInteger(n) && n >= 30 && n <= 3600 && n !== s.card_ttl_secs) {
              set.mutate({ key: 'card_ttl_secs', value: n })
            }
          }}
        />
      </Row>
    </>
  )
}

/** Settings › Security › Secrets › Batched secret-read approvals (`secrets.ux` collect window & session remember). */
export function SecretBatchSettingsPanel() {
  const { s, set, disabled } = useSecretUxEditor()
  return (
    <>
      <Row
        label="Batch rapid secret-read approvals"
        description="Combine 2 or more secret-read approvals arriving in a short window into one card with per-secret chips."
      >
        <Switch
          aria-label="Batch rapid secret-read approvals"
          checked={s.batch_approvals_enabled}
          disabled={disabled}
          onCheckedChange={(value) => set.mutate({ key: 'batch_approvals_enabled', value })}
        />
      </Row>
      <Row
        label="Collection idle window (seconds)"
        description="Keep collecting approvals for this long after the latest arrival before sealing (0–30)."
      >
        <Input
          key={`idle-${s.batch_idle_secs}`}
          type="number"
          min={0}
          max={Math.min(30, s.batch_max_secs)}
          defaultValue={s.batch_idle_secs}
          disabled={disabled}
          aria-label="Collection idle window (seconds)"
          className="h-8 w-24"
          onBlur={(e) => {
            const n = Number(e.currentTarget.value)
            if (Number.isInteger(n) && n >= 0 && n <= 30 && n <= s.batch_max_secs && n !== s.batch_idle_secs) {
              set.mutate({ key: 'batch_idle_secs', value: n })
            }
          }}
        />
      </Row>
      <Row
        label="Maximum collection window (seconds)"
        description="Cap total collection time from the first arrival (5–120, at least the idle window)."
      >
        <Input
          key={`max-${s.batch_max_secs}`}
          type="number"
          min={Math.max(5, s.batch_idle_secs)}
          max={120}
          defaultValue={s.batch_max_secs}
          disabled={disabled}
          aria-label="Maximum collection window (seconds)"
          className="h-8 w-24"
          onBlur={(e) => {
            const n = Number(e.currentTarget.value)
            if (Number.isInteger(n) && n >= 5 && n <= 120 && n >= s.batch_idle_secs && n !== s.batch_max_secs) {
              set.mutate({ key: 'batch_max_secs', value: n })
            }
          }}
        />
      </Row>
      <Row
        label="Allow remembering secrets this session"
        description="Offer 'Don't ask again for these secrets this session' on batch cards. Applies only to the secret-read prompt; mutating or destructive tools still ask for their own risk."
      >
        <Switch
          aria-label="Allow remembering secrets this session"
          checked={s.allow_session_remember}
          disabled={disabled}
          onCheckedChange={(value) => set.mutate({ key: 'allow_session_remember', value })}
        />
      </Row>
    </>
  )
}
