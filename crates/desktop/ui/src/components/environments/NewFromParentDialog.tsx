import { Layers } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { notify } from '@/lib/notify'
import { cn } from '@/lib/utils'
import {
  useEnvironment,
  useEnvironmentsList,
  useMachineInventory,
  useOptionalEnvironmentsApi,
} from './api'
import { EnvColorDot } from './Badges'
import {
  ENV_COLORS,
  FENCE_META,
  FENCE_ORDER,
  MACHINE_ENV_NAME,
  POLICY_RULES_LABEL,
  POLICY_RULES_ORDER,
  derivedGuardForEnv,
  emptyEnvironment,
  fenceRank,
  groupInventoryItems,
  groupPrimitives,
  inventoryItemsToPrimitives,
  isReservedEnvName,
  isValidEnvName,
  normalizeEnvForSave,
  parentDisplayName,
  resolveFence,
  rulesRank,
} from './helpers'
import type { EnvColor, Fence, PolicyRules, Primitive } from './types'

/**
 * 232 §20.1 & §20.2: "New environment from <parent>" creation flow.
 * Pick parent (Machine or an existing non-archived env), inspect the parent's inventory grouped by kind
 * (all ticked by default — untick to remove), configure rules and Fence dial, and save as draft via `put_environment`.
 */
