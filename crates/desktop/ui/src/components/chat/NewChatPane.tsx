import { Capability, Unavailable, useSupported, useQuerySupport } from '@/rpc/capabilities'
import { privateRequirements, endlessRequirements, logRequirements } from './requirements'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { type UseNavigateResult, useNavigate, useRouter } from '@tanstack/react-router'
import { Box, Check, ChevronDown, ChevronRight, Cpu, Folder, HatGlasses, Layers, Loader2, Plus, Pyramid } from 'lucide-react'
import { createContext, type ReactNode, useContext, useEffect, useId, useMemo, useRef, useState } from 'react'
import { Composer, type DraftCreate } from '@/components/chat/Composer'
import { ModeInfo } from '@/components/chat/ModeInfo'
import { ModePicker } from '@/components/chat/ModePicker'
import { Header } from '@/components/chat/Header'
import { formatTokens, profileDisplayName } from '@/components/profiles/format'
import { isMeasureResult, useProfileMeasureSupported, useProfiles, useProfilesSupported } from '@/components/profiles/queries'
import { buildStackMeasurePlan, type StackProfile } from '@/components/profiles/stack'
import { EclipseMark } from '@/components/Mark'
import { LinkBanner } from '@/components/link/LinkFailure'
import { useArchivedProjectNames, useProjects } from '@/components/chat/ProjectPicker'
import { projectsKey } from '@/components/projects/list'
import { errorText } from '@/components/settings/shared'
import { ProjectChipPreview, ProjectColorPicker, ProjectIcon, ProjectIconPicker } from '@/components/sidebar/ProjectStyle'
import type { ProjectColorKey } from '@/lib/project-style'
import { age } from '@/components/tasks/helpers'
import { useMesh } from '@/components/tasks/queries'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Sheet, SheetContent, SheetDescription, SheetTitle, SheetTrigger } from '@/components/ui/sheet'
import { SidebarMenuAction, useOptionalSidebar } from '@/components/ui/sidebar'
import { Switch } from '@/components/ui/switch'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useIsMobile } from '@/hooks/use-mobile'
import { activeSpaceDefaultProject, resolveDefaultProject } from '@/lib/cross-space'
import { useDraftTarget, useDrafts } from '@/lib/drafts'
import { useKeyboardInset, usePointerCoarse } from '@/lib/mobile'
import { notify } from '@/lib/notify'
import { lastProject, rememberProject, useActiveLens } from '@/lib/lens'
import { activePaneLeaf, draftProject, isDraft, newDraft, openTabInActivePane, usePanes } from '@/lib/panes'
import { BOOTSTRAPPING_HINT, bootstrappingLabel, isPeerBootstrapping, usePeerSync } from '@/lib/peer-sync'
import { promoteDraft } from '@/lib/tiles'
import { useCompactorLabel } from '@/lib/endless'
import { useMemoryDefaults } from '@/lib/memoryDefaults'
import { newChatPopout } from '@/lib/popout'
import { VIEW, usePrivate } from '@/lib/private'
import { HarnessGlyph } from '@/components/sidebar/harnessGlyph'
import { forEngine } from '@/lib/engine-call'
import { queryKeys, useApi } from '@/lib/rpc'
import { isHarnessSession, sessionCaps } from '@/lib/sessionCaps'
import type { EntryInfo } from '@/rpc/bindings/method.agent.output'
import { cn } from '@/lib/utils'
import { type Engine, LOCAL, useEngines } from '@/link/engines'
import type { EndlessConfig, MemoryMode, Project } from "@/rpc/bindings/method.agent.output"
import type { EngineClass } from "@/rpc/bindings/method.nodes.output"
import type { MeshStatus } from "@/rpc/bindings/method.nodes.output"
import type { PeerSync } from '@/rpc/bindings/method.sessionsync.receiver'
import { tilde } from './HarnessCards'

const ICON_PICKER_BTN =
  'h-7 gap-1 rounded-md px-1.5 has-[>svg]:px-1.5 touch-manipulation text-fg-secondary hover:text-foreground data-[state=open]:bg-accent data-[state=open]:text-foreground dark:data-[state=open]:bg-accent/50 pointer-coarse:min-h-10 pointer-coarse:px-2'

const MENU_HEADER = 'text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase'

const ROW_SEP = <span aria-hidden="true" className="mx-1.5 h-3.5 w-px shrink-0 bg-border" />

/** Present (a close callback) when a new-chat picker renders inside a mobile bottom `Sheet` rather than a `DropdownMenu`. */
const PickerSheetContext = createContext<(() => void) | null>(null)

function PickerLabel({ children }: { children: ReactNode }) {
  const close = useContext(PickerSheetContext)
  if (close) return null
  return <DropdownMenuLabel className={MENU_HEADER}>{children}</DropdownMenuLabel>
}

function PickerItem({
  disabled,
  keepOpen = false,
  className,
  onSelect,
  children,
}: {
  disabled?: boolean
  keepOpen?: boolean
  className?: string
  onSelect(): void
  children: ReactNode
}) {
  const close = useContext(PickerSheetContext)
  if (close) {
    return (
      <button
        type="button"
        disabled={disabled}
        className={cn(
          'flex min-h-11 w-full items-center gap-2 rounded-lg px-3 py-2 text-left text-sm outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50',
          className,
        )}
        onClick={() => {
          if (!keepOpen) close()
          onSelect()
        }}
      >
        {children}
      </button>
    )
  }
  return (
    <DropdownMenuItem
      disabled={disabled}
      onSelect={(e) => {
        if (keepOpen) e.preventDefault()
        onSelect()
      }}
      className={cn('pointer-coarse:min-h-11', className)}
    >
      {children}
    </DropdownMenuItem>
  )
}

function PickerSeparator() {
  const close = useContext(PickerSheetContext)
  if (close) return <div className="my-1 h-px bg-border" aria-hidden="true" />
  return <DropdownMenuSeparator />
}

function PickerBottomSheet({
  open,
  onOpenChange,
  title,
  description,
  trigger,
  children,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  title: string
  description: string
  trigger: ReactNode
  children: ReactNode
}) {
  const inset = useKeyboardInset()
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetTrigger asChild>{trigger}</SheetTrigger>
      <SheetContent
        side="bottom"
        showCloseButton={false}
        style={inset > 0 ? { bottom: inset } : undefined}
        onOpenAutoFocus={(e) => e.preventDefault()}
        className="flex max-h-[min(75dvh,calc(var(--visible-band,100dvh)-2rem))] flex-col gap-0 rounded-t-2xl px-0 pt-0 pb-[calc(0.75rem+var(--safe-bottom))]"
      >
        <div className="mx-auto mt-2 mb-1 h-1 w-10 shrink-0 rounded-full bg-border" aria-hidden="true" />
        <SheetTitle className="px-4 py-2 text-sm font-semibold">{title}</SheetTitle>
        <SheetDescription className="sr-only">{description}</SheetDescription>
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-2">
          <PickerSheetContext value={() => onOpenChange(false)}>{children}</PickerSheetContext>
        </div>
      </SheetContent>
    </Sheet>
  )
}

