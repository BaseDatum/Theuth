import { open as pickPathDialog } from '@tauri-apps/plugin-dialog'
import { FileUp, FolderOpen, Pencil, Plus, Trash2, X } from 'lucide-react'
import { useMemo, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { notify } from '@/lib/notify'
import { isTauri } from '@/lib/tauri'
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
import {
  InventoryScanHint,
  SearchablePicker,
  SecretInsertButton,
  buildFileEnvOptions,
  buildHostOptions,
  buildKeychainOptions,
  buildLoginTemplates,
  buildPathOptions,
  buildSocketOptions,
  buildVarKeyOptions,
  buildVarValueOptions,
  isPathRecursive,
  secretNameToEnvKey,
  suggestEnvForFilename,
  togglePathRecursive,
  useMcpPickerOptions,
  usePrimitiveInventory,
  useProjectPathSuggestions,
  useSecretPickerOptions,
  type LoginTemplateOption,
  type SecretPickerOption,
} from './PrimitivePickers'
import type { Environment, Fence, LoginGrant, PathAccess, PolicyRules, Primitive } from './types'

const MAX_IMPORT_FILE_BYTES = 1024 * 1024 // 1 MiB guard for inline config files

interface McpEnvRow {
  id: string
  key: string
  value: string
}

let nextEnvRowSeq = 1
function makeEnvRow(key = '', value = ''): McpEnvRow {
  return { id: `mcp-env-${nextEnvRowSeq++}`, key, value }
}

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
  const [editingIndex, setEditingIndex] = useState<number | null>(null)

  // var
  const [varKey, setVarKey] = useState('')
  const [varValue, setVarValue] = useState('')
  // secret
  const [secretKey, setSecretKey] = useState('')
  const [secretRef, setSecretRef] = useState('')
  // file
  const [fileName, setFileName] = useState('')
  const [fileEnv, setFileEnv] = useState('')
  const [fileContent, setFileContent] = useState('')
  const [fileMode, setFileMode] = useState<number | null>(null)
  const fileInputRef = useRef<HTMLInputElement>(null)
  const fileTextareaRef = useRef<HTMLTextAreaElement>(null)
  // path
  const [pathGlob, setPathGlob] = useState('')
  const [pathAccess, setPathAccess] = useState<PathAccess>('read')
  // host
  const [hostRule, setHostRule] = useState('')
  // mcp
  const [mcpServer, setMcpServer] = useState('')
  const [mcpEnvRows, setMcpEnvRows] = useState<McpEnvRow[]>([])
  // login
  const [loginTemplateId, setLoginTemplateId] = useState('')
  const [loginName, setLoginName] = useState('')
  const [loginCommand, setLoginCommand] = useState('')
  const [loginCheck, setLoginCheck] = useState('')
  const [loginDeviceCode, setLoginDeviceCode] = useState(false)
  const [loginInteractive, setLoginInteractive] = useState(true)
  const [loginGrants, setLoginGrants] = useState<LoginGrant[]>([])
  // socket
  const [socketPath, setSocketPath] = useState('')
  // keychain (informational selection only; wire primitive stays `{ kind: 'keychain' }`)
  const [keychainLabel, setKeychainLabel] = useState('')

  // Scoped RPC data (follows enclosing MachineScope / useConnection)
  const { items: inventoryItems, isScanned } = usePrimitiveInventory()
  const needsSecrets = addingKind === 'secret' || addingKind === 'file' || addingKind === 'mcp'
  const { options: secretOptions } = useSecretPickerOptions(needsSecrets)
  const { options: mcpOptions } = useMcpPickerOptions(inventoryItems, addingKind === 'mcp')
  const projects = useProjectPathSuggestions(addingKind === 'path')

  const varKeyOptions = useMemo(() => buildVarKeyOptions(inventoryItems), [inventoryItems])
  const varValueOptions = useMemo(() => buildVarValueOptions(varKey, inventoryItems), [varKey, inventoryItems])
  const fileEnvOptions = useMemo(() => buildFileEnvOptions(inventoryItems), [inventoryItems])
  const pathOptions = useMemo(() => buildPathOptions(inventoryItems, projects), [inventoryItems, projects])
  const hostOptions = useMemo(
    () => buildHostOptions(inventoryItems, draft.primitives),
    [inventoryItems, draft.primitives],
  )
  const loginTemplates = useMemo(() => buildLoginTemplates(inventoryItems), [inventoryItems])
  const socketOptions = useMemo(() => buildSocketOptions(inventoryItems), [inventoryItems])
  const keychainOptions = useMemo(() => buildKeychainOptions(inventoryItems), [inventoryItems])

  const hostIsDeny = hostRule.startsWith('!')
  const hostBare = hostIsDeny ? hostRule.slice(1) : hostRule

  const setPolicy = (patch: Partial<Environment['policy']>) =>
    onChange({
      ...draft,
      policy: {
        ...draft.policy,
        ...patch,
        guard: derivedGuardForEnv(draft.name),
      },
    })

  const clearForm = () => {
    setEditingIndex(null)
    setVarKey('')
    setVarValue('')
    setSecretKey('')
    setSecretRef('')
    setFileName('')
    setFileEnv('')
    setFileContent('')
    setFileMode(null)
    setPathGlob('')
    setPathAccess('read')
    setHostRule('')
    setMcpServer('')
    setMcpEnvRows([])
    setLoginTemplateId('')
    setLoginName('')
    setLoginCommand('')
    setLoginCheck('')
    setLoginDeviceCode(false)
    setLoginInteractive(true)
    setLoginGrants([])
    setSocketPath('')
    setKeychainLabel('')
  }

  const startEditingPrimitive = (index: number) => {
    const p = draft.primitives[index]
    if (!p) return
    clearForm()
    setEditingIndex(index)
    setAddingKind(p.kind)
    switch (p.kind) {
      case 'var':
        setVarKey(p.key)
        setVarValue(p.value)
        break
      case 'secret':
        setSecretKey(p.key)
        setSecretRef(p.ref)
        break
      case 'file':
        setFileName(p.filename)
        setFileEnv(p.env ?? '')
        setFileContent(p.content)
        setFileMode(p.mode ?? null)
        break
      case 'path':
        setPathGlob(p.glob)
        setPathAccess(p.access)
        break
      case 'host':
        setHostRule(p.rule)
        break
      case 'mcp':
        setMcpServer(p.server)
        setMcpEnvRows(Object.entries(p.env ?? {}).map(([k, v]) => makeEnvRow(k, v)))
        break
      case 'login': {
        const matchedTpl = loginTemplates.find(
          (t) => t.slug === p.name || t.command === p.command,
        )
        setLoginTemplateId(matchedTpl?.value ?? '')
        setLoginName(p.name)
        setLoginCommand(p.command)
        setLoginCheck(p.check ?? '')
        setLoginDeviceCode(Boolean(p.device_code))
        setLoginInteractive(p.interactive !== false)
        setLoginGrants(p.grants ? [...p.grants] : [])
        break
      }
      case 'socket':
        setSocketPath(p.path)
        break
      case 'keychain':
        break
    }
  }

  const removePrimitive = (index: number) => {
    if (editingIndex === index) {
      clearForm()
    } else if (editingIndex !== null && index < editingIndex) {
      setEditingIndex(editingIndex - 1)
    }
    onChange({ ...draft, primitives: draft.primitives.filter((_, i) => i !== index) })
  }

  const handleChooseFile = async (file: File) => {
    if (file.size > MAX_IMPORT_FILE_BYTES) {
      notify.error(`File "${file.name}" is larger than 1 MB — inline environment files should be small text configs.`)
      return
    }
    try {
      const text = await file.text()
      const base = file.name.replace(/^.*[\\/]/, '')
      setFileName(base)
      setFileContent(text)
      if (!fileEnv.trim()) {
        const guessed = suggestEnvForFilename(base)
        if (guessed) setFileEnv(guessed)
      }
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    }
  }

  const insertSecretIntoFileContent = (ref: string) => {
    const el = fileTextareaRef.current
    if (el && typeof el.selectionStart === 'number' && typeof el.selectionEnd === 'number') {
      const start = el.selectionStart
      const end = el.selectionEnd
      const next = fileContent.slice(0, start) + ref + fileContent.slice(end)
      setFileContent(next)
      requestAnimationFrame(() => {
        el.focus()
        const pos = start + ref.length
        el.setSelectionRange(pos, pos)
      })
      return
    }
    setFileContent((prev) => (prev ? `${prev}${ref}` : ref))
  }

  const handlePickNativePath = async (directory: boolean) => {
    try {
      const picked = await pickPathDialog({ directory, multiple: false })
      if (typeof picked === 'string' && picked.trim()) {
        setPathGlob(togglePathRecursive(picked.trim(), directory))
      }
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    }
  }

  const handleSelectSecret = (val: string, opt?: SecretPickerOption) => {
    setSecretRef(val)
    if (!secretKey.trim()) {
      const derived = secretNameToEnvKey(opt?.rawName ?? val)
      if (derived) setSecretKey(derived)
    }
  }

  const handleSelectLoginTemplate = (tpl: LoginTemplateOption) => {
    setLoginTemplateId(tpl.value)
    setLoginName(tpl.slug)
    setLoginCommand(tpl.command)
    setLoginCheck(tpl.check)
    setLoginInteractive(tpl.interactive)
    setLoginDeviceCode(tpl.device_code)
  }

  const commitPrimitive = () => {
    let next: Primitive | null = null
    switch (addingKind) {
      case 'var':
        if (varKey.trim()) {
          next = { kind: 'var', key: varKey.trim(), value: varValue }
        }
        break
      case 'secret':
        if (secretKey.trim() && secretRef.trim()) {
          next = { kind: 'secret', key: secretKey.trim(), ref: secretRef.trim() }
        }
        break
      case 'file':
        if (fileName.trim()) {
          next = {
            kind: 'file',
            filename: fileName.trim(),
            content: fileContent,
            ...(fileEnv.trim() ? { env: fileEnv.trim() } : {}),
            ...(fileMode !== null ? { mode: fileMode } : {}),
          }
        }
        break
      case 'path':
        if (pathGlob.trim()) {
          next = { kind: 'path', glob: pathGlob.trim(), access: pathAccess }
        }
        break
      case 'host':
        if (hostRule.trim() && hostRule.trim() !== '!') {
          next = { kind: 'host', rule: hostRule.trim() }
        }
        break
      case 'mcp':
        if (mcpServer.trim()) {
          const env: Record<string, string> = {}
          for (const row of mcpEnvRows) {
            const k = row.key.trim()
            if (k) env[k] = row.value
          }
          next = {
            kind: 'mcp',
            server: mcpServer.trim(),
            ...(Object.keys(env).length > 0 ? { env } : {}),
          }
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
            grants: loginGrants,
          }
        }
        break
      case 'socket':
        if (socketPath.trim()) {
          next = { kind: 'socket', path: socketPath.trim() }
        }
        break
      case 'keychain':
        next = { kind: 'keychain' }
        break
    }
    if (!next) return

    if (editingIndex !== null && editingIndex >= 0 && editingIndex < draft.primitives.length) {
      const updated = draft.primitives.map((existing, i) => (i === editingIndex ? next : existing))
      onChange({ ...draft, primitives: updated })
    } else {
      onChange({ ...draft, primitives: [...draft.primitives, next] })
    }
    clearForm()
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
        <div className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">Guard rails &amp; network</div>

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
          <Label>Network</Label>
          <div className="inline-flex w-fit flex-wrap overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
            {FENCE_ORDER.map((f: Fence) => {
              const currentFence = resolveFence(draft.policy.fence)
              const active = currentFence === f
              const disallowed = fenceRank(f) < fenceRank(minFence)
              return (
                <button
                  key={f}
                  type="button"
                  disabled={disallowed}
                  title={disallowed ? `Parent requires at least ${FENCE_META[minFence].dialLabel}` : FENCE_META[f].description}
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

      {/* Add / Edit primitive form */}
      <div className="flex flex-col gap-3 rounded-xl border border-border-subtle bg-layer-1/60 p-4">
        <div className="flex items-center justify-between gap-2">
          <div className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">
            {editingIndex !== null ? `Edit ${PRIMITIVE_KIND_META[addingKind].singular}` : 'Add primitive'}
          </div>
          <Select
            value={addingKind}
            disabled={editingIndex !== null}
            onValueChange={(v) => setAddingKind(v as PrimitiveKind)}
          >
            <SelectTrigger className="h-8 w-40 text-xs" aria-label="Primitive kind">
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
          <div className="flex flex-col gap-2">
            <div className="grid gap-2 sm:grid-cols-2">
              <SearchablePicker
                value={varKey}
                onChange={setVarKey}
                options={varKeyOptions}
                placeholder="Choose variable name…"
                searchPlaceholder="Search variables…"
                customPlaceholder="ENV_KEY"
                ariaLabel="Variable name"
                testId="var-key-picker"
              />
              {varValueOptions.length > 0 ? (
                <SearchablePicker
                  value={varValue}
                  onChange={setVarValue}
                  options={varValueOptions}
                  placeholder={`Choose ${varKey} value…`}
                  searchPlaceholder="Search known values…"
                  customPlaceholder="value"
                  ariaLabel="Variable value"
                  testId="var-value-picker"
                />
              ) : (
                <Input
                  placeholder="value"
                  aria-label="Variable value"
                  className="h-9 font-mono md:text-xs"
                  value={varValue}
                  onChange={(e) => setVarValue(e.target.value)}
                />
              )}
            </div>
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        {addingKind === 'secret' && (
          <div className="grid gap-2 sm:grid-cols-2">
            <SearchablePicker
              value={secretRef}
              onChange={(val) => handleSelectSecret(val)}
              onSelectOption={(opt) => handleSelectSecret(opt.value, opt)}
              options={secretOptions}
              placeholder="Choose secret from vault…"
              searchPlaceholder="Search vault & external secrets…"
              emptyText="No secrets found. Type a {{secret:...}} reference instead."
              customPlaceholder="{{secret:vault-name}}"
              ariaLabel="Secret reference"
              testId="secret-ref-picker"
            />
            <Input
              placeholder="ENV_KEY (auto-filled from secret)"
              aria-label="Secret environment variable name"
              className="h-9 font-mono md:text-xs"
              value={secretKey}
              onChange={(e) => setSecretKey(e.target.value)}
            />
          </div>
        )}

        {addingKind === 'file' && (
          <div className="flex flex-col gap-2.5">
            <input
              ref={fileInputRef}
              type="file"
              aria-label="Choose config file"
              className="hidden"
              onChange={(e) => {
                const f = e.target.files?.[0]
                e.target.value = ''
                if (f) void handleChooseFile(f)
              }}
            />
            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                onClick={() => fileInputRef.current?.click()}
              >
                <FileUp className="size-3.5" />
                Choose file…
              </Button>
              <SecretInsertButton
                options={secretOptions}
                onInsert={insertSecretIntoFileContent}
              />
            </div>
            <div className="grid gap-2 sm:grid-cols-2">
              <Input
                placeholder="filename (e.g. kubeconfig)"
                aria-label="Filename"
                className="h-9 font-mono md:text-xs"
                value={fileName}
                onChange={(e) => setFileName(e.target.value)}
              />
              <SearchablePicker
                value={fileEnv}
                onChange={setFileEnv}
                options={fileEnvOptions}
                placeholder="Env var (optional, e.g. KUBECONFIG)"
                searchPlaceholder="Search config env vars…"
                customPlaceholder="ENV_VAR"
                allowClear
                clearLabel="No env var"
                ariaLabel="File environment variable"
                testId="file-env-picker"
              />
            </div>
            <Textarea
              ref={fileTextareaRef}
              aria-label="File content"
              placeholder="File content (choose a file above, or paste text with {{secret:...}} placeholders)"
              className="min-h-24 font-mono md:text-xs"
              value={fileContent}
              onChange={(e) => setFileContent(e.target.value)}
            />
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        {addingKind === 'path' && (
          <div className="flex flex-col gap-2.5">
            {isTauri() && (
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => void handlePickNativePath(true)}
                >
                  <FolderOpen className="size-3.5" />
                  Choose folder…
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => void handlePickNativePath(false)}
                >
                  <FileUp className="size-3.5" />
                  Choose file…
                </Button>
              </div>
            )}
            <div className="flex flex-col gap-2 sm:flex-row sm:items-start">
              <SearchablePicker
                className="flex-1"
                value={pathGlob}
                onChange={setPathGlob}
                options={pathOptions}
                placeholder="Choose a project or folder…"
                searchPlaceholder="Search project roots & machine paths…"
                emptyText="No suggested folders yet."
                customPlaceholder="~/work/acme-infra/**"
                ariaLabel="Path glob"
                testId="path-glob-picker"
              />
              <Select value={pathAccess} onValueChange={(v) => setPathAccess(v as PathAccess)}>
                <SelectTrigger className="h-9 w-full text-xs sm:w-32" aria-label="Path access">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="read">read</SelectItem>
                  <SelectItem value="readwrite">readwrite</SelectItem>
                </SelectContent>
              </Select>
            </div>
            <label className="inline-flex w-fit items-center gap-2 text-xs text-fg-secondary">
              <Switch
                aria-label="Include everything inside"
                checked={isPathRecursive(pathGlob)}
                disabled={!pathGlob.trim()}
                onCheckedChange={(checked) => setPathGlob((prev) => togglePathRecursive(prev, checked))}
              />
              Include everything inside <span className="font-mono text-[11px] text-fg-tertiary">(/**)</span>
            </label>
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        {addingKind === 'host' && (
          <div className="flex flex-col gap-2">
            <div className="flex flex-col gap-2 sm:flex-row sm:items-start">
              <div className="inline-flex h-9 w-fit shrink-0 overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
                <button
                  type="button"
                  onClick={() => setHostRule(hostBare)}
                  className={cn(
                    'border-r border-border-subtle px-2.5 text-xs font-medium transition-colors',
                    !hostIsDeny
                      ? 'bg-foreground text-background'
                      : 'text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                  )}
                >
                  Allow
                </button>
                <button
                  type="button"
                  onClick={() => setHostRule(hostBare ? `!${hostBare}` : '!')}
                  className={cn(
                    'px-2.5 text-xs font-medium transition-colors',
                    hostIsDeny
                      ? 'bg-danger text-white'
                      : 'text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                  )}
                >
                  Deny (!)
                </button>
              </div>
              <SearchablePicker
                className="flex-1"
                value={hostBare}
                onChange={(next) => {
                  const trimmed = next.trim()
                  if (trimmed.startsWith('!')) {
                    setHostRule(trimmed)
                  } else {
                    setHostRule(hostIsDeny ? (trimmed ? `!${trimmed}` : '!') : trimmed)
                  }
                }}
                options={hostOptions}
                placeholder="Choose a host or endpoint…"
                searchPlaceholder="Search cloud, kube, registry hosts…"
                customPlaceholder="*.amazonaws.com:443 or !sts.gov-east-1.amazonaws.com"
                customHint="Allow or prefix with ! to deny (deny beats allow); supports wildcards, :port, or CIDR."
                ariaLabel="Host rule"
                testId="host-rule-picker"
              />
            </div>
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        {addingKind === 'mcp' && (
          <div className="flex flex-col gap-2.5">
            <SearchablePicker
              value={mcpServer}
              onChange={setMcpServer}
              options={mcpOptions}
              placeholder="Choose an installed MCP server…"
              searchPlaceholder="Search installed MCP servers…"
              emptyText="No MCP servers found. Type a server name instead."
              customPlaceholder="server name (e.g. kubernetes)"
              ariaLabel="MCP server"
              testId="mcp-server-picker"
            />
            <div className="flex flex-col gap-1.5">
              <div className="flex items-center justify-between gap-2">
                <Label className="text-[11px] font-medium text-fg-secondary">
                  Environment overrides (optional)
                </Label>
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  className="h-7 gap-1 px-2 text-xs"
                  onClick={() => setMcpEnvRows((rows) => [...rows, makeEnvRow()])}
                >
                  <Plus className="size-3" />
                  Add env row
                </Button>
              </div>
              {mcpEnvRows.length > 0 && (
                <div className="flex flex-col gap-1.5">
                  {mcpEnvRows.map((row) => (
                    <div key={row.id} className="flex items-center gap-1.5">
                      <Input
                        placeholder="ENV_KEY"
                        aria-label="MCP override key"
                        className="h-8 w-40 shrink-0 font-mono text-xs"
                        value={row.key}
                        onChange={(e) =>
                          setMcpEnvRows((rows) =>
                            rows.map((r) => (r.id === row.id ? { ...r, key: e.target.value } : r)),
                          )
                        }
                      />
                      <Input
                        placeholder="value or {{secret:...}}"
                        aria-label="MCP override value"
                        className="h-8 flex-1 font-mono text-xs"
                        value={row.value}
                        onChange={(e) =>
                          setMcpEnvRows((rows) =>
                            rows.map((r) => (r.id === row.id ? { ...r, value: e.target.value } : r)),
                          )
                        }
                      />
                      <SecretInsertButton
                        options={secretOptions}
                        label="Secret"
                        size="xs"
                        onInsert={(ref) =>
                          setMcpEnvRows((rows) =>
                            rows.map((r) => (r.id === row.id ? { ...r, value: ref } : r)),
                          )
                        }
                      />
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        aria-label="Remove env override"
                        className="size-8 shrink-0 text-fg-tertiary hover:text-danger"
                        onClick={() => setMcpEnvRows((rows) => rows.filter((r) => r.id !== row.id))}
                      >
                        <Trash2 className="size-3.5" />
                      </Button>
                    </div>
                  ))}
                </div>
              )}
            </div>
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        {addingKind === 'login' && (
          <div className="flex flex-col gap-2.5">
            <SearchablePicker
              value={loginTemplateId}
              onChange={setLoginTemplateId}
              onSelectOption={handleSelectLoginTemplate}
              options={loginTemplates}
              placeholder="Choose a CLI sign-in template…"
              searchPlaceholder="Search AWS SSO, gcloud, az, kubectl, gh, docker, vault…"
              allowCustom={false}
              mono={false}
              ariaLabel="Sign-in template"
              testId="login-template-picker"
            />
            <div className="grid gap-2 sm:grid-cols-2">
              <Input
                placeholder="login slug (e.g. corp-sso)"
                aria-label="Login slug"
                className="font-mono text-xs"
                value={loginName}
                onChange={(e) => setLoginName(e.target.value)}
              />
              <Input
                placeholder="check command (optional, e.g. aws sts get-caller-identity)"
                aria-label="Login check command"
                className="font-mono text-xs"
                value={loginCheck}
                onChange={(e) => setLoginCheck(e.target.value)}
              />
            </div>
            <Input
              placeholder="login command (e.g. aws sso login --sso-session corp)"
              aria-label="Login command"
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
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        {addingKind === 'socket' && (
          <div className="flex flex-col gap-2">
            <SearchablePicker
              value={socketPath}
              onChange={setSocketPath}
              options={socketOptions}
              placeholder="Choose a socket…"
              searchPlaceholder="Search detected & common sockets…"
              customPlaceholder="$SSH_AUTH_SOCK or /var/run/docker.sock"
              ariaLabel="Socket path"
              testId="socket-path-picker"
            />
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        {addingKind === 'keychain' && (
          <div className="flex flex-col gap-2">
            {keychainOptions.length > 0 ? (
              <SearchablePicker
                value={keychainLabel}
                onChange={setKeychainLabel}
                options={keychainOptions}
                placeholder="Inspect discovered keychain items…"
                searchPlaceholder="Filter keychain metadata…"
                customPlaceholder="Keychain service or label"
                ariaLabel="Keychain item"
                testId="keychain-item-picker"
              />
            ) : (
              <div className="grid gap-1.5">
                <Label htmlFor="keychain-reference-input" className="text-xs text-fg-secondary">
                  OS keychain service / label (optional reference — contents are never read)
                </Label>
                <Input
                  id="keychain-reference-input"
                  placeholder="e.g. macOS Login Keychain / secret-service"
                  className="h-9 font-mono md:text-xs"
                  value={keychainLabel}
                  onChange={(e) => setKeychainLabel(e.target.value)}
                />
              </div>
            )}
            <p className="text-xs text-warning">
              Grants access to the OS keychain / secret-service inside guarded sandboxes (high risk; prefer vault secret refs). Keychain contents are never read here.
            </p>
            <InventoryScanHint isScanned={isScanned} />
          </div>
        )}

        <div className="flex justify-end gap-2">
          {editingIndex !== null && (
            <Button size="sm" variant="ghost" type="button" onClick={clearForm}>
              <X className="size-3.5" /> Cancel
            </Button>
          )}
          <Button size="sm" variant="outline" type="button" onClick={commitPrimitive}>
            <Plus className="size-3.5" />{' '}
            {editingIndex !== null
              ? `Update ${PRIMITIVE_KIND_META[addingKind].singular}`
              : `Add ${PRIMITIVE_KIND_META[addingKind].singular}`}
          </Button>
        </div>
      </div>

      {/* Existing primitives list with edit & delete buttons */}
      <div className="flex flex-col gap-2">
        <div className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">
          Primitives ({draft.primitives.length})
        </div>
        {draft.primitives.length === 0 ? (
          <p className="text-xs text-fg-tertiary">No primitives configured yet.</p>
        ) : (
          <ul className="divide-y divide-border-subtle overflow-hidden rounded-xl border border-border-subtle bg-layer-1/40">
            {draft.primitives.map((p, idx) => (
              <li
                key={`${p.kind}-${idx}`}
                className={cn(
                  'flex items-center justify-between gap-2 px-3 py-2 text-xs',
                  editingIndex === idx && 'bg-layer-2/70',
                )}
              >
                <div className="min-w-0 flex-1 font-mono">
                  <span className="mr-2 rounded bg-layer-2 px-1.5 py-0.5 font-sans text-[10px] font-semibold text-fg-secondary uppercase">
                    {p.kind}
                  </span>
                  <span className="break-all text-foreground">{describePrimitiveOneLine(p)}</span>
                </div>
                <div className="flex shrink-0 items-center gap-0.5">
                  <Button
                    size="icon"
                    variant="ghost"
                    className="size-7 text-fg-tertiary hover:text-foreground"
                    aria-label={`Edit ${p.kind} primitive`}
                    onClick={() => startEditingPrimitive(idx)}
                  >
                    <Pencil className="size-3.5" />
                  </Button>
                  <Button
                    size="icon"
                    variant="ghost"
                    className="size-7 text-fg-tertiary hover:text-danger"
                    aria-label={`Remove ${p.kind} primitive`}
                    onClick={() => removePrimitive(idx)}
                  >
                    <Trash2 className="size-3.5" />
                  </Button>
                </div>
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
