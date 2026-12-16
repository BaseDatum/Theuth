import { Capability } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { GROUPS, projectsLandingTab } from '@/lib/nav'
import { requirements as attentionRequirements } from '@/components/attention/requirements'
import { requirements as costsRequirements } from '@/components/costs/requirements'
import { requirements as deckRequirements } from '@/components/decks/requirements'
import { secretsRequirements } from '@/components/library/requirements'
import { broadcastRequirements } from '@/components/chat/requirements'
import { Link, useNavigate, useRouterState } from '@tanstack/react-router'
import { Bird, Feather, Hourglass, MessageCircle, Orbit, Pyramid, Rss, Scale, Settings2, Vault } from 'lucide-react'
import { type MouseEvent as ReactMouseEvent, type PointerEvent as ReactPointerEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import { SidebarToggleIcon } from '@/components/icons/SidebarToggleIcon'
import { EngineSwitcher } from '@/components/link/EngineSwitcher'
import { Button } from '@/components/ui/button'
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover'
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  useSidebar,
} from '@/components/ui/sidebar'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { BroadcastDialog } from '@/components/chat/BroadcastDialog'
import { openBroadcastDialog } from '@/components/chat/broadcast'
import { NewChatOnMenu, machineRows, openNewChat } from '@/components/chat/NewChatPane'
import { useMesh } from '@/components/tasks/queries'
import { openNewTaskModal } from '@/components/tasks/TaskModal'
import { openCreatedInPane, useCreateDrag, useSessionDrag, useViewDrag } from '@/components/chat/Panes'
import { AttentionBadge } from '@/components/hud/AttentionBadge'
import { settings } from '@/components/chat/slash'
import { Checklist } from '@/components/onboarding/Checklist'
import { SidebarSlot } from '@/components/plugins/SidebarSlot'
import { StatusStrip } from '@/components/plugins/StatusStrip'
import { isMacDesktop } from '@/lib/hotkeys'
import { isIos, isIpad } from '@/lib/platform'
import { sectionOf } from '@/lib/nav'
import { type DragPayload, type DropPlacement, newDraft, openTabInActivePane, safeRandomId, usePanes } from '@/lib/panes'
import { canPopout, openPopout } from '@/lib/popout'
import { label } from '@/lib/chord'
import { useShortcuts } from '@/lib/shortcuts'
import { useUpdate } from '@/lib/update'
import { takeReveal, useSidebarReveal } from '@/lib/sidebar-reveal'
import { cn } from '@/lib/utils'
import { Desks } from './Desks'
import { useRememberedScroll } from './useRememberedScroll'
import { LibraryRail, LibraryRow } from './LibraryPopover'
import { PinnedDecksRail, PinnedDecksRows } from './PinnedDecks'
import { CLOSE_DELAY, ICON_COUNT, RAIL_ITEM, RailSections, useSettledRail } from './Rail'
import { SearchTrigger } from './SearchTrigger'
import { SessionList } from './SessionList'
import { openInPaneBeside, SidebarRowActions } from './SidebarRowActions'
import { WorkspaceRail, WorkspaceRow } from './Workspaces'

/** Injected by vite `define` from tauri.conf.json. */
declare const __APP_VERSION__: string

