import { Plus, Trash2 } from 'lucide-react'
import { useState } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { cn } from '@/lib/utils'
import { EnvColorDot } from './Badges'
import {
  ENV_COLORS,
  FENCE_META,
  FENCE_ORDER,
  POLICY_RULES_LABEL,
  POLICY_RULES_ORDER,
  PRIMITIVE_KIND_META,
  derivedGuardForEnv,
  fenceRank,
  resolveFence,
  rulesRank,
  type PrimitiveKind,
} from './helpers'
import type { Environment, Fence, PathAccess, PolicyRules, Primitive } from './types'

interface PrimitiveEditorProps {
  draft: Environment
  onChange: (next: Environment) => void
  /** Optional parent policy constraints (§20.1: children may only narrow). */
  minFence?: Fence
  minRules?: PolicyRules
}

/**
 * Inline composition & policy editor used when the detail view enters Edit mode.
 * Saving via `put_environment` writes the bundle as a `draft` (re-approval required if it was approved).
 */
export function EnvironmentEditor({ draft, onChange, minFence = 'open', minRules = 'normal' }: PrimitiveEditorProps) {
  const [addingKind, setAddingKind] = useState<PrimitiveKind>('var')
  const [varKey, setVarKey] = useState('')
  const [varValue, setVarValue] = useState('')
  const [secretKey, setSecretKey] = useState('')
  const [secretRef, setSecretRef] = useState('')
  const [fileName, setFileName] = useState('')
  const [fileEnv, setFileEnv] = useState('')
  const [fileContent, setFileContent] = useState('')
  const [pathGlob, setPathGlob] = useState('')
  const [pathAccess, setPathAccess] = useState<PathAccess>('read')
  const [hostRule, setHostRule] = useState('')
  const [mcpServer, setMcpServer] = useState('')
  const [mcpEnvText, setMcpEnvText] = useState('')
  const [loginName, setLoginName] = useState('')
  const [loginCommand, setLoginCommand] = useState('')
  const [loginCheck, setLoginCheck] = useState('')
  const [loginDeviceCode, setLoginDeviceCode] = useState(false)
  const [loginInteractive, setLoginInteractive] = useState(true)
  const [socketPath, setSocketPath] = useState('')

  const setPolicy = (patch: Partial<Environment['policy']>) =>
    onChange({
      ...draft,
      policy: {
        ...draft.policy,
        ...patch,
        guard: derivedGuardForEnv(draft.name),
      },
    })

  const removePrimitive = (index: number) =>
    onChange({ ...draft, primitives: draft.primitives.filter((_, i) => i !== index) })

  const addPrimitive = () => {
    let next: Primitive | null = null
    switch (addingKind) {
      case 'var':
        if (varKey.trim()) {
          next = { kind: 'var', key: varKey.trim(), value: varValue }
          setVarKey('')
          setVarValue('')
        }
        break
      case 'secret':
        if (secretKey.trim() && secretRef.trim()) {
          next = { kind: 'secret', key: secretKey.trim(), ref: secretRef.trim() }
          setSecretKey('')
          setSecretRef('')
        }
        break
      case 'file':
        if (fileName.trim()) {
          next = {
            kind: 'file',
            filename: fileName.trim(),
            content: fileContent,
            ...(fileEnv.trim() ? { env: fileEnv.trim() } : {}),
          }
          setFileName('')
          setFileEnv('')
          setFileContent('')
        }
        break
      case 'path':
        if (pathGlob.trim()) {
          next = { kind: 'path', glob: pathGlob.trim(), access: pathAccess }
          setPathGlob('')
        }
        break
      case 'host':
        if (hostRule.trim()) {
          next = { kind: 'host', rule: hostRule.trim() }
          setHostRule('')
        }
        break
      case 'mcp':
        if (mcpServer.trim()) {
          const env: Record<string, string> = {}
          for (const line of mcpEnvText.split('\n')) {
            const eq = line.indexOf('=')
            if (eq > 0) {
              const k = line.slice(0, eq).trim()
              const v = line.slice(eq + 1).trim()
              if (k) env[k] = v
            }
          }
          next = {
            kind: 'mcp',
            server: mcpServer.trim(),
            ...(Object.keys(env).length > 0 ? { env } : {}),
          }
          setMcpServer('')
          setMcpEnvText('')
        }
        break
      case 'login':
        if (loginName.trim() && loginCommand.trim()) {
          next = {
            kind: 'login',
            name: loginName.trim().toLowerCase(),
            command: loginCommand.trim(),
            ...(loginCheck.trim() ? { check: loginCheck.trim() } : {}),
            device_code: loginDeviceCode,
            interactive: loginInteractive,
            grants: [],
          }
          setLoginName('')
          setLoginCommand('')
          setLoginCheck('')
          setLoginDeviceCode(false)
          setLoginInteractive(true)
        }
        break
      case 'socket':
        if (socketPath.trim()) {
          next = { kind: 'socket', path: socketPath.trim() }
          setSocketPath('')
        }
        break
      case 'keychain':
        next = { kind: 'keychain' }
        break
    }
    if (next) onChange({ ...draft, primitives: [...draft.primitives, next] })
  }

  return (
    <div className="flex flex-col gap-6">
      {/* Identity & Color */}
      <div className="grid gap-3 rounded-xl border border-border-subtle bg-layer-1/60 p-4 sm:grid-cols-2">
        <div className="grid gap-1.5">
          <Label htmlFor="edit-env-title">Display title</Label>
          <Input
            id="edit-env-title"
            value={draft.title}
            onChange={(e) => onChange({ ...draft, title: e.target.value })}
          />
        </div>
        <div className="grid gap-1.5">
          <Label>Color</Label>
          <div className="flex h-9 items-center gap-2">
            {ENV_COLORS.map((c) => (
              <button
                key={c}
                type="button"
                aria-label={`Color ${c}`}
                onClick={() => onChange({ ...draft, color: c })}
                className={cn(
                  'flex size-6 items-center justify-center rounded-full border transition-all',
                  draft.color === c ? 'border-foreground ring-2 ring-ring/50' : 'border-border-subtle hover:border-border-strong',
                )}
              >
                <EnvColorDot color={c} className="size-3" />
              </button>
            ))}
          </div>
        </div>
      </div>

      {/* Policy / Guard rails */}
      <div className="flex flex-col gap-4 rounded-xl border border-border-subtle bg-layer-1/60 p-4">
        <div className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">Guard rails &amp; fence</div>

        <div className="grid gap-1.5">
          <Label>Approval rules</Label>
          <div className="inline-flex w-fit flex-wrap overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
            {POLICY_RULES_ORDER.map((r: PolicyRules) => {
              const active = draft.policy.rules === r
              const disallowed = rulesRank(r) < rulesRank(minRules)
              return (
                <button
                  key={r}
                  type="button"
                  disabled={disallowed}
                  title={disallowed ? `Parent requires at least ${POLICY_RULES_LABEL[minRules]}` : undefined}
                  onClick={() => !disallowed && setPolicy({ rules: r })}
                  className={cn(
                    'border-r border-border-subtle px-3 py-1.5 text-xs font-medium transition-colors last:border-r-0 disabled:cursor-not-allowed disabled:opacity-40',
                    active
                      ? r === 'ask_all'
                        ? 'bg-orange-600 text-white'
                        : 'bg-foreground text-background'
                      : 'text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                  )}
                >
                  {POLICY_RULES_LABEL[r]}
                </button>
              )
            })}
          </div>
        </div>

        <div className="grid gap-1.5">
          <Label>Fence</Label>
          <div className="inline-flex w-fit overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
            {FENCE_ORDER.map((f: Fence) => {
              const currentFence = resolveFence(draft.policy.fence)
              const active = currentFence === f
              const disallowed = fenceRank(f) < fenceRank(minFence)
              return (
                <button
                  key={f}
                  type="button"
                  disabled={disallowed}
                  title={disallowed ? `Parent requires at least ${FENCE_META[minFence].label}` : FENCE_META[f].description}
                  onClick={() => !disallowed && setPolicy({ fence: f })}
                  className={cn(
                    'border-r border-border-subtle px-3 py-1.5 text-xs font-medium transition-colors last:border-r-0 disabled:cursor-not-allowed disabled:opacity-40',
                    active ? 'bg-foreground text-background' : 'text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                  )}
                >
                  {FENCE_META[f].dialLabel}
                </button>
              )
            })}
          </div>
          <p className="text-xs text-fg-secondary">{FENCE_META[resolveFence(draft.policy.fence)].description}</p>
        </div>

        <div className="grid gap-4 sm:grid-cols-2">
          <div className="grid gap-1.5">
            <Label htmlFor="edit-env-auto-off">Auto-off duration</Label>
            <Input
              id="edit-env-auto-off"
              placeholder="e.g. 30m, 2h (empty = never)"
              className="font-mono"
              value={draft.policy.auto_off ?? ''}
              onChange={(e) => setPolicy({ auto_off: e.target.value.trim() || null })}
            />
          </div>
          <div className="flex items-center justify-between gap-3 rounded-lg border border-border-subtle px-3 py-2">
            <div>
              <div className="text-xs font-medium">Inherit to subagents</div>
              <div className="text-[11px] text-fg-tertiary">Child sessions inherit this environment automatically.</div>
            </div>
            <Switch
              checked={draft.policy.inherit_to_subagents}
              onCheckedChange={(checked) => setPolicy({ inherit_to_subagents: checked })}
            />
          </div>
        </div>
      </div>

      {/* Add primitive form */}
      <div className="flex flex-col gap-3 rounded-xl border border-border-subtle bg-layer-1/60 p-4">
        <div className="flex items-center justify-between gap-2">
          <div className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">Add primitive</div>
          <Select value={addingKind} onValueChange={(v) => setAddingKind(v as PrimitiveKind)}>
            <SelectTrigger className="h-8 w-40 text-xs">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {(['var', 'secret', 'file', 'path', 'host', 'mcp', 'login', 'socket', 'keychain'] as const).map((k) => (
                <SelectItem key={k} value={k}>
                  {PRIMITIVE_KIND_META[k].label}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>

        {addingKind === 'var' && (
          <div className="grid gap-2 sm:grid-cols-2">
            <Input placeholder="KEY" className="font-mono md:text-xs" value={varKey} onChange={(e) => setVarKey(e.target.value)} />
            <Input placeholder="value" className="font-mono md:text-xs" value={varValue} onChange={(e) => setVarValue(e.target.value)} />
          </div>
        )}

        {addingKind === 'secret' && (
          <div className="grid gap-2 sm:grid-cols-2">
            <Input placeholder="ENV_KEY" className="font-mono md:text-xs" value={secretKey} onChange={(e) => setSecretKey(e.target.value)} />
            <Input
              placeholder="{{secret:vault-name}}"
              className="font-mono md:text-xs"
              value={secretRef}
              onChange={(e) => setSecretRef(e.target.value)}
            />
          </div>
        )}

        {addingKind === 'file' && (
          <div className="flex flex-col gap-2">
            <div className="grid gap-2 sm:grid-cols-2">
              <Input placeholder="filename (e.g. kubeconfig)" className="font-mono md:text-xs" value={fileName} onChange={(e) => setFileName(e.target.value)} />
              <Input placeholder="env var (optional, e.g. KUBECONFIG)" className="font-mono md:text-xs" value={fileEnv} onChange={(e) => setFileEnv(e.target.value)} />
            </div>
            <Textarea
              placeholder="File content (may include {{secret:...}} placeholders)"
              className="min-h-20 font-mono md:text-xs"
              value={fileContent}
              onChange={(e) => setFileContent(e.target.value)}
            />
          </div>
        )}

        {addingKind === 'path' && (
          <div className="flex gap-2">
            <Input
              placeholder="~/work/acme-infra/**"
              className="flex-1 font-mono md:text-xs"
              value={pathGlob}
              onChange={(e) => setPathGlob(e.target.value)}
            />
            <Select value={pathAccess} onValueChange={(v) => setPathAccess(v as PathAccess)}>
              <SelectTrigger className="w-32 text-xs">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="read">read</SelectItem>
                <SelectItem value="readwrite">readwrite</SelectItem>
              </SelectContent>
            </Select>
          </div>
        )}

        {addingKind === 'host' && (
          <Input
            placeholder="*.amazonaws.com:443 or !sts.gov-east-1.amazonaws.com"
            className="font-mono md:text-xs"
            value={hostRule}
            onChange={(e) => setHostRule(e.target.value)}
          />
        )}

        {addingKind === 'mcp' && (
          <div className="flex flex-col gap-2">
            <Input placeholder="server name (e.g. kubernetes)" className="font-mono md:text-xs" value={mcpServer} onChange={(e) => setMcpServer(e.target.value)} />
            <Textarea
              placeholder="Optional KEY=VALUE env overrides (one per line)"
              className="min-h-16 font-mono md:text-xs"
              value={mcpEnvText}
              onChange={(e) => setMcpEnvText(e.target.value)}
            />
          </div>
        )}

        {addingKind === 'login' && (
          <div className="flex flex-col gap-2">
            <div className="grid gap-2 sm:grid-cols-2">
              <Input
                placeholder="login slug (e.g. corp-sso)"
                className="font-mono text-xs"
                value={loginName}
                onChange={(e) => setLoginName(e.target.value)}
              />
              <Input
                placeholder="check command (optional, e.g. aws sts get-caller-identity)"
                className="font-mono text-xs"
                value={loginCheck}
                onChange={(e) => setLoginCheck(e.target.value)}
              />
            </div>
            <Input
              placeholder="login command (e.g. aws sso login --sso-session corp)"
              className="font-mono text-xs"
              value={loginCommand}
              onChange={(e) => setLoginCommand(e.target.value)}
            />
            <div className="flex flex-wrap items-center gap-4 text-xs text-fg-secondary">
              <label className="inline-flex items-center gap-1.5">
                <Switch checked={loginInteractive} onCheckedChange={setLoginInteractive} />
                Interactive PTY (MFA / passphrase)
              </label>
              <label className="inline-flex items-center gap-1.5">
                <Switch checked={loginDeviceCode} onCheckedChange={setLoginDeviceCode} />
                Device-code mode
              </label>
            </div>
          </div>
        )}

        {addingKind === 'socket' && (
          <Input
            placeholder="$SSH_AUTH_SOCK or /var/run/docker.sock"
            className="font-mono text-xs"
            value={socketPath}
            onChange={(e) => setSocketPath(e.target.value)}
          />
        )}

        {addingKind === 'keychain' && (
          <p className="text-xs text-warning">
            Grants access to the OS keychain / secret-service inside guarded sandboxes (high risk; prefer vault secret refs).
          </p>
        )}

        <div className="flex justify-end">
          <Button size="sm" variant="outline" type="button" onClick={addPrimitive}>
            <Plus className="size-3.5" /> Add {PRIMITIVE_KIND_META[addingKind].singular}
          </Button>
        </div>
      </div>

      {/* Existing primitives list with delete buttons */}
      <div className="flex flex-col gap-2">
        <div className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">
          Primitives ({draft.primitives.length})
        </div>
        {draft.primitives.length === 0 ? (
          <p className="text-xs text-fg-tertiary">No primitives configured yet.</p>
        ) : (
          <ul className="divide-y divide-border-subtle overflow-hidden rounded-xl border border-border-subtle bg-layer-1/40">
            {draft.primitives.map((p, idx) => (
              <li key={`${p.kind}-${idx}`} className="flex items-center justify-between gap-3 px-3 py-2 text-xs">
                <div className="min-w-0 flex-1 font-mono">
                  <span className="mr-2 rounded bg-layer-2 px-1.5 py-0.5 font-sans text-[10px] font-semibold text-fg-secondary uppercase">
                    {p.kind}
                  </span>
                  <span className="break-all text-foreground">{describePrimitiveOneLine(p)}</span>
                </div>
                <Button
                  size="icon"
                  variant="ghost"
                  className="size-7 shrink-0 text-fg-tertiary hover:text-danger"
                  aria-label={`Remove ${p.kind} primitive`}
                  onClick={() => removePrimitive(idx)}
                >
                  <Trash2 className="size-3.5" />
                </Button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  )
}

function describePrimitiveOneLine(p: Primitive): string {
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
      return p.env && Object.keys(p.env).length > 0 ? `${p.server} (${Object.keys(p.env).join(', ')})` : p.server
    case 'login':
      return `${p.name}: ${p.command}`
    case 'socket':
      return p.path
    case 'keychain':
      return 'OS Keychain (high risk)'
  }
}