/** Borderless ghost icon button with tooltip + dropdown menu (desktop) or bottom sheet (mobile) for the compact new-chat control row. */
function IconPickerMenu({
  id,
  title,
  ariaLabel,
  tooltip,
  active = false,
  activeValue,
  disabled = false,
  open: openProp,
  onOpenChange: onOpenChangeProp,
  trigger,
  header,
  footer,
  contentClassName,
  children,
}: {
  id?: string
  title: string
  ariaLabel: string
  tooltip: string
  active?: boolean
  activeValue?: string
  disabled?: boolean
  open?: boolean
  onOpenChange?(open: boolean): void
  trigger: ReactNode
  header?: ReactNode
  footer?: ReactNode
  contentClassName?: string
  children: ReactNode
}) {
  const mobile = useIsMobile()
  const coarse = usePointerCoarse()
  const [uncontrolledMenu, setUncontrolledMenu] = useState(false)
  const [tip, setTip] = useState(false)
  const menu = openProp !== undefined ? openProp : uncontrolledMenu
  const setMenu = (next: boolean) => {
    if (openProp === undefined) setUncontrolledMenu(next)
    onOpenChangeProp?.(next)
  }
  const button = (
    <Button
      id={id}
      variant="ghost"
      size="sm"
      disabled={disabled}
      aria-label={ariaLabel}
      className={cn(ICON_PICKER_BTN, active && 'text-foreground')}
    >
      {trigger}
      {active && !mobile && <span data-active-dot="" aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-fg-accent" />}
      {active && mobile && activeValue && (
        <span data-active-value="" className="max-w-20 truncate text-xs font-medium text-foreground">
          {activeValue}
        </span>
      )}
      <ChevronDown className="size-3 shrink-0 opacity-70" aria-hidden="true" />
    </Button>
  )
  if (mobile) {
    return (
      <PickerBottomSheet open={menu} onOpenChange={setMenu} title={title} description={tooltip} trigger={button}>
        {header}
        {children}
        {footer && <div className="mt-2">{footer}</div>}
      </PickerBottomSheet>
    )
  }
  return (
    <DropdownMenu
      open={menu}
      onOpenChange={(next) => {
        setMenu(next)
        if (next) setTip(false)
      }}
    >
      {coarse ? (
        <DropdownMenuTrigger asChild>{button}</DropdownMenuTrigger>
      ) : (
        <Tooltip open={!menu && tip} onOpenChange={setTip}>
          <TooltipTrigger asChild>
            <span className="inline-flex">
              <DropdownMenuTrigger asChild>{button}</DropdownMenuTrigger>
            </span>
          </TooltipTrigger>
          <TooltipContent side="bottom">{tooltip}</TooltipContent>
        </Tooltip>
      )}
      <DropdownMenuContent align="center" collisionPadding={8} className={cn('max-w-[calc(100vw-1rem)]', contentClassName)}>
        {header}
        <div className="max-h-[min(22rem,calc(var(--visible-band,100dvh)-10rem))] overflow-y-auto">{children}</div>
        {footer}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** Dialog opened by "+ New project…" inside the compact new-chat Project menu. */
function NewProjectDialog({
  open,
  onOpenChange,
  existing,
  onSelect,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  existing: readonly string[]
  onSelect(project: string): void
}) {
  const [name, setName] = useState('')
  const [icon, setIcon] = useState<string | undefined>(undefined)
  const [color, setColor] = useState<ProjectColorKey | undefined>(undefined)
  const canCreate = useSupported({ methods: ['project_create'] })
  const api = useApi()
  const qc = useQueryClient()
  const create = useMutation({
    mutationFn: (vars: { name: string; icon: string | null; color: string | null }) =>
      api.project_create(vars.name, null, vars.icon, vars.color, null),
    onSuccess: (p) => {
      qc.setQueryData<Project[]>(projectsKey, (rows) => (rows ? [...rows.filter((r) => r.name !== p.name), p] : rows))
      void qc.invalidateQueries({ queryKey: projectsKey })
      void qc.invalidateQueries({ queryKey: queryKeys.projectStyles })
      onSelect(p.name)
      onOpenChange(false)
    },
    onError: (e) => notify.error(errorText(e)),
  })
  const trimmed = name.trim()
  const hasStyle = Boolean(icon || color)
  const submit = () => {
    if (!trimmed || create.isPending) return
    if (canCreate && !existing.includes(trimmed)) create.mutate({ name: trimmed, icon: icon ?? null, color: color ?? null })
    else {
      onSelect(trimmed)
      onOpenChange(false)
    }
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="p-5 sm:max-w-md">
        <DialogHeader>
          <DialogTitle>New project</DialogTitle>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <Input
            autoFocus
            placeholder="Project name"
            maxLength={128}
            aria-label="Project name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => e.key === 'Enter' && submit()}
          />
          <div className="flex flex-col gap-2 rounded-lg border border-border-subtle bg-layer-1 p-3">
            <div className="flex min-w-0 items-center justify-between gap-2">
              <div className="flex min-w-0 items-center gap-2">
                <span className="shrink-0 text-xs font-medium text-fg-secondary">Preview</span>
                <ProjectChipPreview name={name} icon={icon} color={color} />
              </div>
              {hasStyle && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 shrink-0 px-2 text-xs text-fg-secondary"
                  disabled={create.isPending}
                  onClick={() => {
                    setIcon(undefined)
                    setColor(undefined)
                  }}
                >
                  Clear style
                </Button>
              )}
            </div>
            <div className="flex flex-col gap-1">
              <span className="text-xs font-medium text-fg-secondary">Icon</span>
              <ProjectIconPicker value={icon} color={color} size="md" disabled={create.isPending} onChange={setIcon} />
            </div>
            <div className="flex flex-col gap-1">
              <span className="text-xs font-medium text-fg-secondary">Colour</span>
              <ProjectColorPicker value={color} allowNone size="md" disabled={create.isPending} onChange={setColor} />
            </div>
          </div>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button disabled={!trimmed || create.isPending} onClick={submit}>
            {create.isPending && <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />}
            Create project
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/** Compact borderless Project icon picker for the new-chat control row (sidebar Pyramid icon + chevron). */
function NewChatProjectMenu({
  id,
  value,
  onChange,
}: {
  id?: string
  value: string | null
  onChange(v: string | null): void
}) {
  const known = useProjects()
  const [creating, setCreating] = useState(false)
  const current = value?.trim() || null
  const projects = current && !known.includes(current) ? [...known, current].sort() : known
  const label = `Project: ${current ?? 'None'}`
  return (
    <>
      <IconPickerMenu
        id={id}
        title="Project"
        ariaLabel={label}
        tooltip={label}
        active={current !== null}
        activeValue={current ?? undefined}
        contentClassName="w-[min(16rem,calc(100vw-2rem))]"
        trigger={<Pyramid className="size-4 shrink-0" aria-hidden="true" />}
      >
        <PickerLabel>Project</PickerLabel>
        <PickerItem onSelect={() => onChange(null)}>
          <span className="flex-1">None</span>
          {current === null && <Check className="size-3.5" aria-hidden="true" />}
        </PickerItem>
        {projects.map((p) => (
          <PickerItem key={p} onSelect={() => onChange(p)}>
            <ProjectIcon project={p} className="size-3.5" />
            <span className="min-w-0 flex-1 truncate">{p}</span>
            {current === p && <Check className="size-3.5" aria-hidden="true" />}
          </PickerItem>
        ))}
        <PickerSeparator />
        <PickerItem onSelect={() => setCreating(true)} className="text-fg-secondary">
          <Plus className="size-3.5" aria-hidden="true" />
          <span>New project…</span>
        </PickerItem>
      </IconPickerMenu>
      {creating && <NewProjectDialog open onOpenChange={setCreating} existing={projects} onSelect={(p) => onChange(p)} />}
    </>
  )
}

/** Visible chip label for the picked new-chat profiles: `'Everything'`, `'Coding'`, `'Coding + Research'`, or `'N profiles'`. */
export function profileChipLabel(selected: readonly string[]): string {
  const clean = selected.filter((n) => n.trim() !== '')
  if (clean.length === 0) return 'Everything'
  if (clean.length === 1) return profileDisplayName(clean[0]!)
  if (clean.length === 2) return `${profileDisplayName(clean[0]!)} + ${profileDisplayName(clean[1]!)}`
  return `${clean.length} profiles`
}

/**
 * Checkbox stacking transition for the new-chat profile picker:
 * - Ticking `'everything'` clears all stacked profiles (`undefined` = Everything default).
 * - Ticking any profile unticks Everything and adds it to the stack.
 * - Unticking the last picked profile returns to Everything (`undefined`).
 */
export function toggleProfileSelection(current: readonly string[], name: string): string[] | undefined {
  const clean = name.trim()
  if (!clean || clean === 'everything') return undefined
  const selected = current.filter((n) => n.trim() !== '')
  const next = selected.includes(clean) ? selected.filter((n) => n !== clean) : [...selected, clean]
  return next.length > 0 ? next : undefined
}

function ProfileCheckboxItem({
  checked,
  name,
  description,
  tokenSize,
  tokenModel,
  warning,
  keepOpen = true,
  onToggle,
}: {
  checked: boolean
  name: string
  description?: string | null
  tokenSize?: number
  tokenModel?: string
  warning?: string
  keepOpen?: boolean
  onToggle(): void
}) {
  const close = useContext(PickerSheetContext)
  const content = (
    <>
      <span
        aria-hidden="true"
        className={cn(
          'mt-0.5 grid size-4 shrink-0 place-items-center rounded-[4px] border transition-colors',
          checked ? 'border-primary bg-primary text-primary-foreground' : 'border-foreground/35 bg-transparent',
        )}
      >
        {checked && <Check className="size-3 stroke-[2.5]" />}
      </span>
      <span className="min-w-0 flex-1">
        <span className="block font-medium leading-tight">{name}</span>
        {warning ? (
          <span className="mt-0.5 block text-[11.5px] leading-snug text-warning">{warning}</span>
        ) : description ? (
          <span className="mt-0.5 block line-clamp-2 text-[11.5px] leading-snug text-fg-secondary">{description}</span>
        ) : null}
      </span>
      {tokenSize !== undefined && (
        <span
          className="ml-auto shrink-0 pt-0.5 font-mono text-[11px] whitespace-nowrap text-fg-tertiary tabular-nums"
          title={tokenModel ? `measured for ${tokenModel}` : undefined}
        >
          {formatTokens(tokenSize)}
        </span>
      )}
    </>
  )
  if (close) {
    return (
      <button
        type="button"
        role="checkbox"
        aria-checked={checked}
        className="flex min-h-11 w-full items-start gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
        onClick={() => {
          if (!keepOpen) close()
          onToggle()
        }}
      >
        {content}
      </button>
    )
  }
  return (
    <DropdownMenuItem
      role="menuitemcheckbox"
      aria-checked={checked}
      onSelect={(e) => {
        if (keepOpen) e.preventDefault()
        onToggle()
      }}
      className="items-start gap-2.5 rounded-lg px-2 py-1.5 pointer-coarse:min-h-11"
    >
      {content}
    </DropdownMenuItem>
  )
}

/**
 * Compact borderless Tool Profile icon picker (`IconPickerMenu` with `Layers` icon, matching Settings › Profiles)
 * for the new-chat options row (after the machine/target chip). Only shown for native theuth-harness chats;
 * never for external ACP harnesses. Checkboxes stack profiles; ticking any profile unticks Everything, and
 * clearing all returns to Everything.
 */
export function NewChatProfileMenu({
  id,
  value,
  onChange,
  disabled = false,
  leadingSeparator = false,
}: {
  id?: string
  value: readonly string[]
  onChange(v: string[] | undefined): void
  disabled?: boolean
  leadingSeparator?: boolean
}) {
  const supported = useProfilesSupported()
  const measureSupported = useProfileMeasureSupported()
  const api = useApi()
  const router = useRouter({ warn: false })
  const profiles = useProfiles()
  const mobile = useIsMobile()
  const [menu, setMenu] = useState(false)

  const selected = useMemo(() => value.filter((n) => n.trim() !== ''), [value])
  const byName = useMemo(() => new Map((profiles.data ?? []).map((p) => [p.name, p])), [profiles.data])
  const everythingSummary = byName.get('everything')
  const listed = useMemo(() => (profiles.data ?? []).filter((p) => p.name !== 'everything'), [profiles.data])
  const unknownSelected = useMemo(() => selected.filter((name) => !byName.has(name)), [selected, byName])

  const selectedSummaries = useMemo(
    () => selected.flatMap((name) => (byName.has(name) ? [byName.get(name)!] : [])),
    [selected, byName],
  )
  const stackedPlan = useMemo(() => {
    if (selectedSummaries.length < 2) return null
    const stackProfiles: StackProfile[] = selectedSummaries.map((p) => ({
      name: p.name,
      groups: p.groups,
      skills: p.skills,
      mcp: p.mcp,
      tools: p.tools,
    }))
    const groupIds = [...new Set(selectedSummaries.flatMap((p) => Object.keys(p.groups)))]
    return buildStackMeasurePlan({ profiles: stackProfiles, extra: [], never: [], groupIds }).profilesOnly
  }, [selectedSummaries])
  const stackedKey = useMemo(() => (stackedPlan ? JSON.stringify(stackedPlan) : ''), [stackedPlan])
  const stackedMeasure = useQuery({
    enabled: supported && measureSupported && menu && stackedPlan !== null && unknownSelected.length === 0,
    queryKey: ['new-chat-profile-measure', stackedKey],
    staleTime: 30_000,
    queryFn: async () => {
      const res = await api.profile_measure(stackedPlan!)
      return isMeasureResult(res) ? res : null
    },
  })

  if (!supported) return null

  const active = selected.length > 0
  const chipLabel = profileChipLabel(selected)
  const fullNames = active ? selected.map(profileDisplayName).join(' + ') : 'Everything'
  const label = `Profile: ${fullNames}`

  const everythingTokens = stackedMeasure.data?.everything_size ?? everythingSummary?.token_size
  const fallbackSum = selectedSummaries.reduce((acc, p) => acc + p.token_size, 0)
  const fallbackStacked = everythingTokens !== undefined ? Math.min(fallbackSum, everythingTokens) : fallbackSum

  let footerSummary: ReactNode
  if (!active) {
    footerSummary = everythingTokens !== undefined ? (
      <span>
        Everything: <b className="font-semibold text-foreground">{formatTokens(everythingTokens)}</b> per request
      </span>
    ) : (
      <span>Everything · default</span>
    )
  } else if (selectedSummaries.length === 1 && unknownSelected.length === 0) {
    footerSummary = (
      <span>
        Selected: <b className="font-semibold text-foreground">{formatTokens(selectedSummaries[0]!.token_size)}</b> per request
        {everythingTokens !== undefined && ` (vs ${formatTokens(everythingTokens)})`}
      </span>
    )
  } else if (selectedSummaries.length >= 2) {
    if (stackedMeasure.data) {
      footerSummary = (
        <span>
          Stacked: <b className="font-semibold text-foreground">{formatTokens(stackedMeasure.data.token_size)}</b> per request
          {everythingTokens !== undefined && ` (vs ${formatTokens(everythingTokens)})`}
        </span>
      )
    } else if (measureSupported && stackedMeasure.isPending && unknownSelected.length === 0) {
      footerSummary = <span>Stacked: Measuring…</span>
    } else {
      footerSummary = (
        <span>
          Stacked: <b className="font-semibold text-foreground">~{formatTokens(fallbackStacked)}</b> per request
          {everythingTokens !== undefined && ` (vs ${formatTokens(everythingTokens)})`}
        </span>
      )
    }
  } else {
    footerSummary = <span>{chipLabel}</span>
  }

  const menuHeader = mobile ? (
    <p className="px-2 pb-1.5 text-xs text-fg-tertiary">fixed once the chat starts</p>
  ) : (
    <div className="flex items-baseline justify-between gap-2 px-2 pt-1.5 pb-1 text-[11px] text-fg-tertiary">
      <span className="font-medium">Tool profile for this chat</span>
      <span className="shrink-0 opacity-80">fixed once the chat starts</span>
    </div>
  )

  const menuFooter = (
    <div className="flex items-center justify-between gap-3 border-t border-border px-2 pt-2 pb-1 text-[11.5px] text-fg-secondary">
      <span className="min-w-0 truncate">{footerSummary}</span>
      <a
        href="/settings/profiles"
        className="shrink-0 text-fg-secondary underline underline-offset-2 hover:text-foreground"
        onClick={(e) => {
          e.preventDefault()
          setMenu(false)
          void router?.navigate({ to: '/settings/$tab', params: { tab: 'profiles' } })
        }}
      >
        Edit profiles…
      </a>
    </div>
  )

  return (
    <>
      {leadingSeparator && ROW_SEP}
      <IconPickerMenu
        id={id}
        title="Tool profile for this chat"
        ariaLabel={label}
        tooltip={label}
        active={active}
        activeValue={active ? chipLabel : undefined}
        disabled={disabled}
        open={menu}
        onOpenChange={setMenu}
        contentClassName="w-[min(23rem,calc(100vw-1rem))] p-1.5"
        trigger={<Layers className={cn('size-4 shrink-0', active && 'text-foreground')} aria-hidden="true" />}
        header={menuHeader}
        footer={menuFooter}
      >
        <ProfileCheckboxItem
          checked={!active}
          name="Everything"
          description="Every tool group, skill and MCP server. Default."
          tokenSize={everythingSummary?.token_size}
          tokenModel={everythingSummary?.token_model}
          keepOpen={false}
          onToggle={() => onChange(undefined)}
        />
        <PickerSeparator />
        {profiles.isPending ? (
          <p role="status" className="px-2 py-1.5 text-xs text-fg-tertiary">Loading profiles…</p>
        ) : profiles.isError ? (
          <p role="alert" className="px-2 py-1.5 text-xs text-danger">Could not load profiles: {errorText(profiles.error)}</p>
        ) : listed.length === 0 && unknownSelected.length === 0 ? (
          <p className="px-2 py-1.5 text-xs text-fg-tertiary">No custom profiles saved yet.</p>
        ) : (
          <>
            {listed.map((p) => (
              <ProfileCheckboxItem
                key={p.name}
                checked={selected.includes(p.name)}
                name={profileDisplayName(p.name)}
                description={p.description}
                tokenSize={p.token_size}
                tokenModel={p.token_model}
                keepOpen
                onToggle={() => onChange(toggleProfileSelection(selected, p.name))}
              />
            ))}
            {unknownSelected.map((name) => (
              <ProfileCheckboxItem
                key={name}
                checked
                name={profileDisplayName(name)}
                warning="Profile not found on this engine"
                keepOpen
                onToggle={() => onChange(toggleProfileSelection(selected, name))}
              />
            ))}
          </>
        )}
      </IconPickerMenu>
    </>
  )
}

/** 183 §12.5 / mock panel 5: one machine a new chat can start on; `id` `null` is this machine (the default). */
export type MachineRow = { id: string | null; name: string; detail: string; status: string; online: boolean; syncing?: boolean; repos: string[] }

/** Machine class words (`EngineStats.class`) for `os_name · class` lines here and in Settings › Network. */
export const CLASS: Record<EngineClass, string> = { laptop: 'laptop', desktop: 'desktop', server: 'server', container: 'container', vm: 'VM' }

/** This machine first, then every paired engine: `os_name · class` from its replicated stats; `LAN` / `via relay` /
 * `offline 3h` (an offline one cannot be picked) / `Syncing mesh history…` while a freshly joined peer applies its
 * bootstrap snapshot. No peers, no rows: a lone engine shows no picker. A stats row with empty columns says nothing
 * about the peer's version (a column can be late to replicate): it is pickable, its line shows what is known. */
export function machineRows(
  mesh: Pick<MeshStatus, 'self_id' | 'self_name' | 'peers' | 'stats'> | undefined,
  now = Date.now(),
  peerSync?: ReadonlyMap<string, PeerSync>,
): MachineRow[] {
  if (!mesh?.peers.some((p) => p.id !== mesh.self_id)) return []
  const facts = (id: string) => {
    const s = mesh.stats.find((x) => x.id === id)
    return { detail: s ? [s.os_name, CLASS[s.class]].filter(Boolean).join(' · ') : '', repos: s?.repos ?? [] }
  }
  return [
    { id: null, name: mesh.self_name || 'This machine', status: 'this machine', online: true, ...facts(mesh.self_id) },
    ...mesh.peers
      .filter((p) => p.id !== mesh.self_id)
      .map((p): MachineRow => {
        const sync = p.reachable ? peerSync?.get(p.id) : undefined
        const syncing = isPeerBootstrapping(sync)
        return {
          id: p.id,
          name: p.name || p.id.slice(0, 8),
          online: syncing ? false : p.reachable,
          ...(syncing ? { syncing: true } : {}),
          status: syncing
            ? bootstrappingLabel(sync)
            : !p.reachable
              ? p.last_seen_ms > 0
                ? `offline ${age(p.last_seen_ms, now)}`
                : 'offline'
              : p.path === 'relay'
                ? 'via relay'
                : p.path === 'lan'
                  ? 'LAN'
                  : '',
          ...facts(p.id),
        }
      }),
  ]
}

/** Inline waiting note when the draft's target machine is still applying its initial mesh snapshot. */
export function syncingTargetNote(rows: readonly MachineRow[], engine: string | null, priv = false): string | null {
  if (priv || engine === null) return null
  const target = rows.find((r) => r.id === engine && r.syncing)
  return target ? `Waiting for ${target.name} to finish syncing mesh history…` : null
}

const COMPLETE_DEBOUNCE_MS = 250

/** 183 R1: the draft's target machine is no longer in the (loaded) mesh roster. */
export const vanishedTarget = (rows: readonly MachineRow[], loaded: boolean, engine: string | null): boolean =>
  loaded && engine !== null && !rows.some((r) => r.id === engine)

/** 183 R1: pick the new chat's machine; a different machine has other models, so the draft's model / effort pick is dropped with it. */
export function pickMachine(engine: string | null): void {
  const target = useDraftTarget.getState()
  if (target.engine !== engine) {
    const draft = useDrafts.getState()
    draft.resetPick()
    if (draft.settings.create?.advisor) draft.setCreate({ advisor: null })
    if (draft.settings.create?.harness) draft.setCreate({ harness: null })
    if (draft.settings.create?.profiles?.length) draft.setCreate({ profiles: undefined })
  }
  target.set({ engine, cwd: null })
}

/** One entry in the new-chat Harness picker: `id: null` is native theuth, otherwise an `agents.yaml` harness key. */
export type HarnessRow = {
  id: string | null
  name: string
  description: string
  status: string | null
}

/** Native theuth first, then every ACP harness entry configured on the target engine. */
export function harnessRows(entries: readonly EntryInfo[] | undefined): HarnessRow[] {
  return [
    { id: null, name: 'theuth', description: 'Native theuth session', status: null },
    ...(entries ?? []).map((e): HarnessRow => ({
      id: e.name,
      name: e.name,
      description: e.description?.trim() || [e.command, ...e.args].join(' '),
      status: e.status ?? null,
    })),
  ]
}

/** Choose the draft's harness (`null` = native theuth). Selecting an external harness clears native-only create choices. */
export function pickHarness(harness: string | null): void {
  const next = isHarnessSession(harness) ? harness.trim() : null
  const draft = useDrafts.getState()
  const cur = isHarnessSession(draft.settings.create?.harness) ? draft.settings.create!.harness!.trim() : null
  if (cur === next) return
  draft.resetPick()
  draft.setCreate(
    next
      ? { harness: next, retention: 'durable', view: null, advisor: null, memory: undefined, profiles: undefined }
      : { harness: null },
  )
}

/**
 * New-chat harness picker: "theuth" (native, default) + every configured ACP harness from `list_acp` on the target
 * engine (glyph, description, status). Hidden when the target engine has no configured ACP harnesses and none is picked.
 */
export function HarnessBar({
  harness: harnessProp,
  entries: entriesProp,
  engine: engineProp,
  compact = false,
  onPick,
}: {
  harness?: string | null
  entries?: readonly EntryInfo[]
  engine?: string | null
  compact?: boolean
  onPick?: (harness: string | null) => void
}) {
  const api = useApi()
  const canListAcp = useQuerySupport(['list_acp'])
  const canEngineCall = useQuerySupport(['engine_call'])
  const { data: mesh } = useMesh()
  const draftEngine = useDraftTarget((s) => s.engine)
  const targetEngine = engineProp !== undefined ? engineProp : draftEngine
  const storeHarness = useDrafts((s) => s.settings.create?.harness ?? null)
  const harness = harnessProp !== undefined ? harnessProp : storeHarness
  const hid = useId()
  const mobile = useIsMobile()
  const [compactMenu, setCompactMenu] = useState(false)
  const remote = targetEngine !== null && targetEngine !== '' && targetEngine !== mesh?.self_id
  const query = useQuery({
    queryKey: remote ? [...queryKeys.acp, targetEngine] : queryKeys.acp,
    queryFn: () => (remote ? forEngine(api, targetEngine, mesh?.self_id ?? '').list_acp(false) : api.list_acp(false)),
    enabled: entriesProp === undefined && (remote ? canEngineCall : canListAcp),
  })
  const entries = entriesProp ?? query.data
  const rows = harnessRows(entries)
  if (!entries?.length && !isHarnessSession(harness)) return null
  const chosen = rows.find((r) => r.id === (harness ?? null)) ?? {
    id: harness ?? null,
    name: harness ?? 'theuth',
    description: '',
    status: null,
  }
  const select = onPick ?? pickHarness
  const menuItems = (
    <>
      <PickerLabel>Harness</PickerLabel>
      {rows.map((r) => (
        <PickerItem key={r.id ?? 'theuth'} onSelect={() => select(r.id)} className="items-start gap-2.5">
          <HarnessGlyph agent={r.id} className="mt-0.5 size-4 shrink-0 text-fg-secondary" />
          <span className="min-w-0 flex-1">
            <span className="block font-medium">{r.name}</span>
            {r.description && <span className="block truncate text-xs text-fg-secondary">{r.description}</span>}
          </span>
          <span className="flex shrink-0 items-center gap-1.5 text-xs text-fg-tertiary">
            {r.status && (
              <span className={cn('inline-flex items-center gap-1', r.status === 'ok' ? 'text-success' : 'text-warning')}>
                <span className={cn('size-1.5 rounded-full', r.status === 'ok' ? 'bg-success' : 'bg-warning')} aria-hidden="true" />
                <span className="max-w-28 truncate">{r.status}</span>
              </span>
            )}
            {r.id === (harness ?? null) && <Check className="size-3.5" aria-hidden="true" />}
          </span>
        </PickerItem>
      ))}
    </>
  )
  if (compact) {
    const compactBtn = (
      <button
        id={hid}
        type="button"
        aria-label={`Harness: ${chosen.name}`}
        className="wb-glass flex h-8 min-w-0 max-w-[9.5rem] shrink touch-manipulation items-center gap-1.5 rounded-full px-2.5 text-[12px] font-semibold pointer-coarse:min-h-10"
      >
        <HarnessGlyph agent={chosen.id} className="size-3.5 shrink-0" />
        <span className="min-w-0 truncate">{chosen.name}</span>
        <ChevronDown className="size-3.5 shrink-0 opacity-60" aria-hidden="true" />
      </button>
    )
    if (mobile) {
      return (
        <PickerBottomSheet
          open={compactMenu}
          onOpenChange={setCompactMenu}
          title="Harness"
          description="Choose the agent harness for this session"
          trigger={compactBtn}
        >
          {menuItems}
        </PickerBottomSheet>
      )
    }
    return (
      <DropdownMenu open={compactMenu} onOpenChange={setCompactMenu}>
        <DropdownMenuTrigger asChild>{compactBtn}</DropdownMenuTrigger>
        <DropdownMenuContent side="top" align="start" collisionPadding={8} className="w-[min(22rem,calc(100vw-2rem))] max-w-[calc(100vw-1rem)]">
          <div className="max-h-[min(22rem,calc(var(--visible-band,100dvh)-10rem))] overflow-y-auto">{menuItems}</div>
        </DropdownMenuContent>
      </DropdownMenu>
    )
  }
  return (
    <IconPickerMenu
      id={hid}
      title="Harness"
      ariaLabel={`Harness: ${chosen.name}`}
      tooltip={`Harness: ${chosen.name}`}
      active={chosen.id !== null}
      activeValue={chosen.id !== null ? chosen.name : undefined}
      contentClassName="w-[min(22rem,calc(100vw-2rem))]"
      trigger={
        <>
          <Cpu className="size-4 shrink-0" aria-hidden="true" />
          <HarnessGlyph agent={chosen.id} className="size-3 shrink-0" />
        </>
      }
    >
      {menuItems}
    </IconPickerMenu>
  )
}

/** "Browse <machine>…": the folder typed with that machine's own path completion (`path_complete(…, engine)`). */
function BrowseDialog({ machine, open, onOpenChange, onPick }: { machine: MachineRow; open: boolean; onOpenChange(o: boolean): void; onPick(cwd: string): void }) {
  const canQuery1 = useQuerySupport(["path_complete"])
  const api = useApi()
  const [path, setPath] = useState('~/')
  // 183 R1: every keystroke is a forwarded call to the other machine; ask once typing pauses.
  const [asked, setAsked] = useState(path)
  useEffect(() => {
    const t = setTimeout(() => setAsked(path), COMPLETE_DEBOUNCE_MS)
    return () => clearTimeout(t)
  }, [path])
  const { data } = useQuery({ queryKey: ['path-complete', machine.id, asked], queryFn: () => api.path_complete(null, asked, asked.length, machine.id), enabled: canQuery1 && (open) })
  const shown = asked === path ? data : undefined
  const accept = () => {
    if (!path.trim()) return
    onPick(path.trim())
    onOpenChange(false)
  }
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Folder on {machine.name}</DialogTitle>
        </DialogHeader>
        <Input
          value={path}
          onChange={(e) => setPath(e.target.value)}
          onKeyDown={(e) => e.key === 'Enter' && accept()}
          className="font-mono"
          aria-label={`Folder on ${machine.name}`}
          autoFocus
        />
        <div className="max-h-60 overflow-y-auto">
          {/* The candidates' token span is for the text that was asked; a path typed since has none yet. */}
          {shown?.candidates
            .filter((c) => c.is_dir)
            .map((c) => (
              <button
                key={c.insert}
                type="button"
                className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left font-mono text-sm hover:bg-accent"
                onClick={() => setPath(path.slice(0, shown.token_start) + c.insert + path.slice(shown.token_end))}
              >
                <Folder className="size-4 shrink-0 text-fg-secondary" aria-hidden="true" />
                {c.display}
              </button>
            ))}
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button disabled={!path.trim()} onClick={accept}>
            Use this folder
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/**
 * 183 §12.5: `Node [machine ▾]` and the folder there — the target's repos, its default, or "Browse <machine>…"; drawn
 * inside `CreateOptions`' row under the composer. The pick lives in `useDraftTarget` until the first send's
 * `create_session` spends it. A private chat stays here.
 */
export function MachineBar({
  priv,
  engine: engineProp,
  cwd: cwdProp,
}: {
  priv: boolean
  engine?: string | null
  cwd?: string | null
}) {
  const { data: mesh } = useMesh()
  const { byPeer } = usePeerSync()
  const rows = machineRows(mesh, undefined, byPeer)
  const storeTarget = useDraftTarget()
  const engine = engineProp !== undefined ? engineProp : storeTarget.engine
  const cwd = cwdProp !== undefined ? cwdProp : storeTarget.cwd
  const set = storeTarget.set
  const [browse, setBrowse] = useState(false)
  const nid = useId()
  const chosen = rows.find((r) => r.id === engine) ?? rows[0]
  // 183 R1: a target that left the mesh (unpaired, or the last peer gone) would fail the first send: back to this machine.
  const vanished = vanishedTarget(rows, mesh !== undefined, engine)
  useEffect(() => {
    if (vanished) pickMachine(null)
  }, [vanished])
  const mobile = useIsMobile()
  const coarse = usePointerCoarse()
  if (!chosen) return null
  const nodeTooltip = priv
    ? `Node: ${chosen.name} — A private chat runs on this machine`
    : chosen.syncing
      ? `Node: ${chosen.name} — ${BOOTSTRAPPING_HINT}`
      : `Node: ${chosen.name}`
  const folderLabel = `Folder: ${cwd ? tilde(cwd) : 'default folder'}`
  const customCwd = cwd !== null && !chosen.repos.includes(cwd)
  return (
    <>
      <IconPickerMenu
        id={nid}
        title="Node"
        disabled={priv}
        ariaLabel={`Node: ${chosen.name}`}
        tooltip={nodeTooltip}
        active={chosen.id !== null}
        activeValue={chosen.id !== null ? chosen.name : undefined}
        contentClassName="w-[min(21rem,calc(100vw-2rem))]"
        trigger={
          <>
            <Box className="size-4 shrink-0" aria-hidden="true" />
            {chosen.syncing && <Loader2 className="size-3 shrink-0 animate-spin text-warning" aria-hidden="true" />}
          </>
        }
      >
        <PickerLabel>Node</PickerLabel>
        {rows.map((r) => {
          const item = (
            <PickerItem key={r.id ?? 'self'} disabled={!r.online} onSelect={() => pickMachine(r.id)} className="items-start gap-2.5">
              {r.syncing ? (
                <Loader2 className="mt-1 size-3 shrink-0 animate-spin text-warning" aria-hidden="true" />
              ) : (
                <span className={cn('mt-1.5 size-1.5 shrink-0 rounded-full', r.online ? 'bg-success' : 'ring-1 ring-fg-tertiary ring-inset')} aria-hidden="true" />
              )}
              <span className="min-w-0 flex-1">
                <span className="block font-medium">{r.name}</span>
                {r.detail && <span className="block text-xs text-fg-secondary">{r.detail}</span>}
              </span>
              <span
                className={cn(
                  'flex shrink-0 items-center gap-1 text-xs text-fg-tertiary',
                  r.status === 'via relay' && 'rounded-full border border-border px-2',
                  r.syncing && 'text-warning',
                )}
              >
                {r.status}
                {r === chosen && <Check className="size-3.5" aria-hidden="true" />}
              </span>
            </PickerItem>
          )
          if (!r.syncing || mobile || coarse) {
            return r.syncing ? (
              <span key={r.id ?? 'self'} className="block" title={BOOTSTRAPPING_HINT}>
                {item}
              </span>
            ) : (
              item
            )
          }
          return (
            <Tooltip key={r.id ?? 'self'}>
              <TooltipTrigger asChild>
                <span className="block" title={BOOTSTRAPPING_HINT}>
                  {item}
                </span>
              </TooltipTrigger>
              <TooltipContent side="right">{BOOTSTRAPPING_HINT}</TooltipContent>
            </Tooltip>
          )
        })}
      </IconPickerMenu>
      <IconPickerMenu
        title={`Folder on ${chosen.name}`}
        ariaLabel={folderLabel}
        tooltip={folderLabel}
        active={cwd !== null}
        activeValue={cwd ? tilde(cwd).split('/').filter(Boolean).at(-1) ?? tilde(cwd) : undefined}
        contentClassName="w-[min(21rem,calc(100vw-2rem))]"
        trigger={<Folder className="size-4 shrink-0" aria-hidden="true" />}
      >
        <PickerLabel>Folder on {chosen.name}</PickerLabel>
        <PickerItem onSelect={() => set({ cwd: null })}>
          <span className="flex-1">Default folder</span>
          {cwd === null && <Check className="size-3.5" aria-hidden="true" />}
        </PickerItem>
        {customCwd && (
          <PickerItem onSelect={() => set({ cwd })}>
            <Folder className="size-4 text-fg-secondary" aria-hidden="true" />
            <span className="min-w-0 flex-1 truncate font-mono text-[13px]">{tilde(cwd)}</span>
            <Check className="size-3.5" aria-hidden="true" />
          </PickerItem>
        )}
        {chosen.repos.map((r) => (
          <PickerItem key={r} onSelect={() => set({ cwd: r })}>
            <Folder className="size-4 text-fg-secondary" aria-hidden="true" />
            <span className="min-w-0 flex-1 truncate font-mono text-[13px]">{tilde(r)}</span>
            {cwd === r && <Check className="size-3.5" aria-hidden="true" />}
          </PickerItem>
        ))}
        <PickerSeparator />
        <PickerItem onSelect={() => setBrowse(true)} className="text-fg-secondary">
          Browse {chosen.name}…
        </PickerItem>
      </IconPickerMenu>
      {browse && <BrowseDialog machine={chosen} open onOpenChange={setBrowse} onPick={(c) => set({ cwd: c })} />}
    </>
  )
}

/** Paired meshes reachable from this device (`kind === 'mesh'` and `pairedAt > 0`). */
export const pairedMeshesOf = (engines: readonly Engine[]): Engine[] =>
  engines.filter((e) => e.kind === 'mesh' && e.pairedAt > 0)

/**
 * Active paired mesh used to scope on-device (`LOCAL`) chats:
 * - if `active` itself is a paired mesh, that mesh;
 * - else if `lastMesh` names a still-paired mesh, that mesh;
 * - else the first paired mesh in order;
 * - `null` when no mesh is paired (device-only).
 */
export function activeMeshIdOf(
  engines: readonly Engine[],
  active?: string,
  lastMesh?: string | null,
): string | null {
  const paired = pairedMeshesOf(engines)
  if (paired.length === 0) return null
  if (active && paired.some((m) => m.id === active)) return active
  if (lastMesh && paired.some((m) => m.id === lastMesh)) return lastMesh
  return paired[0]!.id
}

/**
 * Shape A multi-mesh scoping for a new-chat draft:
 * - Remote engine (`active !== LOCAL`) or private session (`priv`): `undefined` (remote engine owns the chat; private stays device-only).
 * - 0 paired meshes: `null` (device-only, no prompt).
 * - Explicit draft choice (`null` for "This device only", or a still-paired mesh id): kept as chosen.
 * - Unset or stale draft choice: silently defaults to the active paired mesh (`activeMeshIdOf`).
 */
export function resolveLocalMeshId(
  active: string,
  engines: readonly Engine[],
  priv: boolean,
  rawMeshId: string | null | undefined,
  lastMesh?: string | null,
): string | null | undefined {
  if (active !== LOCAL || priv) return undefined
  const paired = pairedMeshesOf(engines)
  if (paired.length === 0) return null
  if (rawMeshId === null) return null
  if (typeof rawMeshId === 'string' && paired.some((m) => m.id === rawMeshId)) return rawMeshId
  return activeMeshIdOf(engines, active, lastMesh)
}

/**
 * Shape A multi-mesh picker: hidden on phones (where on-device chats silently default to the active mesh) and whenever
 * `active !== LOCAL` or `<= 1` mesh is paired. On wider layouts (iPad/desktop) with 2+ paired meshes, stays preselected
 * with the active mesh — never an unset "Choose mesh…" prompt — while still allowing an override or "This device only".
 */
export function MeshBar({
  priv,
  active: activeProp,
  engines: enginesProp,
  meshId: meshIdProp,
  lastMesh: lastMeshProp,
}: {
  priv: boolean
  active?: string
  engines?: readonly Engine[]
  meshId?: string | null
  lastMesh?: string | null
}) {
  const storeActive = useEngines((s) => s.active)
  const storeEngines = useEngines((s) => s.engines)
  const storeLastMesh = useEngines((s) => s.lastMesh)
  const storeMeshId = useDrafts((s) => s.settings.create?.mesh_id)
  const active = activeProp ?? storeActive
  const engines = enginesProp ?? storeEngines
  const lastMesh = lastMeshProp !== undefined ? lastMeshProp : storeLastMesh
  const meshId = meshIdProp !== undefined ? meshIdProp : storeMeshId
  const setCreate = useDrafts((s) => s.setCreate)
  const mobile = useIsMobile()
  const [menu, setMenu] = useState(false)
  const mid = useId()
  const paired = pairedMeshesOf(engines)
  const stale = typeof meshId === 'string' && !paired.some((m) => m.id === meshId)
  useEffect(() => {
    if (stale) setCreate({ mesh_id: undefined })
  }, [stale, setCreate])
  if (mobile || active !== LOCAL || paired.length <= 1) return null
  const effectiveMeshId = priv ? null : resolveLocalMeshId(active, engines, false, meshId, lastMesh)
  const chosen = typeof effectiveMeshId === 'string' ? paired.find((m) => m.id === effectiveMeshId) : undefined
  const label = effectiveMeshId === null || !chosen ? 'This device only' : (chosen.meshName ?? chosen.name)
  const triggerBtn = (
    <Button
      id={mid}
      variant="outline"
      size="sm"
      disabled={priv}
      title={priv ? 'A private chat stays on this device' : undefined}
      aria-label={`Mesh: ${label}`}
      className="touch-manipulation pointer-coarse:min-h-10"
    >
      {label}
      <ChevronDown className="size-4" aria-hidden="true" />
    </Button>
  )
  const items = (
    <>
      {paired.map((m) => {
        const name = m.meshName ?? m.name
        return (
          <PickerItem key={m.id} onSelect={() => setCreate({ mesh_id: m.id })}>
            <span className="min-w-0 flex-1 truncate">{name}</span>
            {effectiveMeshId === m.id && <Check className="size-3.5" aria-hidden="true" />}
          </PickerItem>
        )
      })}
      <PickerSeparator />
      <PickerItem onSelect={() => setCreate({ mesh_id: null })}>
        <span className="min-w-0 flex-1 truncate">This device only</span>
        {effectiveMeshId === null && <Check className="size-3.5" aria-hidden="true" />}
      </PickerItem>
    </>
  )
  return (
    <div className="flex min-w-0 items-center gap-2">
      <Label htmlFor={mid} className="text-fg-secondary">
        Mesh
      </Label>
      <DropdownMenu open={menu} onOpenChange={setMenu}>
        <DropdownMenuTrigger asChild>{triggerBtn}</DropdownMenuTrigger>
        <DropdownMenuContent side="top" align="center" collisionPadding={8} className="w-[min(18rem,calc(100vw-2rem))] max-w-[calc(100vw-1rem)]">
          <div className="max-h-[min(20rem,calc(var(--visible-band,100dvh)-10rem))] overflow-y-auto">{items}</div>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  )
}

/**
 * The new-chat body shared by the `/new` route and a draft pane: header, prompt, composer, create options.
 * Nothing exists until the first send's `new_session` / `create_session` reply (`openDraftSession`) names the session.
 */
export function NewChat({
  preset,
  pane,
  first = true,
  onClose,
  onCreated,
  onUncreated,
}: {
  /** `?project=<label>` from the sidebar's "New chat in <project>" (51 §3); followed when it changes. */
  preset?: string
  pane?: string
  first?: boolean
  onClose?(): void
  onCreated?(session: string): void
  /** 183 §5.6: a chat just created on another machine did not take its first message: back to this draft. */
  onUncreated?(session: string): void
}) {
  const canQuery2 = useSupported(endlessRequirements)
  const canLog = useSupported(logRequirements)
  // The `/new` route's own window key (a draft pane keys on its draft id): one New chat window per page shown.
  const [mountKey] = useState(() => crypto.randomUUID())
  const privateSupported = useSupported(privateRequirements)
  // 137 §11.3: the ∞ switch starts at `agent.endless.default_chat` and is remembered per draft only.
  const api = useApi()
  const activeLens = useActiveLens()
  const archivedProjects = useArchivedProjectNames()
  const active = useEngines((s) => s.active)
  const engines = useEngines((s) => s.engines)
  const lastMesh = useEngines((s) => s.lastMesh)
  const create = useDrafts((s) => s.settings.create)
  const setCreate = useDrafts((s) => s.setCreate)
  const harness = isHarnessSession(create?.harness) ? create!.harness!.trim() : null
  const caps = sessionCaps(harness)
  const priv = caps.can('privateRetention') && create?.retention === 'private'
  const spaceDefaultProject = resolveDefaultProject(activeLens, {
    lastProject: lastProject(activeLens.id),
    archivedProjects,
  })
  const project =
    create && 'project' in create
      ? (create.project ?? null)
      : (preset ?? spaceDefaultProject)
  const pairedMeshes = pairedMeshesOf(engines)
  const rawMeshId = create?.mesh_id
  const staleMeshId = typeof rawMeshId === 'string' && !pairedMeshes.some((m) => m.id === rawMeshId)
  useEffect(() => {
    if (staleMeshId) setCreate({ mesh_id: undefined })
  }, [staleMeshId, setCreate])
  const resolvedMeshId = resolveLocalMeshId(active, engines, priv, rawMeshId, lastMesh)
  const meshId = pairedMeshes.length > 0 ? resolvedMeshId : undefined
  const { data: mesh } = useMesh()
  const { byPeer } = usePeerSync()
  const targetEngine = useDraftTarget((s) => s.engine)
  const syncingNote = syncingTargetNote(machineRows(mesh, undefined, byPeer), targetEngine, priv)
  const lastPreset = useRef(preset)
  useEffect(() => {
    if (preset !== undefined && (lastPreset.current !== preset || useDrafts.getState().settings.create?.project === undefined))
      useDrafts.getState().setCreate({ project: preset })
    lastPreset.current = preset
  }, [preset])
  const memoryDefaults = useMemoryDefaults()
  const endlessSettings = useQuery({ enabled: canQuery2, queryKey: queryKeys.endlessSettings, queryFn: () => api.endless_settings_get() })
  const defaultMode: MemoryMode = memoryDefaults.data?.chat ?? (canQuery2 && endlessSettings.data?.default_chat ? 'endless' : 'epochs')
  const rawMode: MemoryMode = caps.can('sessionMemory') ? (create?.memory ?? defaultMode) : 'epochs'
  const mode: MemoryMode = priv && rawMode === 'log' ? 'epochs' : rawMode
  const draftMemory: MemoryMode | undefined = !caps.can('sessionMemory')
    ? undefined
    : create?.memory !== undefined || mode !== defaultMode || mode !== 'epochs'
      ? mode
      : undefined
  const profiles = caps.can('toolset') && create?.profiles?.length ? create.profiles : undefined
  const draft: DraftCreate = {
    private: priv,
    project: project?.trim() || null,
    memory: draftMemory,
    harness,
    ...(create?.environments !== undefined ? { environments: create.environments } : {}),
    ...(profiles ? { profiles } : {}),
    ...(meshId !== undefined ? { meshId } : {}),
    ...(syncingNote ? { waitingReason: syncingNote } : {}),
  }
  return (
    <>
      <Header session={null} first={first} onClose={onClose} popout={newChatPopout(pane ?? mountKey, preset)} />
      <LinkBanner />
      <div className="flex min-h-0 flex-1 flex-col justify-center pb-24">
        <EclipseMark className="mx-auto mb-5 size-16" duration={24} />
        <h1 className="mb-6 text-center text-[28px] leading-9 font-semibold">Where should we begin?</h1>
        {/* 215 C3: the draft's model picker lives at the left of the composer's top row (`ComposerModel`), which also answers `/model`. */}
        {(priv && !privateSupported) || (mode === 'endless' && !canQuery2) || (mode === 'log' && !canLog) ? <Unavailable /> : <Composer session={null} pane={pane} draftCreate={draft} onCreated={onCreated} onUncreated={onUncreated} />}
        <CreateOptions
          priv={priv}
          onPriv={(v) => {
            setCreate({ retention: v ? 'private' : 'durable', view: v ? VIEW : null, ...(v ? { advisor: null, ...(mode === 'log' ? { memory: 'epochs' } : {}) } : {}) })
            // A private chat's tree is owned by this window's view (51 §4.3): it starts here.
            if (v) useDraftTarget.getState().set({ engine: null, cwd: null })
          }}
          project={project}
          onProject={(picked) => {
            rememberProject(activeLens.id, picked)
            setCreate({ project: picked })
          }}
          profiles={profiles ?? []}
          onProfiles={(next) => setCreate({ profiles: next })}
          memory={mode}
          onMemory={(memory) => setCreate({ memory })}
          harness={harness}
          settings={endlessSettings.data}
          syncingNote={syncingNote}
          target={
            <>
              <HarnessBar harness={harness} />
              <MachineBar priv={priv} />
              <MeshBar priv={priv} />
            </>
          }
        />
      </div>
    </>
  )
}

/**
 * The sidebar's New chat, ⇧⌘O and the project header's "New chat in <project>" (25 §12.3): when a workspace pane is
 * active, opens a fresh draft as a new tab in that pane (focusing an already-active matching draft rather than stacking);
 * when no pane is open (or on phone), goes to the whole-window `/new`.
 */
export function openNewChat(navigate: UseNavigateResult<string>, project?: string | null): void {
  const effectiveProject = project !== undefined ? project : activeSpaceDefaultProject()
  const active = activePaneLeaf()
  if (active) {
    if (isDraft(active) && draftProject(active) === (effectiveProject ?? undefined)) {
      window.dispatchEvent(new Event('theuth:focus-composer'))
      return
    }
    if (openTabInActivePane({ kind: 'chat', session: newDraft(effectiveProject) }) !== null) {
      return
    }
  }
  void navigate({ to: '/new', search: effectiveProject ? { project: effectiveProject } : {} })
}

/** 183 §12.5: a new chat with its machine already picked (the sidebar's "New chat on ▸", ⌘K's entries). */
export function openNewChatOn(navigate: UseNavigateResult<string>, engine: string | null): void {
  pickMachine(engine)
  openNewChat(navigate)
}

/** 183 §12.5: the sidebar Chat row's ▸ — "New chat on" each machine; only with paired peers, like `MachineBar`. */
export function NewChatOnMenu() {
  const navigate = useNavigate()
  // The phone sidebar is a Sheet ~70% wide: an 18rem menu to the left or right of the ▸ at its right edge has room on
  // neither side (Radix flips but never shifts along the side axis), so it hung 35 px off the screen. Hang it under the
  // ▸ instead: Radix shifts that placement along the screen's width.
  const phone = useOptionalSidebar()?.isMobile === true
  const { byPeer } = usePeerSync()
  const rows = machineRows(useMesh().data, undefined, byPeer)
  if (rows.length === 0) return null
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <SidebarMenuAction showOnHover aria-label="New chat on…" title="New chat on…">
          <ChevronRight />
        </SidebarMenuAction>
      </DropdownMenuTrigger>
      <DropdownMenuContent side={phone ? 'bottom' : 'right'} align={phone ? 'end' : 'start'} collisionPadding={8} className="w-[min(18rem,calc(100vw-2rem))] max-w-[calc(100vw-1rem)]">
        <DropdownMenuLabel>New chat on</DropdownMenuLabel>
        {rows.map((r) => (
          <DropdownMenuItem key={r.id ?? 'self'} disabled={!r.online} title={r.syncing ? BOOTSTRAPPING_HINT : undefined} className="pointer-coarse:min-h-11" onSelect={() => openNewChatOn(navigate, r.id)}>
            {r.syncing && <Loader2 className="size-3 shrink-0 animate-spin text-warning" aria-hidden="true" />}
            <span className="min-w-0 flex-1 truncate">{r.name}</span>
            <span className={cn('text-xs text-fg-tertiary', r.syncing && 'text-warning')}>{r.status}</span>
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/**
 * A split pane holding a New chat opened from the sidebar (25 §12.3). `id` is the draft leaf's client id; the
 * URL stays on the previously focused chat, and the first send swaps the created session into this leaf.
 */
export function NewChatPane({ id, first }: { id: string; first: boolean }) {
  const navigate = useNavigate()
  const focused = usePanes((s) => s.focused === id)
  useEffect(() => {
    if (focused) document.title = ''
  }, [focused])
  // Fresh from a drop: the user types at once. A remount while another pane is focused must not steal the caret.
  useEffect(() => {
    if (usePanes.getState().focused === id) window.dispatchEvent(new Event('theuth:focus-composer'))
  }, [id])
  const close = () => {
    const to = usePanes.getState().close(id)
    if (to) void navigate({ to: '/c/$session', params: { session: to } })
  }
  const created = (session: string) => {
    promoteDraft(id, session)
    void navigate({ to: '/c/$session', params: { session } })
  }
  // 183 §5.6: the chat (opened at once) did not take its first message: its leaf becomes a draft again; the draft's
  // text was never acked, so it is still there.
  const uncreated = (session: string) => usePanes.getState().place(session, newDraft(draftProject(id)), 'center')
  return <NewChat preset={draftProject(id)} pane={id} first={first} onClose={close} onCreated={created} onUncreated={uncreated} />
}

/**
 * Private toggle, context mode picker (Epochs | Fractal | Log), project picker, and their notices (51 §1, §8.3;
 * 137 §11.3); sits under the composer. `settings` is `agent.endless` for the compactor line; absent before its first
 * read. `target` (the `MachineBar` node and folder pickers) follows the project picker in the same row.
 */
export function CreateOptions({
  priv,
  onPriv,
  project,
  onProject,
  profiles = [],
  onProfiles,
  memory,
  onMemory,
  harness = null,
  settings,
  syncingNote,
  target,
}: {
  priv: boolean
  onPriv(v: boolean): void
  project: string | null
  onProject(v: string | null): void
  profiles?: readonly string[]
  onProfiles?: (v: string[] | undefined) => void
  memory: MemoryMode
  onMemory(v: MemoryMode): void
  harness?: string | null
  settings: EndlessConfig | undefined
  syncingNote?: string | null
  target?: ReactNode
}) {
  const acknowledged = usePrivate((s) => s.acknowledged)
  const acknowledge = usePrivate((s) => s.acknowledge)
  const opening = useDrafts((s) => s.opening)
  const caps = sessionCaps(harness)
  const allowPrivate = caps.can('privateRetention')
  const allowMemory = caps.can('sessionMemory')
  const allowProfiles = caps.can('toolset')
  // Two draft panes may be open at once; label ids must not collide.
  const pid = useId()
  const profId = useId()
  const supported = useSupported(endlessRequirements)
  const logSupported = useSupported(logRequirements)
  const effectiveMemory: MemoryMode = priv && memory === 'log' ? 'epochs' : memory
  const compactor = useCompactorLabel(settings?.model, effectiveMemory === 'endless' && allowMemory && supported)
  return (
    <div className="mx-auto mt-2 w-full max-w-[768px] px-4 text-sm">
      <div className="flex min-h-7 flex-wrap items-center justify-center gap-1 text-fg-secondary">
        {allowPrivate && (
          <Capability required={privateRequirements} hide>
            <Tooltip>
              <TooltipTrigger asChild>
                <label className="inline-flex h-7 cursor-pointer touch-manipulation items-center gap-1.5 rounded-md px-1 text-fg-secondary transition-colors hover:bg-accent hover:text-foreground dark:hover:bg-accent/50 pointer-coarse:min-h-10 pointer-coarse:px-2">
                  <Switch size="sm" checked={priv} disabled={opening !== null} onCheckedChange={onPriv} aria-label="Private session" />
                  <HatGlasses aria-hidden className={cn('size-4 shrink-0', priv && 'text-foreground')} />
                </label>
              </TooltipTrigger>
              <TooltipContent side="bottom">Private</TooltipContent>
            </Tooltip>
            {ROW_SEP}
          </Capability>
        )}
        {allowMemory && (
          <Capability required={endlessRequirements} hide>
            <ModePicker
              value={effectiveMemory}
              onChange={onMemory}
              disabled={opening !== null}
              disabledModes={{
                log: priv
                  ? 'Private sessions cannot use Log mode'
                  : !logSupported
                    ? 'This engine does not support Log mode'
                    : false,
              }}
            />
            {ROW_SEP}
          </Capability>
        )}
        <NewChatProjectMenu id={pid} value={project} onChange={onProject} />
        {target}
        {allowProfiles && (
          <NewChatProfileMenu
            id={profId}
            value={profiles}
            onChange={(next) => onProfiles?.(next)}
            disabled={opening !== null}
            leadingSeparator
          />
        )}
      </div>
      {allowMemory && (
        <Capability required={endlessRequirements} hide>
          <ModeInfo mode={effectiveMemory} compactor={compactor} priv={priv} logSupported={logSupported} />
        </Capability>
      )}
      {syncingNote && (
        <div role="status" className="mt-3 flex items-center gap-2 rounded-xl border border-warning-border/40 bg-warning-bg/60 px-3 py-2 text-xs text-fg-secondary">
          <Loader2 className="size-3.5 shrink-0 animate-spin text-warning" aria-hidden="true" />
          <span>{syncingNote}</span>
        </div>
      )}
      {allowPrivate && priv && (
        <div className="mt-3 rounded-xl border border-warning-border/40 bg-warning-bg p-3">
          <p className="font-medium">Private session</p>
          <ul className="mt-1 list-disc space-y-0.5 pl-5 text-fg-secondary">
            <li>theuth keeps this conversation, its artifacts and cost records in memory only; leaving or closing it deletes them.</li>
            <li>Scratch files it writes are real files in a temporary directory, removed on close (best effort: a crash or snapshot may keep them).</li>
            <li>This is not a sandbox: what a tool explicitly writes, sends or runs outside that directory is not undone.</li>
            <li>Model providers still see the request; their retention is not controlled by theuth.</li>
            <li>A reload or a lost connection longer than 30 s closes the session.</li>
          </ul>
          <label className="mt-2 flex items-center gap-2">
            <input
              type="checkbox"
              className="size-4"
              checked={acknowledged}
              disabled={acknowledged}
              onChange={(e) => e.target.checked && acknowledge()}
            />
            <span>I understand</span>
          </label>
        </div>
      )}
    </div>
  )
}