/** Infer active project from `/projects/$name` or `/tasks` / `/tasks/graph` `?project=…` (matches `TaskModal`). */
function inferProjectFromLocation(pathname: string, search?: Record<string, unknown>): string | null {
  const projMatch = /^\/projects\/([^/?#]+)/.exec(pathname)
  if (projMatch?.[1]) {
    try {
      const decoded = decodeURIComponent(projMatch[1]).trim()
      return decoded || null
    } catch {
      return projMatch[1].trim() || null
    }
  }
  if (pathname === '/tasks' || pathname === '/tasks/' || pathname === '/tasks/graph' || pathname === '/tasks/graph/') {
    const raw = search?.project
    if (typeof raw === 'string') return raw.trim() || null
    if (typeof raw === 'number' || typeof raw === 'boolean') return String(raw)
  }
  return null
}

type RailTipActions = {
  name: string
  onOpenPane(): void
  onOpenWindow(): void
}

/**
 * A rail icon's name, to its right on hover (the rail shows no labels). When `actions` is provided,
 * uses a hover-driven popover (`PopoverAnchor` so clicks on the icon stay untouched) hosting the
 * icon's label plus one-click "Open in new pane" / "Open in new window" actions.
 */
function RailTip({ label, actions, children }: { label: string; actions?: RailTipActions; children: ReactNode }) {
  const [open, setOpen] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const dragging = usePanes((s) => s.drag !== null)

  useEffect(() => () => clearTimeout(timer.current), [])
  useEffect(() => {
    if (dragging) {
      clearTimeout(timer.current)
      setOpen(false)
    }
  }, [dragging])

  if (!actions) {
    return (
      <Tooltip>
        <TooltipTrigger asChild>{children}</TooltipTrigger>
        <TooltipContent side="right">{label}</TooltipContent>
      </Tooltip>
    )
  }

  const cancel = () => clearTimeout(timer.current)
  const close = () => {
    cancel()
    setOpen(false)
  }
  const onEnter = (e: ReactPointerEvent) => {
    if (e.pointerType !== 'mouse' || usePanes.getState().drag !== null) return
    cancel()
    setOpen(true)
  }
  const onLeave = (e: ReactPointerEvent) => {
    if (e.pointerType !== 'mouse') return
    cancel()
    timer.current = setTimeout(() => setOpen(false), CLOSE_DELAY)
  }

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (!next) close()
      }}
    >
      <PopoverAnchor asChild onPointerEnter={onEnter} onPointerLeave={onLeave}>
        {children}
      </PopoverAnchor>
      <PopoverContent
        side="right"
        align="center"
        sideOffset={8}
        collisionPadding={8}
        data-rail-tip={actions.name}
        className="flex w-auto items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium shadow-md"
        onOpenAutoFocus={(e) => e.preventDefault()}
        onCloseAutoFocus={(e) => e.preventDefault()}
        onPointerEnter={onEnter}
        onPointerLeave={onLeave}
      >
        <span>{label}</span>
        <SidebarRowActions
          name={actions.name}
          alwaysVisible
          onOpenPane={() => {
            close()
            actions.onOpenPane()
          }}
          onOpenWindow={() => {
            close()
            actions.onOpenWindow()
          }}
        />
      </PopoverContent>
    </Popover>
  )
}

/**
 * Left sidebar & collapsed icon rail: Inbox, Spaces, Chat, Task, Agents, Projects, Library, Vault, Costs, pinned decks,
 * then Desks, plugin items, the chat list, and Settings; Search sits in the header beside the toggle (49 §5.1). 97: the Agents
 * pages and Library pages are grouped under their rows; the page under them carries the tab band (`SectionBand`), so
 * the rail stays short.
 */