export function NewFromParentDialog({
  open,
  onOpenChange,
  onCreated,
  initialParent = MACHINE_ENV_NAME,
  engine,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCreated: (name: string) => void
  initialParent?: string
  engine?: string | null
}) {
  const api = useOptionalEnvironmentsApi(engine)
  const list = useEnvironmentsList(open, engine)

  const [parent, setParent] = useState(initialParent)
  const [name, setName] = useState('')
  const [title, setTitle] = useState('')
  const [color, setColor] = useState<EnvColor>('neutral')
  const [rules, setRules] = useState<PolicyRules>('normal')
  const [fence, setFence] = useState<Fence>('open')
  const [autoOff, setAutoOff] = useState('')
  /** Original indices unticked (removed) from the chosen parent's inventory/primitives. */
  const [removedIndices, setRemovedIndices] = useState<Set<number>>(() => new Set())

  useEffect(() => {
    if (open) {
      setParent(initialParent || MACHINE_ENV_NAME)
      setRemovedIndices(new Set())
    }
  }, [open, initialParent])

  const isMachineParent = parent === MACHINE_ENV_NAME
  const machineInventory = useMachineInventory(open && isMachineParent, engine)
  const parentEnvQuery = useEnvironment(parent, open && !isMachineParent, engine)

  const parentCandidates = useMemo(
    () => (list.data ?? []).filter((e) => e.status !== 'archived' && !e.archived && e.name !== MACHINE_ENV_NAME),
    [list.data],
  )

  const minFence: Fence = isMachineParent ? 'open' : resolveFence(parentEnvQuery.data?.policy.fence)
  const minRules: PolicyRules = isMachineParent ? 'normal' : (parentEnvQuery.data?.policy.rules ?? 'normal')

  // Enforce narrowing invariant (§20.1): child policy can never be looser than parent.
  useEffect(() => {
    if (fenceRank(fence) < fenceRank(minFence)) setFence(minFence)
    if (rulesRank(rules) < rulesRank(minRules)) setRules(minRules)
  }, [fence, rules, minFence, minRules])

  const machineGroups = useMemo(
    () => (isMachineParent ? groupInventoryItems(machineInventory.data?.items ?? []) : []),
    [isMachineParent, machineInventory.data?.items],
  )

  const envGroups = useMemo(
    () => (!isMachineParent ? groupPrimitives(parentEnvQuery.data?.primitives ?? []) : []),
    [isMachineParent, parentEnvQuery.data?.primitives],
  )

  const totalParentItems = isMachineParent
    ? (machineInventory.data?.items.length ?? 0)
    : (parentEnvQuery.data?.primitives.length ?? 0)

  const keptCount = Math.max(0, totalParentItems - removedIndices.size)

  const toggleIndex = (idx: number) => {
    setRemovedIndices((prev) => {
      const next = new Set(prev)
      if (next.has(idx)) next.delete(idx)
      else next.add(idx)
      return next
    })
  }

  const toggleGroup = (indices: number[], allCurrentlyTicked: boolean) => {
    setRemovedIndices((prev) => {
      const next = new Set(prev)
      for (const idx of indices) {
        if (allCurrentlyTicked) next.add(idx)
        else next.delete(idx)
      }
      return next
    })
  }

  const changeParent = (nextParent: string) => {
    setParent(nextParent)
    setRemovedIndices(new Set())
  }

  const create = useAction(
    async () => {
      const cleanName = name.trim().toLowerCase()
      let primitives: Primitive[] = []
      if (isMachineParent) {
        const keptItems = (machineInventory.data?.items ?? []).filter((_, idx) => !removedIndices.has(idx))
        primitives = inventoryItemsToPrimitives(keptItems)
      } else {
        primitives = (parentEnvQuery.data?.primitives ?? []).filter((_, idx) => !removedIndices.has(idx))
      }

      const env = normalizeEnvForSave(
        emptyEnvironment(cleanName, title.trim() || cleanName, {
          parent,
          color,
          primitives,
          policy: {
            rules,
            fence,
            guard: derivedGuardForEnv(cleanName),
            auto_off: autoOff.trim() || null,
            inherit_to_subagents: false,
          },
        }),
      )
      if (!api) throw new Error('Connection is not open')
      return api.put_environment(env)
    },
    {
      onSuccess: (env) => {
        notify.success(`Created draft environment ${env.title}`)
        setName('')
        setTitle('')
        setColor('neutral')
        setRules('normal')
        setFence('open')
        setAutoOff('')
        setRemovedIndices(new Set())
        onCreated(env.name)
      },
    },
  )

  const trimmedName = name.trim().toLowerCase()
  const reserved = isReservedEnvName(trimmedName)
  const nameValid = trimmedName.length === 0 || (isValidEnvName(trimmedName) && !reserved)
  const canSubmit = isValidEnvName(trimmedName) && !reserved && !create.isPending
  const parentLabel = parentDisplayName(parent)
  const loadingInventory = isMachineParent ? machineInventory.isPending : parentEnvQuery.isPending

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="flex max-h-[85vh] flex-col sm:max-w-[540px]">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Layers className="size-4" /> New environment from {parentLabel}
          </DialogTitle>
          <DialogDescription>
            Start from {parentLabel} and untick anything this environment should not access. Saves as a draft until approved.
          </DialogDescription>
        </DialogHeader>

        <div className="flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto py-1 pr-1">
          {/* Parent selector */}
          <div className="grid gap-1.5">
            <Label>Parent environment</Label>
            <Select value={parent} onValueChange={changeParent}>
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={MACHINE_ENV_NAME}>Machine (everything on this computer)</SelectItem>
                {parentCandidates.map((e) => (
                  <SelectItem key={e.name} value={e.name}>
                    {e.title} ({e.name})
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>

          <div className="grid gap-3 sm:grid-cols-2">
            <div className="grid gap-1.5">
              <Label htmlFor="env-new-name">Name (slug)</Label>
              <Input
                id="env-new-name"
                placeholder="acme-prod"
                className="font-mono"
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
              {!nameValid && (
                <p className="text-xs text-danger">
                  {reserved
                    ? '“machine” is reserved for the root Machine environment.'
                    : 'Use 1–48 lowercase letters, digits, or hyphens (must start with a letter or digit).'}
                </p>
              )}
            </div>

            <div className="grid gap-1.5">
              <Label htmlFor="env-new-title">Display title</Label>
              <Input
                id="env-new-title"
                placeholder="Acme Production"
                value={title}
                onChange={(e) => setTitle(e.target.value)}
              />
            </div>
          </div>

          {/* Network fence dial (§20.2) */}
          <div className="grid gap-1.5">
            <Label>Network</Label>
            <div className="inline-flex w-fit flex-wrap overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
              {FENCE_ORDER.map((f) => {
                const active = fence === f
                const disallowed = fenceRank(f) < fenceRank(minFence)
                return (
                  <button
                    key={f}
                    type="button"
                    disabled={disallowed}
                    title={disallowed ? `Parent requires at least ${FENCE_META[minFence].dialLabel}` : FENCE_META[f].description}
                    onClick={() => !disallowed && setFence(f)}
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
            <p className="text-xs text-fg-secondary">{FENCE_META[fence].description}</p>
          </div>

          <div className="grid gap-3 sm:grid-cols-3">
            <div className="grid gap-1.5">
              <Label>Rules</Label>
              <Select value={rules} onValueChange={(v) => setRules(v as PolicyRules)}>
                <SelectTrigger>
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {POLICY_RULES_ORDER.map((r) => (
                    <SelectItem key={r} value={r} disabled={rulesRank(r) < rulesRank(minRules)}>
                      {POLICY_RULES_LABEL[r]}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>

            <div className="grid gap-1.5">
              <Label htmlFor="env-new-auto-off">Auto-off</Label>
              <Input
                id="env-new-auto-off"
                placeholder="30m, 2h…"
                className="font-mono"
                value={autoOff}
                onChange={(e) => setAutoOff(e.target.value)}
              />
            </div>

            <div className="grid gap-1.5">
              <Label>Color</Label>
              <div className="flex h-9 items-center gap-1.5">
                {ENV_COLORS.map((c) => (
                  <button
                    key={c}
                    type="button"
                    aria-label={`Color ${c}`}
                    onClick={() => setColor(c)}
                    className={cn(
                      'flex size-6 items-center justify-center rounded-full border transition-all',
                      color === c ? 'border-foreground ring-2 ring-ring/50' : 'border-border-subtle hover:border-border-strong',
                    )}
                  >
                    <EnvColorDot color={c} className="size-3" />
                  </button>
                ))}
              </div>
            </div>
          </div>

          {/* Parent inventory checklist — all ticked by default, untick to remove */}
          <div className="flex flex-col gap-2 rounded-xl border border-border-subtle bg-layer-1/50 p-3">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">
                From {parentLabel}
              </span>
              {totalParentItems > 0 && (
                <span className="text-[11px] text-fg-secondary">
                  keeping {keptCount} of {totalParentItems}
                  {removedIndices.size > 0 ? ` (${removedIndices.size} removed)` : ''}
                </span>
              )}
            </div>

            {loadingInventory && <p className="py-2 text-xs text-fg-tertiary">Loading {parentLabel} inventory…</p>}

            {!loadingInventory && totalParentItems === 0 && (
              <p className="py-1 text-xs text-fg-secondary">
                {isMachineParent
                  ? 'No Machine inventory has been scanned yet. You can still create this draft now and scan or add primitives later.'
                  : `${parentLabel} has no primitives yet. You can still create a child draft and narrow its policy.`}
              </p>
            )}

            {isMachineParent && machineGroups.length > 0 && (
              <div className="flex flex-col gap-3">
                {machineGroups.map((group) => {
                  const idxs = group.items.map((x) => x.index)
                  const allTicked = idxs.every((i) => !removedIndices.has(i))
                  return (
                    <div key={group.kind} className="flex flex-col gap-1">
                      <div className="flex items-center justify-between text-[11px] font-medium text-fg-secondary">
                        <span>
                          {group.label} ({group.items.length})
                        </span>
                        <button
                          type="button"
                          onClick={() => toggleGroup(idxs, allTicked)}
                          className="text-fg-accent hover:underline"
                        >
                          {allTicked ? 'Untick all' : 'Tick all'}
                        </button>
                      </div>
                      <ul className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
                        {group.items.map(({ index, item }) => {
                          const ticked = !removedIndices.has(index)
                          return (
                            <li key={`${group.kind}-${index}`}>
                              <label className="flex cursor-pointer items-start gap-2.5 px-2.5 py-2 text-xs hover:bg-layer-2/50">
                                <input
                                  type="checkbox"
                                  checked={ticked}
                                  onChange={() => toggleIndex(index)}
                                  className="mt-0.5 size-3.5 accent-foreground"
                                />
                                <div className={cn('min-w-0 flex-1', !ticked && 'text-fg-tertiary line-through')}>
                                  <div className="flex flex-wrap items-center gap-1.5">
                                    <span className="font-mono font-medium">{item.name}</span>
                                    {item.detail && <span className="text-[11px] text-fg-secondary">{item.detail}</span>}
                                  </div>
                                  {item.paths.length > 0 && (
                                    <div className="mt-0.5 truncate font-mono text-[10px] text-fg-tertiary">
                                      {item.paths.join(', ')}
                                    </div>
                                  )}
                                </div>
                              </label>
                            </li>
                          )
                        })}
                      </ul>
                    </div>
                  )
                })}
              </div>
            )}

            {!isMachineParent && envGroups.length > 0 && (
              <div className="flex flex-col gap-3">
                {envGroups.map((group) => {
                  const idxs = group.items.map((x) => x.index)
                  const allTicked = idxs.every((i) => !removedIndices.has(i))
                  return (
                    <div key={group.kind} className="flex flex-col gap-1">
                      <div className="flex items-center justify-between text-[11px] font-medium text-fg-secondary">
                        <span>
                          {group.label} ({group.items.length})
                        </span>
                        <button
                          type="button"
                          onClick={() => toggleGroup(idxs, allTicked)}
                          className="text-fg-accent hover:underline"
                        >
                          {allTicked ? 'Untick all' : 'Tick all'}
                        </button>
                      </div>
                      <ul className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1">
                        {group.items.map(({ index, primitive }) => {
                          const ticked = !removedIndices.has(index)
                          return (
                            <li key={`${group.kind}-${index}`}>
                              <label className="flex cursor-pointer items-center gap-2.5 px-2.5 py-2 text-xs hover:bg-layer-2/50">
                                <input
                                  type="checkbox"
                                  checked={ticked}
                                  onChange={() => toggleIndex(index)}
                                  className="size-3.5 accent-foreground"
                                />
                                <span
                                  className={cn(
                                    'min-w-0 flex-1 truncate font-mono',
                                    !ticked && 'text-fg-tertiary line-through',
                                  )}
                                >
                                  {describePrimitiveSummary(primitive)}
                                </span>
                              </label>
                            </li>
                          )
                        })}
                      </ul>
                    </div>
                  )
                })}
              </div>
            )}
          </div>
        </div>

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)} disabled={create.isPending}>
            Cancel
          </Button>
          <Button disabled={!canSubmit} onClick={() => create.mutate()}>
            {create.isPending ? 'Creating…' : 'Create draft'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function describePrimitiveSummary(p: Primitive): string {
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
      return p.server
    case 'login':
      return `${p.name}: ${p.command}`
    case 'socket':
      return p.path
    case 'keychain':
      return 'OS Keychain (high risk)'
  }
}