export function AppSidebar({ session }: { session: string | undefined }) {
  const discovery = useConnection(s => s.discovery)
  const agentsTab = GROUPS.agents.find(tab => supports(discovery, tab.required))
  // 223: Projects, or the task board alone on an engine without the project methods.
  const projectsTab = projectsLandingTab(tab => supports(discovery, tab.required))
  const navigate = useNavigate()
  const { isMobile, setOpenMobile, toggleSidebar, state } = useSidebar()
  // Desktop collapsed: the icon rail (a phone keeps the full Sheet).
  const rail = !isMobile && state === 'collapsed'
  // The expanded sidebar, once shown, stays mounted behind the rail (hidden, inert, at its own fixed width), so a toggle
  // never tears down and rebuilds the chat list (its virtualizer and measurements), the desks or the plugin slot.
  const [kept, setKept] = useState(!rail)
  if (!rail && !kept) setKept(true)
  const mac = isMacDesktop()
  const ipad = isIos() && isIpad()
  // Phones: the sidebar is a sheet over the chat, so every tap that navigates (a chat, New chat,
  // Knowledge, Settings) also dismisses it. Selecting rows for deletion does not navigate.
  const href = useRouterState({ select: (s) => s.location.href })
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const search = useRouterState({ select: (s) => (s.location as { search?: Record<string, unknown> }).search })
  const section = sectionOf(pathname)
  useEffect(() => {
    if (isMobile) setOpenMobile(false)
  }, [href, isMobile, setOpenMobile])
  // State, not a ref: `SessionList`'s virtualizer reads the scroll element in its layout effect,
  // which runs before this parent's ref would attach; the state change re-renders it with the element.
  const [scrollEl, setScrollEl] = useState<HTMLDivElement | null>(null)
  // A phone's Sheet remounts the list on every open: it reopens at the offset it was closed at.
  useRememberedScroll(scrollEl, usePanes((s) => s.activeWorkspaceId))
  // The rail's Desks "Show all →": the expanded sidebar scrolls the Desks group into view (the list's sections are `SessionList`'s).
  const reveal = useSidebarReveal((s) => s.key)
  useEffect(() => {
    if (reveal !== 'desks' || !scrollEl) return
    scrollEl.querySelector('[data-desks]')?.scrollIntoView({ block: 'start' })
    takeReveal()
  }, [reveal, scrollEl])
  // Slot for `SessionList`'s multi-select bar: a sibling below the scroller, so the bar stays put while the list scrolls.
  const [barEl, setBarEl] = useState<HTMLDivElement | null>(null)
  // The rail's scrolling middle, settled once the collapse animation ends (iPadOS left it blank; `settleRail`).
  const [railNav, setRailNav] = useState<HTMLElement | null>(null)
  useSettledRail(railNav)
  // 39 §4.2: the "subtle indicator" — a muted dot while an app update waits for quit.
  const pending = useUpdate((s) => s.pending)
  const newChat = useShortcuts((s) => s.chords['new-chat'])
  // Dragged onto a pane, New chat opens as a draft pane in the split (25 §12.3); a click opens the draft in the
  // focused pane when the view is split, else goes to `/new`.
  const dragNew = useSessionDrag(null, 'New chat')
  const dragInbox = useViewDrag('/attention', 'Inbox')
  const dragActivity = useViewDrag('/activity', 'Activity')
  const dragAgents = useViewDrag(agentsTab?.to ?? '/agents', 'Agents')
  const dragProjects = useViewDrag(projectsTab?.to ?? '/projects', 'Projects')
  const dragVault = useViewDrag('/secrets', 'Vault')
  const dragCosts = useViewDrag('/costs', 'Costs')
  const dragSettings = useViewDrag('/settings/appearance', 'Settings')
  // The Chat row's ▸ ("New chat on", only with peers) sits at the right edge; the row actions shift left of it.
  const peers = machineRows(useMesh().data).length > 0
  // Reserve right padding for each row's one-click pane/window actions so hovering never shifts the label.
  // On phone (`isMobile`), `SidebarRowActions` is hidden so rows reclaim the full width.
  const popoutAllowed = canPopout()
  const pad = isMobile ? undefined : popoutAllowed ? 'pr-14' : 'pr-8'
  const chatPad = isMobile ? (peers ? 'pr-8' : undefined) : popoutAllowed ? (peers ? 'pr-20' : 'pr-14') : (peers ? 'pr-14' : 'pr-8')
  const closeMobile = () => {
    if (isMobile) setOpenMobile(false)
  }
  const openViewInTab = (e: ReactMouseEvent, path: string, title: string) => {
    if (isMobile) {
      setOpenMobile(false)
      return
    }
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return
    if (openTabInActivePane({ kind: 'view', path, title }) !== null) {
      e.preventDefault()
    }
  }
  const openViewInPane = (path: string, title: string, fallback?: () => void) => {
    if (isMobile) setOpenMobile(false)
    openInPaneBeside({ kind: 'view', path, title }, navigate, {
      isMobile,
      fallback: fallback ?? (() => void navigate({ to: path })),
    })
  }
  const openNewChatInPane = () => {
    if (isMobile) setOpenMobile(false)
    openInPaneBeside({ kind: 'chat', session: newDraft() }, navigate, {
      isMobile,
      fallback: () => openNewChat(navigate),
    })
  }
  const openNewChatWindow = () => void openPopout({ kind: 'page', path: '/new', key: safeRandomId().slice(0, 8) })
  const openNewTaskInPane = (placement?: DropPlacement) => {
    const project = inferProjectFromLocation(pathname, search)
    const key = safeRandomId().slice(0, 8)
    const payload: DragPayload = { kind: 'tile', tileKind: 'new-task', key, props: { project }, title: 'New task' }
    if (!placement && !isMobile && openTabInActivePane(payload) !== null) {
      return
    }
    openCreatedInPane(payload, navigate, {
      placement,
      isMobile,
      fallback: () => {
        if (isMobile) setOpenMobile(false)
        openNewTaskModal({ project })
      },
    })
  }
  const openNewTaskBeside = () => {
    const project = inferProjectFromLocation(pathname, search)
    const key = safeRandomId().slice(0, 8)
    openInPaneBeside(
      { kind: 'tile', tileKind: 'new-task', key, props: { project }, title: 'New task' },
      navigate,
      {
        isMobile,
        fallback: () => {
          if (isMobile) setOpenMobile(false)
          openNewTaskModal({ project })
        },
      },
    )
  }
  const openNewTaskWindow = () =>
    void openPopout({
      kind: 'tile',
      tile: 'new-task',
      session: 'draft:new-task',
      props: { project: inferProjectFromLocation(pathname, search) },
    })
  const settingsPath = isMobile ? '/settings' : '/settings/appearance'
  const openSettingsInPane = () =>
    openViewInPane(settingsPath, 'Settings', () => void (isMobile ? navigate({ to: '/settings' }) : settings(navigate, 'appearance')))
  const dragNewTask = useCreateDrag('New task', (placement) => {
    openNewTaskInPane(placement)
  })

  return (
    <>
    <Sidebar collapsible="icon" className="border-r-0">
      {/* The rail first, so a lookup in document order (a search trigger, a tour target) finds it over the hidden sidebar
       * behind it. It sits at the container's trailing edge: the only part a collapsed sidebar shows (`Sidebar`). */}
      {rail && (
        <div data-sidebar="rail-surface" className="absolute inset-y-0 right-0 z-10 flex w-(--sidebar-width-icon) flex-col items-center bg-sidebar">
          {/* The macOS traffic lights sit over the rail's top: this strip is theirs (and drags the window); the 3.5rem
           * rail is narrower than they reach, so the header right of it adds the rest (`cornerPad`). */}
          {mac && <div data-tauri-drag-region className="h-[52px] w-full shrink-0" />}
          {/* On iPadOS, `rail-surface` is `absolute inset-y-0` (so it ignores `sidebar-inner`'s `--safe-top`) and the
           * top-left window controls (Stage Manager / iPadOS 26 traffic lights) sit over the rail's top; clear both. */}
          <div
            className={cn(
              'flex shrink-0 flex-col items-center gap-1 pb-1',
              !mac && (ipad ? 'pt-[max(52px,calc(var(--safe-top,0px)+44px))]' : 'pt-2'),
            )}
          >
            <RailTip label="Expand sidebar">
              <button type="button" className={cn(RAIL_ITEM, 'group/sidebar-toggle')} aria-label="Expand sidebar" onClick={toggleSidebar}>
                <SidebarToggleIcon collapsed />
              </button>
            </RailTip>
            <EngineSwitcher compact className="pointer-coarse:size-11" />
            <SearchTrigger side="right" className="pointer-coarse:size-11" />
            <Capability required={broadcastRequirements} hide>
              <RailTip label="Broadcast…">
                <button type="button" className={RAIL_ITEM} aria-label="Broadcast…" onClick={() => openBroadcastDialog({})}>
                  <Rss />
                </button>
              </RailTip>
            </Capability>
          </div>
          <nav ref={setRailNav} aria-label="Sidebar" className="flex min-h-0 w-full flex-1 flex-col items-center gap-1 overflow-x-hidden overflow-y-auto py-1 [scrollbar-width:none]">
            <Capability required={attentionRequirements} hide>
              <RailTip
                label="Inbox"
                actions={{
                  name: 'Inbox',
                  onOpenPane: () => openViewInPane('/attention', 'Inbox'),
                  onOpenWindow: () => void openPopout({ kind: 'page', path: '/attention' }),
                }}
              >
                <Link to="/attention" aria-label="Inbox" className={RAIL_ITEM} data-active={section === 'attention' || undefined} data-tour="nav-inbox" {...dragInbox} onClick={(e) => openViewInTab(e, '/attention', 'Inbox')}>
                  <span className="relative inline-flex">
                    <Bird />
                    <AttentionBadge className={ICON_COUNT} />
                  </span>
                </Link>
              </RailTip>
            </Capability>
            <WorkspaceRail itemClass={RAIL_ITEM} wrap={(t) => <RailTip label="Spaces">{t}</RailTip>} />
            <RailTip
              label={`New chat${newChat ? ` (${label(newChat)})` : ''}`}
              actions={{
                name: 'Chat',
                onOpenPane: openNewChatInPane,
                onOpenWindow: openNewChatWindow,
              }}
            >
              <Link
                to="/new"
                aria-label="New chat"
                className={RAIL_ITEM}
                {...dragNew}
                onClick={(e) => {
                  e.preventDefault()
                  openNewChat(navigate)
                }}
              >
                <MessageCircle />
              </Link>
            </RailTip>
            <Capability required={{ methods: ['task_create'] }} hide>
              <RailTip
                label="New task"
                actions={{
                  name: 'Task',
                  onOpenPane: openNewTaskBeside,
                  onOpenWindow: openNewTaskWindow,
                }}
              >
                <button
                  type="button"
                  aria-label="New task"
                  className={RAIL_ITEM}
                  {...dragNewTask}
                  onClick={() => openNewTaskInPane()}
                >
                  <Hourglass />
                </button>
              </RailTip>
            </Capability>
            <Capability required={attentionRequirements} hide>
              <RailTip
                label="Activity"
                actions={{
                  name: 'Activity',
                  onOpenPane: () => openViewInPane('/activity', 'Activity'),
                  onOpenWindow: () => void openPopout({ kind: 'page', path: '/activity' }),
                }}
              >
                <Link to="/activity" aria-label="Activity" className={RAIL_ITEM} data-active={section === 'activity' || undefined} data-tour="nav-activity" {...dragActivity} onClick={(e) => openViewInTab(e, '/activity', 'Activity')}>
                  <Orbit />
                </Link>
              </RailTip>
            </Capability>
            {agentsTab && (
              <RailTip
                label="Agents"
                actions={{
                  name: 'Agents',
                  onOpenPane: () => openViewInPane(agentsTab.to, 'Agents'),
                  onOpenWindow: () => void openPopout({ kind: 'page', path: agentsTab.to }),
                }}
              >
                <Link to={agentsTab.to} aria-label="Agents" className={RAIL_ITEM} data-active={section === 'agents' || undefined} data-tour="nav-agents" {...dragAgents} onClick={(e) => openViewInTab(e, agentsTab.to, 'Agents')}>
                  <Feather />
                </Link>
              </RailTip>
            )}
            {projectsTab && (
              <RailTip
                label="Projects"
                actions={{
                  name: 'Projects',
                  onOpenPane: () => openViewInPane(projectsTab.to, 'Projects'),
                  onOpenWindow: () => void openPopout({ kind: 'page', path: projectsTab.to }),
                }}
              >
                <Link to={projectsTab.to} aria-label="Projects" className={RAIL_ITEM} data-active={section === 'projects' || undefined} data-tour="nav-projects" {...dragProjects} onClick={(e) => openViewInTab(e, projectsTab.to, projectsTab.to === '/tasks' ? 'Tasks' : 'Projects')}>
                  <Pyramid />
                </Link>
              </RailTip>
            )}
            <LibraryRail itemClass={RAIL_ITEM} wrap={(t) => <RailTip label="Library">{t}</RailTip>} />
            <Capability required={secretsRequirements} hide>
              <RailTip
                label="Vault"
                actions={{
                  name: 'Vault',
                  onOpenPane: () => openViewInPane('/secrets', 'Vault'),
                  onOpenWindow: () => void openPopout({ kind: 'page', path: '/secrets' }),
                }}
              >
                <Link to="/secrets" preload="intent" aria-label="Vault" className={RAIL_ITEM} data-active={section === 'vault' || undefined} data-tour="nav-vault" {...dragVault} onClick={(e) => openViewInTab(e, '/secrets', 'Vault')}>
                  <Vault />
                </Link>
              </RailTip>
            </Capability>
            <Capability required={costsRequirements} hide>
              <RailTip
                label="Costs"
                actions={{
                  name: 'Costs',
                  onOpenPane: () => openViewInPane('/costs', 'Costs'),
                  onOpenWindow: () => void openPopout({ kind: 'page', path: '/costs' }),
                }}
              >
                <Link to="/costs" preload="intent" aria-label="Costs" className={RAIL_ITEM} data-active={section === 'costs' || undefined} data-tour="nav-costs" {...dragCosts} onClick={(e) => openViewInTab(e, '/costs', 'Costs')}>
                  <Scale />
                </Link>
              </RailTip>
            </Capability>
            <Capability required={deckRequirements} hide>
              <PinnedDecksRail
                itemClass={RAIL_ITEM}
                wrap={(label, actions, t) => <RailTip label={label} actions={actions}>{t}</RailTip>}
              />
            </Capability>
            <div role="separator" className="my-1.5 h-px w-8 shrink-0 bg-sidebar-border" />
            <RailSections active={session} />
            <SidebarSlot variant="rail" />
          </nav>
          <div className="flex shrink-0 flex-col items-center py-2">
            <RailTip
              label={`Settings · v${__APP_VERSION__}`}
              actions={{
                name: 'Settings',
                onOpenPane: openSettingsInPane,
                onOpenWindow: () => void openPopout({ kind: 'page', path: settingsPath }),
              }}
            >
              <button
                type="button"
                aria-label="Settings"
                className={RAIL_ITEM}
                data-active={section === 'settings' || undefined}
                data-tour="nav-settings"
                {...dragSettings}
                onClick={(e) => {
                  if (!isMobile && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey && openTabInActivePane({ kind: 'view', path: settingsPath, title: 'Settings' }) !== null) {
                    return
                  }
                  void settings(navigate, 'appearance')
                }}
              >
                <Settings2 />
                {pending !== null && <span className="absolute top-1.5 right-1.5 size-1.5 rounded-full bg-fg-tertiary" aria-label="update ready" />}
              </button>
            </RailTip>
          </div>
        </div>
      )}
      {(kept || !rail) && (
      <div
        // Fades out over the collapse slide and is then `invisible`; layout is kept (no reflow, no resize observer fires).
        className={cn('flex min-h-0 w-full flex-1 flex-col transition-[opacity,visibility] duration-200', rail && 'invisible opacity-0')}
        inert={rail}
        aria-hidden={rail || undefined}
      >
      <SidebarHeader
        data-tauri-drag-region={isMacDesktop() || undefined}
        className={cn('h-[52px] flex-row items-center', isMacDesktop() && 'pl-20')}
      >
        <EngineSwitcher className="min-w-0 flex-1 justify-start" />
        <div className="ml-auto flex shrink-0 items-center">
          <SearchTrigger />
          <Capability required={broadcastRequirements} hide><Button
            variant="ghost"
            size="icon"
            className="rounded-lg text-fg-secondary"
            aria-label="Broadcast…"
            title="Broadcast…"
            onClick={() => openBroadcastDialog({})}
          >
            <Rss className="size-5" />
          </Button></Capability>
          <Button
            variant="ghost"
            size="icon"
            className="group/sidebar-toggle rounded-lg text-fg-secondary"
            aria-label={isMobile ? 'Close sidebar' : 'Collapse sidebar'}
            title={isMobile ? 'Close sidebar' : 'Collapse sidebar'}
            onClick={toggleSidebar}
          >
            <SidebarToggleIcon collapsed={false} className="size-5" />
          </Button>
        </div>
      </SidebarHeader>
      <SidebarContent ref={setScrollEl} className="gap-0 overflow-y-auto">
        <SidebarMenu className="px-1.5">
          <Capability required={attentionRequirements} hide><SidebarMenuItem className="group/popout-row" data-tour="nav-inbox">
            <SidebarMenuButton asChild isActive={section === 'attention'} className={cn('h-9 rounded-[10px] px-2.5', pad)}>
              <Link to="/attention" {...dragInbox} onClick={(e) => openViewInTab(e, '/attention', 'Inbox')}>
                <Bird /> Inbox
                <AttentionBadge />
              </Link>
            </SidebarMenuButton>
            <SidebarRowActions
              name="Inbox"
              onOpenPane={() => openViewInPane('/attention', 'Inbox')}
              onOpenWindow={() => void openPopout({ kind: 'page', path: '/attention' })}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem></Capability>
          <WorkspaceRow className="h-9 rounded-[10px] px-2.5" />
          <SidebarMenuItem className="group/popout-row">
            <SidebarMenuButton asChild className={cn('h-9 rounded-[10px] px-2.5', chatPad)}>
              <Link
                to="/new"
                aria-label="New chat"
                {...dragNew}
                onClick={(e) => {
                  e.preventDefault()
                  closeMobile()
                  openNewChat(navigate)
                }}
              >
                <MessageCircle /> Chat
                {!isMobile && <span className="ml-auto text-xs text-fg-tertiary">{label(newChat)}</span>}
              </Link>
            </SidebarMenuButton>
            {/* New chat creates nothing until its first send (`/new`), so its window is that page; every press a new
             * window (`key`), since the last one may already be the chat its first send made. */}
            <SidebarRowActions
              name="Chat"
              onOpenPane={openNewChatInPane}
              onOpenWindow={openNewChatWindow}
              className={cn('absolute top-1.5 z-10', peers ? 'right-7' : 'right-1.5')}
            />
            <NewChatOnMenu />
          </SidebarMenuItem>
          <Capability required={{ methods: ['task_create'] }} hide><SidebarMenuItem className="group/popout-row">
            <SidebarMenuButton asChild className={cn('h-9 rounded-[10px] px-2.5', pad)}>
              <button
                type="button"
                aria-label="New task"
                {...dragNewTask}
                onClick={() => openNewTaskInPane()}
              >
                <Hourglass />
                <span>Task</span>
              </button>
            </SidebarMenuButton>
            <SidebarRowActions
              name="Task"
              onOpenPane={openNewTaskBeside}
              onOpenWindow={openNewTaskWindow}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem></Capability>
          <Capability required={attentionRequirements} hide><SidebarMenuItem className="group/popout-row" data-tour="nav-activity">
            <SidebarMenuButton asChild isActive={section === 'activity'} className={cn('h-9 rounded-[10px] px-2.5', pad)}>
              <Link to="/activity" {...dragActivity} onClick={(e) => openViewInTab(e, '/activity', 'Activity')}>
                <Orbit /> Activity
              </Link>
            </SidebarMenuButton>
            <SidebarRowActions
              name="Activity"
              onOpenPane={() => openViewInPane('/activity', 'Activity')}
              onOpenWindow={() => void openPopout({ kind: 'page', path: '/activity' })}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem></Capability>
          {agentsTab && (<SidebarMenuItem className="group/popout-row" data-tour="nav-agents">
            <SidebarMenuButton asChild isActive={section === 'agents'} className={cn('h-9 rounded-[10px] px-2.5', pad)}>
              <Link to={agentsTab.to} {...dragAgents} onClick={(e) => openViewInTab(e, agentsTab.to, 'Agents')}>
                <Feather /> Agents
              </Link>
            </SidebarMenuButton>
            <SidebarRowActions
              name="Agents"
              onOpenPane={() => openViewInPane(agentsTab.to, 'Agents')}
              onOpenWindow={() => void openPopout({ kind: 'page', path: agentsTab.to })}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem>)}
          {projectsTab && (<SidebarMenuItem className="group/popout-row" data-tour="nav-projects">
            <SidebarMenuButton asChild isActive={section === 'projects'} className={cn('h-9 rounded-[10px] px-2.5', pad)}>
              <Link to={projectsTab.to} {...dragProjects} onClick={(e) => openViewInTab(e, projectsTab.to, projectsTab.to === '/tasks' ? 'Tasks' : 'Projects')}>
                <Pyramid /> Projects
              </Link>
            </SidebarMenuButton>
            <SidebarRowActions
              name="Projects"
              onOpenPane={() => openViewInPane(projectsTab.to, 'Projects')}
              onOpenWindow={() => void openPopout({ kind: 'page', path: projectsTab.to })}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem>)}
          <LibraryRow className="h-9 rounded-[10px] px-2.5" />
          <Capability required={secretsRequirements} hide><SidebarMenuItem className="group/popout-row" data-tour="nav-vault">
            <SidebarMenuButton asChild isActive={section === 'vault'} className={cn('h-9 rounded-[10px] px-2.5', pad)}>
              <Link to="/secrets" preload="intent" {...dragVault} onClick={(e) => openViewInTab(e, '/secrets', 'Vault')}>
                <Vault /> Vault
              </Link>
            </SidebarMenuButton>
            <SidebarRowActions
              name="Vault"
              onOpenPane={() => openViewInPane('/secrets', 'Vault')}
              onOpenWindow={() => void openPopout({ kind: 'page', path: '/secrets' })}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem></Capability>
          {/* Sky, 2026-11-02: the costs dashboard (160) gets its own row; the HUD SPEND button stays too. */}
          <Capability required={costsRequirements} hide><SidebarMenuItem className="group/popout-row" data-tour="nav-costs">
            <SidebarMenuButton asChild isActive={section === 'costs'} className={cn('h-9 rounded-[10px] px-2.5', pad)}>
              <Link to="/costs" preload="intent" {...dragCosts} onClick={(e) => openViewInTab(e, '/costs', 'Costs')}>
                <Scale /> Costs
              </Link>
            </SidebarMenuButton>
            <SidebarRowActions
              name="Costs"
              onOpenPane={() => openViewInPane('/costs', 'Costs')}
              onOpenWindow={() => void openPopout({ kind: 'page', path: '/costs' })}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem></Capability>
          <Capability required={deckRequirements} hide><PinnedDecksRows className="h-9 rounded-[10px] px-2.5" /></Capability>
          <Capability required={{ methods: ['desk_open', 'list_sessions'] }} hide><Desks active={session} /></Capability>
        </SidebarMenu>
        {/* 216: plugin icons between the desks and the chat list. */}
        <SidebarSlot variant="row" />
        <SessionList scrollEl={scrollEl} barEl={barEl} active={session} />
      </SidebarContent>
      <div ref={setBarEl} className="shrink-0 empty:hidden" />
      <SidebarFooter className="px-1.5">
        <Checklist />
        {/* 216: on a phone the status bar is gone; plugin status items live here. */}
        <StatusStrip variant="sheet" />
        <SidebarMenu>
          <SidebarMenuItem className="group/popout-row" data-tour="nav-settings">
            {/* 188: Settings is a page; a phone opens its category list first. */}
            <SidebarMenuButton
              isActive={section === 'settings'}
              className={cn('h-9 rounded-[10px] px-2.5', pad)}
              {...dragSettings}
              onClick={(e) => {
                if (isMobile) {
                  closeMobile()
                  void navigate({ to: '/settings' })
                  return
                }
                if (!e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey && openTabInActivePane({ kind: 'view', path: settingsPath, title: 'Settings' }) !== null) {
                  return
                }
                void settings(navigate, 'appearance')
              }}
            >
              <Settings2 /> Settings
              <span className="ml-auto text-xs text-fg-tertiary">v{__APP_VERSION__}</span>
              {pending !== null && <span className="size-1.5 rounded-full bg-fg-tertiary" aria-label="update ready" />}
            </SidebarMenuButton>
            <SidebarRowActions
              name="Settings"
              onOpenPane={openSettingsInPane}
              onOpenWindow={() => void openPopout({ kind: 'page', path: settingsPath })}
              className="absolute top-1.5 right-1.5 z-10"
            />
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarFooter>
      </div>
      )}
    </Sidebar>
    {/* Beside, not inside: on phones the sidebar is a sheet that unmounts when closed (62 §5.2). */}
    <Capability required={broadcastRequirements} hide><BroadcastDialog active={session} /></Capability>
    </>
  )
}