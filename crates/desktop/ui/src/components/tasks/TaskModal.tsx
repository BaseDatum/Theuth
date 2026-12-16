import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate, useRouterState } from '@tanstack/react-router'
import { Check, ChevronDown, ChevronsUpDown, Copy, CornerLeftUp, ExternalLink, Link2, Plus, X } from 'lucide-react'
import { type JSX, type KeyboardEvent, type ReactNode, useEffect, useId, useRef, useState } from 'react'
import { PauseAllBanner } from '@/components/chat/PauseAllBanner'
import { useArchivedProjectNames } from '@/components/chat/ProjectPicker'
import { projectsKey } from '@/components/projects/list'
import { errorText } from '@/components/settings/shared'
import { ProjectIcon } from '@/components/sidebar/ProjectStyle'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Command, CommandEmpty, CommandGroup, CommandInput, CommandItem, CommandList, CommandSeparator } from '@/components/ui/command'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { Label } from '@/components/ui/label'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { useSidebarActions, useSidebarIsMobile } from '@/components/ui/sidebar'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { TouchRowsProvider } from '@/components/ui/touch-rows'
import type { AttachRef } from '@/lib/attach'
import { activeSpaceDefaultProject, resolveDefaultProject } from '@/lib/cross-space'
import { lastProject, MAIN_ID, rememberProject, setSpaceProjects, useActiveLens } from '@/lib/lens'
import { taskDeepLink } from '@/lib/deep-links'
import { copyDeepLink } from '@/lib/open-deep-link'
import { notify as toast } from '@/lib/notify'
import { isPopout, openPopout } from '@/lib/popout'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { useIsMobile } from '@/hooks/use-mobile'
import { usePointerCoarse } from '@/lib/mobile'
import { useSupported } from '@/rpc/capabilities'
import type { Project } from '@/rpc/bindings/method.agent.output'
import type { Priority, Task, TaskState } from '@/rpc/bindings/method.roster.output'
import { AttachmentsEditor } from './Attachments'
import { AccentField, AccentSwatches, ChildrenList, ParentBreadcrumb, ParentField } from './HierarchyFields'
import { OwnerSelect } from './OwnerSelect'
import { TaskChips } from './TaskChips'
import { TaskCostBlock } from './TaskCost'
import { TaskPicker } from './TaskPicker'
import { STATES, USER, defaultReviewer, nodesOf, ownerText, parseBlocker, parseOwner, shortId } from './helpers'
import { type AccentKey, accentColor, isAccent } from './hierarchy'
import { useAgents, useBoardProjects, useCloseDone, useInvalidateTasks, useMesh, useMoveTask, useTask, useTasks, useTaskUpdate } from './queries'

export const HARNESSES = ['native', 'omp', 'opencode', 'claude'] as const
const PRIORITIES: readonly Priority[] = ['urgent', 'high', 'medium', 'low']
const PARENT_STATES: TaskState[] = ['backlog', 'todo', 'doing', 'review', 'blocked', 'done']

/** Both modals cap at the keyboard-aware band (`--visible-band`, lib/viewport.ts), never `vh`: the iOS keyboard leaves `vh` full height. */
const TASK_DIALOG_BASE = 'flex flex-col gap-0 overflow-hidden p-0'
const TASK_DIALOG = `${TASK_DIALOG_BASE} max-h-[calc(var(--visible-band,100dvh)-var(--safe-top,0px)-1.5rem)] sm:max-w-[660px]`
/** A phone gets the same form as a full-screen sheet filling the visible band, so its pinned footer rides above the keyboard. */
const TASK_DIALOG_PHONE = `${TASK_DIALOG_BASE} top-0 left-0 h-[var(--visible-band,100dvh)] max-h-[var(--visible-band,100dvh)] w-full max-w-none translate-x-0 translate-y-0 rounded-none border-0 sm:max-w-none`

/** Phone: every button, link and select inside the form is at least a 44 px touch target. */
const PHONE_TOUCH =
  '[&_a]:inline-flex [&_a]:min-h-11 [&_a]:items-center [&_button]:min-h-11 [&_button]:min-w-11 [&_select]:min-h-11'
/** The scrolling body is a flex column: its children keep their natural height (an `overflow-hidden` box has min-height 0 and would be squashed to nothing) and the column scrolls. */
const SCROLL_CHILDREN = '[&>*]:shrink-0'
/** A select/combobox trigger as the value half of a phone row: borderless, right-aligned, its tap area stretched over the whole row. */
const ROW_TRIGGER =
  'h-11 min-w-0 max-w-full flex-1 justify-end gap-2 border-0 bg-transparent px-0 text-sm font-normal shadow-none after:absolute after:inset-0 hover:bg-transparent data-[size=default]:h-11 data-[size=sm]:h-11 dark:border-0 dark:bg-transparent dark:hover:bg-transparent'

const STATE_TONE: Record<TaskState, string> = {
  backlog: 'var(--color-fg-tertiary)',
  todo: 'var(--color-info)',
  doing: 'var(--color-fg-accent)',
  review: 'var(--color-warning)',
  blocked: 'var(--color-danger)',
  done: 'var(--color-success)',
  cancelled: 'var(--color-fg-tertiary)',
}

export const NEW_TASK_EVENT = 'theuth:new-task'

export interface NewTaskModalDetail {
  project?: string | null
  parent?: string | null
  blockedBy?: Task[]
  state?: 'backlog' | 'todo'
  onCreated?: (task: Task) => void
}

/** Open the global centered New Task modal from anywhere in the shell or a popout window. */
export function openNewTaskModal(detail?: NewTaskModalDetail): void {
  window.dispatchEvent(new CustomEvent<NewTaskModalDetail | undefined>(NEW_TASK_EVENT, { detail }))
}

export type TaskModalProps =
  | {
      mode: 'create'
      open: boolean
      onOpenChange(open: boolean): void
      project?: string | null
      initialParent?: string | null
      initialBlockedBy?: Task[]
      initialState?: 'backlog' | 'todo'
      /** Create the task in this item (`task_create { item }`); the caller makes `project` the item's. */
      initialItem?: string | null
      onCreated?: (task: Task) => void
    }
  | {
      mode: 'edit'
      taskId: string | null
      open: boolean
      onOpenChange(open: boolean): void
      onSelectTask?: (id: string) => void
    }

/** Infer active project from `/projects/$name` or `/tasks` / `/tasks/graph` `?project=…` (treating `''` as `null`). */
export function inferProjectFromLocation(pathname: string, search?: Record<string, unknown>): string | null {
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

/** Every task that transitively waits on `id` (adding any of them to `id.blockers` would close a cycle). */
export function dependentsOf(tasks: readonly Pick<Task, 'id' | 'blockers'>[], id: string): Set<string> {
  const waiting = new Map<string, string[]>()
  for (const t of tasks) {
    for (const b of t.blockers) {
      if (parseBlocker(b).kind !== 'task') continue
      const list = waiting.get(b)
      if (list) list.push(t.id)
      else waiting.set(b, [t.id])
    }
  }
  const out = new Set<string>()
  const stack = [id]
  while (stack.length) {
    for (const next of waiting.get(stack.pop()!) ?? []) {
      if (out.has(next) || next === id) continue
      out.add(next)
      stack.push(next)
    }
  }
  return out
}

/** Every task that `id` transitively depends on (adding `id` to any of their blockers would close a cycle). */
export function blockersOf(tasks: readonly Pick<Task, 'id' | 'blockers'>[], id: string): Set<string> {
  const byId = new Map(tasks.map((t) => [t.id, t]))
  const out = new Set<string>()
  const stack = [id]
  while (stack.length) {
    const cur = byId.get(stack.pop()!)
    if (!cur) continue
    for (const b of cur.blockers) {
      if (parseBlocker(b).kind !== 'task' || out.has(b) || b === id) continue
      out.add(b)
      stack.push(b)
    }
  }
  return out
}

/**
 * Project combobox: the board's known projects (sessions' and tasks'), "None", and — when the typed text matches no
 * project — an explicit "New project ‹name›" row. Picking that row is what creates the project: the task carries
 * the label, and every picker lists it from then on.
 */
export function ProjectCombobox({
  id,
  value,
  onChange,
  className,
  row = false,
}: {
  id?: string
  value: string | null
  onChange(v: string | null): void
  className?: string
  /** Phone row: the wrapper fills the row beside its label (pass the row trigger classes as `className`). */
  row?: boolean
}) {
  const activeLens = useActiveLens()
  const inCustomSpace = activeLens.id !== MAIN_ID
  const projects = useBoardProjects()
  const archived = useArchivedProjectNames()
  const canCreate = useSupported({ methods: ['project_create'] })
  const api = useApi()
  const qc = useQueryClient()
  const [open, setOpen] = useState(false)
  const [typed, setTyped] = useState('')
  const [addToSpace, setAddToSpace] = useState(true)
  const name = typed.trim()
  const isArchived = name !== '' && [...archived].some((p) => p.toLowerCase() === name.toLowerCase())
  const isNew = name !== '' && !isArchived && !projects.some((p) => p.toLowerCase() === name.toLowerCase())
  const pick = (v: string | null) => {
    if (v) rememberProject(activeLens.id, v)
    onChange(v)
    setTyped('')
    setOpen(false)
  }
  const createAndPick = (newName: string) => {
    if (canCreate && typeof api.project_create === 'function') {
      void api
        .project_create(newName, null, null, null, null)
        .then((p) => {
          qc.setQueryData<Project[]>(projectsKey, (rows) => (rows ? [...rows.filter((r) => r.name !== p.name), p] : rows))
          void qc.invalidateQueries({ queryKey: projectsKey })
        })
        .catch(() => undefined)
    }
    if (inCustomSpace && addToSpace) {
      void setSpaceProjects(activeLens.id, { add: [newName] }).catch(() => undefined)
    }
    pick(newName)
  }
  return (
    <div className={cn('flex flex-col gap-1', row && 'min-w-0 flex-1')}>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger asChild>
          <Button
            id={id}
            type="button"
            variant="outline"
            size="sm"
            role="combobox"
            aria-expanded={open}
            className={cn('w-full justify-between font-normal', className)}
          >
            <span className="flex min-w-0 items-center gap-1.5">
              {value && <ProjectIcon project={value} className="size-3.5 shrink-0" />}
              <span className="truncate">{value ?? 'No project'}</span>
            </span>
            <ChevronsUpDown className={cn('shrink-0 opacity-50', row ? 'size-4' : 'size-3.5')} />
          </Button>
        </PopoverTrigger>
        <PopoverContent align="start" className="w-72 p-0">
          <Command>
            <CommandInput placeholder="Find or name a project" value={typed} onValueChange={setTyped} />
            <CommandList>
              <CommandEmpty>
                {isArchived ? 'That project is archived.' : 'Type a name to create a project.'}
              </CommandEmpty>
              <CommandGroup>
                <CommandItem value="none" onSelect={() => pick(null)}>
                  <span>None</span>
                  {inCustomSpace && (
                    <span className="ml-2 text-[10px] text-fg-tertiary">Files to Main</span>
                  )}
                  {value === null && <Check className="ml-auto size-4" />}
                </CommandItem>
                {projects.map((p) => (
                  <CommandItem key={p} value={p} onSelect={() => pick(p)}>
                    <ProjectIcon project={p} className="size-3.5" />
                    <span className="truncate">{p}</span>
                    {value === p && <Check className="ml-auto size-4" />}
                  </CommandItem>
                ))}
              </CommandGroup>
              {isNew && (
                <>
                  <CommandSeparator />
                  <CommandGroup forceMount>
                    <CommandItem value={`new:${name}`} forceMount onSelect={() => createAndPick(name)}>
                      <Plus className="size-3.5" />
                      New project <span className="font-medium">{name}</span>
                    </CommandItem>
                    {inCustomSpace && (
                      <label
                        className="flex cursor-pointer items-center gap-2 px-2 py-1.5 text-xs text-fg-secondary"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <input
                          type="checkbox"
                          checked={addToSpace}
                          onChange={(e) => setAddToSpace(e.target.checked)}
                        />
                        <span>Add to {activeLens.name}</span>
                      </label>
                    )}
                  </CommandGroup>
                </>
              )}
            </CommandList>
          </Command>
        </PopoverContent>
      </Popover>
      {value === null && inCustomSpace && (
        <span className="text-[11px] text-fg-tertiary" data-testid="files-to-main-hint">
          Files to Main
        </span>
      )}
    </div>
  )
}

/**
 * Centered Option A — Focused Modal for creating or editing a task in theuth's warm mineral aesthetic.
 */
export function TaskModal(props: TaskModalProps): JSX.Element {
  if (props.mode === 'create') {
    return (
      <CreateTaskModal
        open={props.open}
        onOpenChange={props.onOpenChange}
        project={props.project ?? null}
        initialParent={props.initialParent ?? null}
        initialBlockedBy={props.initialBlockedBy}
        initialState={props.initialState}
        initialItem={props.initialItem ?? null}
        onCreated={props.onCreated}
      />
    )
  }
  return (
    <EditTaskModal
      taskId={props.taskId}
      open={props.open}
      onOpenChange={props.onOpenChange}
      onSelectTask={props.onSelectTask}
    />
  )
}

/** Global host mounted in Root and Popped so `+ Task` and `+ New subtask` work on every route and pop-out window. */
export function NewTaskHost(): JSX.Element {
  const isMobile = useSidebarIsMobile()
  const { setOpenMobile } = useSidebarActions()
  const loc = useRouterState({
    select: (s) => ({
      pathname: s.location.pathname,
      search: s.location.search as Record<string, unknown> | undefined,
    }),
  })
  const locRef = useRef(loc)
  locRef.current = loc

  const [open, setOpen] = useState(false)
  const [req, setReq] = useState<NewTaskModalDetail>({})

  useEffect(() => {
    const show = (e: Event) => {
      if (isMobile) setOpenMobile(false)
      const detail = (e as CustomEvent<NewTaskModalDetail | undefined>).detail ?? {}
      const project =
        detail.project !== undefined
          ? detail.project
          : (inferProjectFromLocation(locRef.current.pathname, locRef.current.search) ?? activeSpaceDefaultProject())
      setReq({ ...detail, project })
      setOpen(true)
    }
    window.addEventListener(NEW_TASK_EVENT, show)
    return () => window.removeEventListener(NEW_TASK_EVENT, show)
  }, [isMobile, setOpenMobile])

  return (
    <TaskModal
      mode="create"
      open={open}
      onOpenChange={setOpen}
      project={req.project ?? null}
      initialParent={req.parent ?? null}
      initialBlockedBy={req.blockedBy}
      initialState={req.state}
      onCreated={req.onCreated}
    />
  )
}

// ---------------------------------------------------------------------------
// Create mode
// ---------------------------------------------------------------------------

export interface CreateTaskFormProps {
  variant?: 'modal' | 'pane'
  project?: string | null
  initialParent?: string | null
  initialBlockedBy?: Task[]
  initialState?: 'backlog' | 'todo'
  initialItem?: string | null
  onClose: () => void
  onCreated?: (task: Task) => void
}

function CreateTaskModal({
  open,
  onOpenChange,
  project,
  initialParent,
  initialBlockedBy,
  initialState,
  initialItem,
  onCreated,
}: {
  open: boolean
  onOpenChange(open: boolean): void
  project: string | null
  initialParent: string | null
  initialBlockedBy?: Task[]
  initialState?: 'backlog' | 'todo'
  initialItem: string | null
  onCreated?: (task: Task) => void
}) {
  const phone = useIsMobile()
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent showCloseButton={false} className={phone ? TASK_DIALOG_PHONE : TASK_DIALOG}>
        <DialogTitle className="sr-only">New task</DialogTitle>
        <DialogDescription className="sr-only">Create a new task with optional parent, dependencies, and attachments.</DialogDescription>
        <CreateTaskForm
          variant="modal"
          project={project}
          initialParent={initialParent}
          initialBlockedBy={initialBlockedBy}
          initialState={initialState}
          initialItem={initialItem}
          onClose={() => onOpenChange(false)}
          onCreated={onCreated}
        />
      </DialogContent>
    </Dialog>
  )
}

/** Shared New Task form used inside both `CreateTaskModal` (`variant="modal"`) and the `new-task` tile (`variant="pane"`). */
export function CreateTaskForm({
  variant = 'modal',
  project: propProject = null,
  initialParent = null,
  initialBlockedBy,
  initialState,
  initialItem = null,
  onClose,
  onCreated,
}: CreateTaskFormProps): JSX.Element {
  const api = useApi()
  const activeLens = useActiveLens()
  const archivedProjects = useArchivedProjectNames()
  const agents = useAgents()
  const mesh = useMesh()
  const allTasks = useTasks()
  const invalidate = useInvalidateTasks()
  const titleRef = useRef<HTMLInputElement>(null)
  const formRoot = useRef<HTMLDivElement>(null)
  const resolvedDefaultProject =
    propProject ??
    resolveDefaultProject(activeLens, {
      lastProject: lastProject(activeLens.id),
      archivedProjects,
    })

  const [title, setTitle] = useState('')
  const [brief, setBrief] = useState('')
  const [doneWhen, setDoneWhen] = useState('')
  const [showDoneWhen, setShowDoneWhen] = useState(false)
  const [project, setProject] = useState<string | null>(resolvedDefaultProject)
  const [parentId, setParentId] = useState<string | null>(initialParent)
  const [children, setChildren] = useState<Task[]>([])
  const [accent, setAccent] = useState<AccentKey | null>(null)
  const [state, setState] = useState<'backlog' | 'todo'>(initialState ?? 'backlog')
  const [priority, setPriority] = useState<Priority>('medium')
  const [owner, setOwner] = useState(ownerText(USER))
  const [reviewer, setReviewer] = useState<string | null>(null)
  const [where, setWhere] = useState('')
  const [harness, setHarness] = useState('')
  const [blockedBy, setBlockedBy] = useState<Task[]>(initialBlockedBy ?? [])
  const [blocks, setBlocks] = useState<Task[]>([])
  const [attachments, setAttachments] = useState<AttachRef[]>([])
  const [uploading, setUploading] = useState(false)
  const [createAnother, setCreateAnother] = useState(false)
  const [pickingParent, setPickingParent] = useState(false)
  const [pickingChild, setPickingChild] = useState(false)
  const phone = useIsMobile()
  const coarse = usePointerCoarse()
  const [moreOpen, setMoreOpen] = useState(() => (initialBlockedBy?.length ?? 0) > 0)

  // Sync caller-provided defaults whenever project/parent/initial props change.
  useEffect(() => {
    setProject(resolvedDefaultProject)
    setParentId(initialParent)
    setBlockedBy(initialBlockedBy ?? [])
    setState(initialState ?? 'backlog')
  }, [resolvedDefaultProject, initialParent, initialBlockedBy, initialState])

  const effectiveReviewer = reviewer ?? ownerText(defaultReviewer(parseOwner(owner), agents.data ?? []))
  const parentTask = parentId ? (allTasks.data ?? []).find((t) => t.id === parentId) : undefined

  const resetForm = (preserveContext: boolean) => {
    setTitle('')
    setBrief('')
    setDoneWhen('')
    setShowDoneWhen(false)
    setAttachments([])
    setBlockedBy([])
    setBlocks([])
    setChildren([])
    if (!preserveContext) {
      setProject(resolvedDefaultProject)
      setParentId(initialParent)
      setAccent(null)
      setState(initialState ?? 'backlog')
      setPriority('medium')
      setOwner(ownerText(USER))
      setReviewer(null)
      setWhere('')
      setHarness('')
      setCreateAnother(false)
    }
  }

  const create = useMutation({
    mutationFn: async (targetState: 'backlog' | 'todo') => {
      const t = await api.task_create({
        state: targetState,
        title: title.trim(),
        brief,
        done_when: doneWhen.trim() || null,
        priority,
        owner: parseOwner(owner),
        reviewer: parseOwner(effectiveReviewer),
        parent: parentId ?? null,
        project: project?.trim() || null,
        ...(initialItem ? { item: initialItem } : {}),
        where: where || null,
        harness: harness || null,
        external: [],
        attachments,
        blockers: blockedBy.map((b) => b.id),
        accent,
      })
      for (const b of blocks) {
        await api.task_update(b.id, { blockers: [...new Set([...b.blockers, t.id])] })
      }
      for (const c of children) {
        await api.task_update(c.id, { parent: t.id })
      }
      return t
    },
    onSuccess: (t) => {
      toast(`Created ${t.title}`)
      onCreated?.(t)
      if (createAnother) {
        resetForm(true)
        requestAnimationFrame(() => titleRef.current?.focus())
      } else {
        resetForm(false)
        onClose()
      }
    },
    onError: (e) => toast.error(errorText(e)),
    onSettled: () => {
      invalidate()
    },
  })

  const canSubmit = !create.isPending && !uploading && title.trim().length > 0

  const submitPrimary = () => {
    if (!canSubmit) return
    create.mutate('todo')
  }

  const onFormKeyDown = (e: KeyboardEvent) => {
    if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
      e.preventDefault()
      if (canSubmit) create.mutate(state === 'backlog' ? 'todo' : state)
    }
  }

  const accentBg = accent ? accentColor(accent) : null

  const field = phone ? 'text-base' : 'text-[13px]'

  const parentBadge = parentId ? (
    <Badge variant="secondary" className="h-7 max-w-[200px] gap-1 pr-1 text-xs font-normal">
      <CornerLeftUp className="size-3 shrink-0 text-fg-tertiary" aria-hidden />
      <span className="truncate">{parentTask?.title ?? `task ${shortId(parentId)}`}</span>
      <button type="button" aria-label="Clear parent" className="rounded-full p-0.5 hover:bg-layer-2" onClick={() => setParentId(null)}>
        <X className="size-3" />
      </button>
    </Badge>
  ) : null

  const doneWhenBlock =
    showDoneWhen || doneWhen ? (
      <div className="flex flex-col gap-1.5">
        <div className="flex items-center justify-between">
          <Label htmlFor="tm-done-when" className="text-xs font-medium text-fg-secondary">
            Done when <span className="font-normal text-fg-tertiary">· acceptance criteria</span>
          </Label>
          {!doneWhen && (
            <button type="button" className="text-xs text-fg-tertiary hover:text-foreground" onClick={() => setShowDoneWhen(false)}>
              Hide
            </button>
          )}
        </div>
        <Textarea
          id="tm-done-when"
          rows={2}
          placeholder="What must be true to close this task…"
          value={doneWhen}
          onChange={(e) => setDoneWhen(e.target.value)}
          className={field}
        />
      </div>
    ) : (
      <div>
        <Button type="button" variant="ghost" size="xs" className="px-1.5 text-xs text-fg-secondary" onClick={() => setShowDoneWhen(true)}>
          <Plus className="size-3" /> Add acceptance criteria (Done when)
        </Button>
      </div>
    )

  const attachmentsBlock = (
    <div className="flex flex-col gap-1.5">
      <span className="text-xs font-medium text-fg-secondary">Attachments</span>
      <AttachmentsEditor
        value={attachments}
        onChange={setAttachments}
        disabled={create.isPending}
        onBusyChange={setUploading}
        pasteRoot={formRoot}
      />
    </div>
  )

  const stateField = (
    <Field phone={phone} label="State">
      <Select value={state} onValueChange={(v) => setState(v as 'backlog' | 'todo')}>
        <SelectTrigger size="sm" aria-label="Initial state" className={phone ? ROW_TRIGGER : 'h-7 w-[108px] text-xs'}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent position={phone ? 'popper' : undefined}>
          <SelectItem value="backlog">
            <span aria-hidden className="size-2 rounded-full" style={{ background: STATE_TONE.backlog }} />
            backlog
          </SelectItem>
          <SelectItem value="todo">
            <span aria-hidden className="size-2 rounded-full" style={{ background: STATE_TONE.todo }} />
            todo
          </SelectItem>
        </SelectContent>
      </Select>
    </Field>
  )

  const priorityField = (
    <Field phone={phone} label="Priority">
      <Select value={priority} onValueChange={(v) => setPriority(v as Priority)}>
        <SelectTrigger size="sm" aria-label="Priority" className={phone ? ROW_TRIGGER : 'h-7 w-[104px] text-xs'}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent position={phone ? 'popper' : undefined}>
          {PRIORITIES.map((p) => (
            <SelectItem key={p} value={p}>
              {p}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </Field>
  )

  const ownerField = (
    <Field phone={phone} label="Owner">
      <OwnerSelect
        id="tm-owner"
        value={owner}
        agents={agents.data ?? []}
        onChange={setOwner}
        popper={phone}
        className={phone ? ROW_TRIGGER : 'h-7 w-[132px] text-xs'}
      />
    </Field>
  )

  const reviewerField = (
    <Field phone={phone} label="Reviewer" hint={reviewer === null ? "owner's mgr" : undefined}>
      <OwnerSelect
        id="tm-reviewer"
        value={effectiveReviewer}
        agents={agents.data ?? []}
        onChange={setReviewer}
        popper={phone}
        className={phone ? ROW_TRIGGER : 'h-7 w-[132px] text-xs'}
      />
    </Field>
  )

  const whereField = (
    <NativeField phone={phone} label="Where" id="tm-where" value={where} onChange={setWhere}>
      <WhereOptions mesh={mesh.data} />
    </NativeField>
  )

  const harnessField = (
    <NativeField phone={phone} label="Harness" id="tm-harness" value={harness} onChange={setHarness}>
      <HarnessOptions />
    </NativeField>
  )

  const relationships = (
    <div className={cn('grid gap-4 border-t border-border-subtle pt-3', !phone && 'sm:grid-cols-2')}>
      <div className="flex flex-col gap-3">
        <SectionLabel label="Parent" />
        <div className="flex flex-wrap items-center gap-1.5">
          {parentId && (
            <Badge variant="secondary" className="max-w-full gap-1 pr-1">
              <span className="truncate">{parentTask?.title ?? `task ${shortId(parentId)}`}</span>
              <button type="button" aria-label="Remove parent" className="rounded-full hover:bg-layer-2" onClick={() => setParentId(null)}>
                <X className="size-3" />
              </button>
            </Badge>
          )}
          <Button type="button" variant="outline" size="xs" onClick={() => setPickingParent(true)}>
            {parentId ? 'Change parent…' : 'Set parent…'}
          </Button>
          {pickingParent && (
            <TaskPicker
              open
              onOpenChange={setPickingParent}
              title="Parent task"
              project={null}
              states={PARENT_STATES}
              exclude={[...children.map((c) => c.id), ...(parentId ? [parentId] : [])]}
              onPick={(p) => setParentId(p.id)}
            />
          )}
        </div>

        <SectionLabel label={`Children${children.length ? ` ${children.length}` : ''}`} />
        <div className="flex flex-wrap items-center gap-1.5">
          {children.map((c) => (
            <Badge key={c.id} variant="secondary" className="max-w-full gap-1 pr-1">
              <span className="truncate">{c.title}</span>
              <span className="font-mono text-fg-tertiary">{c.key ?? shortId(c.id)}</span>
              <button
                type="button"
                aria-label={`Remove child ${c.title}`}
                className="rounded-full hover:bg-layer-2"
                onClick={() => setChildren((l) => l.filter((x) => x.id !== c.id))}
              >
                <X className="size-3" />
              </button>
            </Badge>
          ))}
          <Button type="button" variant="outline" size="xs" onClick={() => setPickingChild(true)}>
            <Plus className="size-3" /> Add child…
          </Button>
          {pickingChild && (
            <TaskPicker
              open
              onOpenChange={setPickingChild}
              title="Add child task"
              project={null}
              states={PARENT_STATES}
              exclude={[...(parentId ? [parentId] : []), ...children.map((c) => c.id)]}
              onPick={(c) => setChildren((l) => (l.some((x) => x.id === c.id) ? l : [...l, c]))}
            />
          )}
        </div>
      </div>

      <div className="flex flex-col gap-3">
        <SectionLabel label={`Blocked by${blockedBy.length ? ` ${blockedBy.length}` : ''}`} hint="waits on" />
        <TaskChips
          title="Blocked by"
          tasks={blockedBy}
          project={project}
          exclude={blocks.map((b) => b.id)}
          disabled={create.isPending}
          onAdd={(t) => setBlockedBy((l) => (l.some((x) => x.id === t.id) ? l : [...l, t]))}
          onRemove={(t) => setBlockedBy((l) => l.filter((x) => x.id !== t.id))}
        />

        <SectionLabel label={`Blocks${blocks.length ? ` ${blocks.length}` : ''}`} hint="waits on this" />
        <TaskChips
          title="Blocks"
          tasks={blocks}
          project={project}
          exclude={blockedBy.map((b) => b.id)}
          disabled={create.isPending}
          onAdd={(t) => setBlocks((l) => (l.some((x) => x.id === t.id) ? l : [...l, t]))}
          onRemove={(t) => setBlocks((l) => l.filter((x) => x.id !== t.id))}
        />
      </div>
    </div>
  )

  const createAnotherToggle = (
    <label
      className={cn(
        'flex cursor-pointer items-center gap-1.5 text-fg-secondary select-none',
        phone ? 'min-h-11 gap-3 rounded-lg border border-border-subtle bg-layer-1/60 px-3 text-sm' : 'text-xs',
      )}
    >
      <input
        type="checkbox"
        checked={createAnother}
        onChange={(e) => setCreateAnother(e.target.checked)}
        className={cn('rounded border-border-subtle accent-primary', phone ? 'size-5' : 'size-3.5')}
      />
      Create another
    </label>
  )

  return (
    <TouchRowsProvider value={phone}>
    <div
      ref={formRoot}
      className={cn('flex min-h-0 flex-1 flex-col overflow-hidden', phone && PHONE_TOUCH)}
      onKeyDown={onFormKeyDown}
    >
      {accentBg && <div className="h-1 w-full shrink-0" style={{ background: accentBg }} aria-hidden />}

      {/* Header */}
      {phone ? (
        <header className="flex min-h-14 shrink-0 items-center gap-2 border-b border-border-subtle pr-2 pl-4">
          <span className="min-w-0 flex-1 truncate text-base font-semibold">New task</span>
          {variant !== 'pane' && (
            <Button type="button" variant="ghost" size="icon-sm" aria-label="Close" className="text-fg-secondary" onClick={onClose}>
              <X className="size-5" />
            </Button>
          )}
        </header>
      ) : (
        <header className="flex shrink-0 flex-wrap items-center gap-2 border-b border-border-subtle px-4 py-2.5">
          <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
            <ProjectCombobox
              id="tm-project"
              value={project}
              onChange={setProject}
              className="h-7 w-auto max-w-[190px] min-w-[124px] px-2 text-xs"
            />
            {parentBadge}
          </div>
          <div className="ml-auto flex items-center gap-2">
            <AccentSwatches value={accent} onChange={setAccent} disabled={create.isPending} />
            {variant !== 'pane' && (
              <Button type="button" variant="ghost" size="icon-sm" aria-label="Close" className="text-fg-secondary" onClick={onClose}>
                <X className="size-4" />
              </Button>
            )}
          </div>
        </header>
      )}

      {/* Scrollable body */}
      <div className={cn('flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto overscroll-contain px-5 py-4 max-md:px-4', SCROLL_CHILDREN)}>
        <input
          ref={titleRef}
          autoFocus={!(phone || coarse)}
          type="text"
          aria-label="Task title"
          placeholder="Task title"
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          className={cn('w-full bg-transparent text-base font-semibold tracking-tight text-foreground placeholder:text-fg-tertiary focus:outline-none', phone && 'min-h-11')}
        />

        <Textarea
          aria-label="Brief"
          rows={4}
          placeholder="Brief (Markdown) — context, constraints, links…"
          value={brief}
          onChange={(e) => setBrief(e.target.value)}
          className={cn('min-h-[96px] resize-y', field)}
        />

        {phone ? (
          <>
            <div className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1/60">
              <Field phone label="Project">
                <ProjectCombobox id="tm-project" value={project} onChange={setProject} row className={ROW_TRIGGER} />
              </Field>
              {stateField}
              {priorityField}
              {parentId && (
                <Field phone label="Parent">
                  <span className="min-w-0 truncate text-sm">{parentTask?.title ?? `task ${shortId(parentId)}`}</span>
                  <button type="button" aria-label="Clear parent" className="relative z-10 grid place-items-center rounded-full" onClick={() => setParentId(null)}>
                    <X className="size-4" />
                  </button>
                </Field>
              )}
            </div>

            <MoreOptions open={moreOpen} onToggle={() => setMoreOpen((o) => !o)}>
              <div className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1/60">
                {ownerField}
                {reviewerField}
                {whereField}
                {harnessField}
              </div>
              <AccentRow>
                <AccentSwatches value={accent} onChange={setAccent} disabled={create.isPending} />
              </AccentRow>
              {doneWhenBlock}
              {attachmentsBlock}
              {relationships}
              {createAnotherToggle}
            </MoreOptions>
          </>
        ) : (
          <>
            {doneWhenBlock}
            {attachmentsBlock}

            {/* Compact 1-click property pill strip */}
            <div className="flex flex-wrap items-center gap-2 rounded-lg border border-border-subtle bg-layer-1/60 p-2.5 text-xs">
              {stateField}
              {priorityField}
              {ownerField}
              {reviewerField}
              {whereField}
              {harnessField}
            </div>

            {/* 2-column Relationships grid */}
            {relationships}
          </>
        )}
      </div>

      {/* An agent owner is woken by Create & start (a board wake), which the master switch holds; a task you own wakes nobody. */}
      {parseOwner(owner).type === 'agent' && (
        <div className={cn('shrink-0 pt-2', phone ? 'px-4' : 'px-5')}>
          <PauseAllBanner />
        </div>
      )}

      {/* Footer */}
      {phone ? (
        <footer className="flex shrink-0 gap-2 border-t border-border-subtle bg-layer-1/40 px-4 pt-3 pb-3">
          <Button type="button" variant="outline" className="h-11 flex-1 text-sm" disabled={!canSubmit} onClick={() => create.mutate('backlog')}>
            Create in backlog
          </Button>
          <Button
            type="button"
            className="h-11 flex-1 text-sm"
            disabled={!canSubmit}
            title={uploading ? 'Waiting for uploads to finish' : undefined}
            onClick={submitPrimary}
          >
            Create &amp; start
          </Button>
        </footer>
      ) : (
        <footer className="flex shrink-0 flex-wrap items-center gap-2 border-t border-border-subtle bg-layer-1/40 px-5 py-3">
          {createAnotherToggle}
          <div className="ml-auto flex flex-wrap items-center gap-2">
            <Button type="button" variant="ghost" size="sm" onClick={onClose}>
              Cancel
            </Button>
            <Button type="button" variant="outline" size="sm" disabled={!canSubmit} onClick={() => create.mutate('backlog')}>
              Create in backlog
            </Button>
            <Button
              type="button"
              size="sm"
              disabled={!canSubmit}
              title={uploading ? 'Waiting for uploads to finish' : undefined}
              onClick={submitPrimary}
            >
              Create &amp; start
              <kbd className="ml-1 rounded bg-primary-foreground/15 px-1 font-sans text-[10px] opacity-80">⌘↵</kbd>
            </Button>
          </div>
        </footer>
      )}
    </div>
    </TouchRowsProvider>
  )
}

// ---------------------------------------------------------------------------
// Edit mode
// ---------------------------------------------------------------------------

/** Text field draft with conflict detection when the task changes elsewhere while typing. */
function useDraft(value: string, save: (v: string, settled: () => void) => void) {
  const [draft, setDraft] = useState<string | null>(null)
  const [pending, setPending] = useState<string | null>(null)
  const [base, setBase] = useState<{ value: string; pending: string | null }>({ value, pending: null })
  const [conflict, setConflict] = useState(false)

  useEffect(() => {
    if (pending !== null && value === pending) setPending(null)
  }, [value, pending])

  const commit = (v: string) => {
    setDraft(null)
    setConflict(false)
    setPending(v)
    save(v, () => setPending(null))
  }

  return {
    conflict,
    keepMine: () => draft !== null && commit(draft),
    takeTheirs: () => {
      setDraft(null)
      setConflict(false)
    },
    field: {
      value: draft ?? pending ?? value,
      onChange: (e: { target: { value: string } }) => setDraft(e.target.value),
      onFocus: () => {
        if (draft === null) setBase({ value, pending })
      },
      onBlur: () => {
        if (draft === null || conflict) return
        if (draft === (base.pending ?? base.value)) return setDraft(null)
        if (value !== base.value && value !== base.pending) return setConflict(true)
        commit(draft)
      },
    },
  }
}

function ConflictBanner({ draft }: { draft: { conflict: boolean; keepMine(): void; takeTheirs(): void } }) {
  if (!draft.conflict) return null
  return (
    <div role="status" className="flex flex-wrap items-center gap-2 text-xs text-warning">
      Changed elsewhere while you typed — not saved.
      <Button type="button" size="xs" variant="outline" onClick={draft.keepMine}>
        Save mine
      </Button>
      <Button type="button" size="xs" variant="ghost" onClick={draft.takeTheirs}>
        Use theirs
      </Button>
    </div>
  )
}

function EditTaskModal({
  taskId,
  open,
  onOpenChange,
  onSelectTask,
}: {
  taskId: string | null
  open: boolean
  onOpenChange(open: boolean): void
  onSelectTask?: (id: string) => void
}) {
  const navigate = useNavigate()
  const task = useTask(taskId ?? '', open && !!taskId)
  const allTasks = useTasks()
  const t = task.data ?? (taskId ? (allTasks.data ?? []).find((x) => x.id === taskId) : undefined)

  const handleSelect = (id: string) => {
    if (onSelectTask) {
      onSelectTask(id)
    } else {
      onOpenChange(false)
      void navigate({ to: '/tasks/$id', params: { id } })
    }
  }

  const accentBg = t && isAccent(t.accent) ? accentColor(t.accent) : null

  const phone = useIsMobile()

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent showCloseButton={false} className={phone ? TASK_DIALOG_PHONE : TASK_DIALOG}>
        <DialogTitle className="sr-only">{t ? `Edit task: ${t.title}` : 'Edit task'}</DialogTitle>
        <DialogDescription className="sr-only">Edit task details, attachments, hierarchy, and dependencies.</DialogDescription>
        {accentBg && <div className="h-1 w-full shrink-0" style={{ background: accentBg }} aria-hidden />}

        {!t && task.isLoading && (
          <div className="space-y-3 p-5">
            <Skeleton className="h-7 w-2/3" />
            <Skeleton className="h-24 w-full" />
          </div>
        )}
        {!t && task.isError && (
          <div className="flex items-center justify-between p-5">
            <p className="text-sm text-fg-tertiary">{task.error.message}</p>
            <Button type="button" variant="ghost" size="icon-sm" aria-label="Close" onClick={() => onOpenChange(false)}>
              <X className="size-4" />
            </Button>
          </div>
        )}
        {t && (
          <EditTaskBody
            key={t.id}
            task={t}
            all={allTasks.data ?? []}
            onSelect={handleSelect}
            onClose={() => onOpenChange(false)}
          />
        )}
      </DialogContent>
    </Dialog>
  )
}

function EditTaskBody({
  task: t,
  all,
  onSelect,
  onClose,
}: {
  task: Task
  all: readonly Task[]
  onSelect(id: string): void
  onClose(): void
}) {
  const api = useApi()
  const agents = useAgents()
  const mesh = useMesh()
  const invalidate = useInvalidateTasks()
  const patch = useTaskUpdate(t.id)
  const move = useMoveTask()
  const close = useCloseDone()
  const [closing, setClosing] = useState(false)
  const [uploading, setUploading] = useState(false)
  const body = useRef<HTMLDivElement>(null)
  const phone = useIsMobile()
  const [moreOpen, setMoreOpen] = useState(false)

  const patchOther = useMutation({
    mutationFn: ({ id, blockers }: { id: string; blockers: string[] }) => api.task_update(id, { blockers }),
    onSuccess: () => invalidate(t.id),
    onError: (e) => toast.error(errorText(e)),
  })

  const busy = patch.isPending || move.isPending || close.isPending || patchOther.isPending

  const title = useDraft(t.title, (v, settled) => (v.trim() ? patch.mutate({ title: v.trim() }, { onSettled: settled }) : settled()))
  const brief = useDraft(t.brief, (v, settled) => patch.mutate({ brief: v }, { onSettled: settled }))
  const doneWhen = useDraft(t.done_when ?? '', (v, settled) => patch.mutate({ done_when: v.trim() || null }, { onSettled: settled }))

  const byId = new Map(all.map((x) => [x.id, x]))
  const taskBlockerIds = t.blockers.filter((raw) => parseBlocker(raw).kind === 'task')
  const otherBlockers = t.blockers.filter((raw) => parseBlocker(raw).kind !== 'task')
  const blockedByTasks = taskBlockerIds.map((id) => byId.get(id)).filter((x): x is Task => x !== undefined)
  const blocksTasks = t.blocks.map((id) => byId.get(id)).filter((x): x is Task => x !== undefined)

  const effectiveReviewer = t.reviewer ? ownerText(t.reviewer) : ownerText(defaultReviewer(t.owner, agents.data ?? []))
  const hasCriteria = !!t.done_when?.trim()

  const setState = (s: TaskState) => {
    if (s === t.state) return
    if (s === 'done') return setClosing(true)
    setClosing(false)
    move.mutate({ id: t.id, state: s })
  }

  const field = phone ? 'text-base' : 'text-[13px]'

  const stateField = (
    <Field phone={phone} label="State">
      <Select value={t.state} onValueChange={(v) => setState(v as TaskState)} disabled={busy}>
        <SelectTrigger size="sm" aria-label="State" className={phone ? ROW_TRIGGER : 'h-7 w-[112px] text-xs'}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent position={phone ? 'popper' : undefined}>
          {STATES.map((s) => (
            <SelectItem key={s} value={s}>
              <span aria-hidden className="size-2 rounded-full" style={{ background: STATE_TONE[s] }} />
              {s}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </Field>
  )

  const priorityField = (
    <Field phone={phone} label="Priority">
      <Select value={t.priority} onValueChange={(v) => patch.mutate({ priority: v as Priority })} disabled={busy}>
        <SelectTrigger size="sm" aria-label="Priority" className={phone ? ROW_TRIGGER : 'h-7 w-[104px] text-xs'}>
          <SelectValue />
        </SelectTrigger>
        <SelectContent position={phone ? 'popper' : undefined}>
          {PRIORITIES.map((p) => (
            <SelectItem key={p} value={p}>
              {p}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </Field>
  )

  const ownerField = (
    <Field phone={phone} label="Owner">
      <OwnerSelect
        id="tme-owner"
        value={ownerText(t.owner)}
        agents={agents.data ?? []}
        onChange={(v) => patch.mutate({ owner: parseOwner(v) })}
        popper={phone}
        className={phone ? ROW_TRIGGER : 'h-7 w-[132px] text-xs'}
      />
    </Field>
  )

  const reviewerField = (
    <Field phone={phone} label="Reviewer" hint={t.reviewer === null ? "owner's mgr" : undefined}>
      <OwnerSelect
        id="tme-reviewer"
        value={effectiveReviewer}
        agents={agents.data ?? []}
        onChange={(v) => patch.mutate({ reviewer: parseOwner(v) })}
        popper={phone}
        className={phone ? ROW_TRIGGER : 'h-7 w-[132px] text-xs'}
      />
    </Field>
  )

  const projectField = (
    <Field phone={phone} label="Project">
      <ProjectCombobox
        id="tme-project"
        value={t.project}
        onChange={(v) => v !== t.project && patch.mutate({ project: v?.trim() || null })}
        row={phone}
        className={phone ? ROW_TRIGGER : 'h-7 w-[144px] px-2 text-xs'}
      />
    </Field>
  )

  const whereField = (
    <NativeField
      phone={phone}
      label="Where"
      id="tme-where"
      disabled={busy}
      value={t.where ?? ''}
      onChange={(v) => patch.mutate({ where: v || null })}
    >
      <WhereOptions mesh={mesh.data} />
    </NativeField>
  )

  const harnessField = (
    <NativeField
      phone={phone}
      label="Harness"
      id="tme-harness"
      disabled={busy}
      value={t.harness ?? ''}
      onChange={(v) => patch.mutate({ harness: v || null })}
    >
      <HarnessOptions />
    </NativeField>
  )

  const closingBlock = closing && (
    <div role="group" aria-label="Close as done" className="flex flex-col gap-2 rounded-lg border border-success-border bg-success-bg p-3">
      <p className="text-[13px]">Close as done — why?</p>
      <div className="flex flex-wrap gap-2">
        <Button
          type="button"
          size="sm"
          disabled={busy || !hasCriteria}
          title={hasCriteria ? (t.done_when ?? undefined) : 'No done-when criteria stated'}
          onClick={() => close.mutate({ id: t.id, because: { type: 'criteria_met' } }, { onSuccess: () => setClosing(false) })}
        >
          Criteria met
        </Button>
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={() => close.mutate({ id: t.id, because: { type: 'intent_met' } }, { onSuccess: () => setClosing(false) })}
        >
          Done
        </Button>
        <Button type="button" size="sm" variant="ghost" onClick={() => setClosing(false)}>
          Keep open
        </Button>
      </div>
    </div>
  )

  const briefBlock = (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor="tme-brief" className="text-xs font-medium text-fg-secondary">
        Brief <span className="font-normal text-fg-tertiary">· markdown</span>
      </Label>
      <Textarea id="tme-brief" rows={5} placeholder="Context, constraints, links…" className={field} {...brief.field} />
      <ConflictBanner draft={brief} />
    </div>
  )

  const doneWhenBlock = (
    <div className="flex flex-col gap-1.5">
      <Label htmlFor="tme-done-when" className="text-xs font-medium text-fg-secondary">
        Done when <span className="font-normal text-fg-tertiary">· acceptance criteria</span>
      </Label>
      <Textarea
        id="tme-done-when"
        rows={2}
        placeholder="What must be true to close this task…"
        className={field}
        {...doneWhen.field}
      />
      <ConflictBanner draft={doneWhen} />
    </div>
  )

  const attachmentsBlock = (
    <div className="flex flex-col gap-1.5">
      <span className="text-xs font-medium text-fg-secondary">
        Attachments{t.attachments.length > 0 ? ` ${t.attachments.length}` : ''}
      </span>
      <AttachmentsEditor
        value={t.attachments}
        onChange={(next) => patch.mutate({ attachments: next })}
        disabled={patch.isPending}
        onBusyChange={setUploading}
        pasteRoot={body}
      />
    </div>
  )

  const relationships = (
    <div className={cn('grid gap-4 border-t border-border-subtle pt-3', !phone && 'sm:grid-cols-2')}>
      <div className="flex flex-col gap-3">
        <SectionLabel label="Parent" />
        <ParentField task={t} onOpen={onSelect} />

        <SectionLabel label="Children" />
        <ChildrenList task={t} onOpen={onSelect} />
      </div>

      <div className="flex flex-col gap-3">
        <SectionLabel label={`Blocked by ${t.blockers.length}`} />
        <TaskChips
          title="Blocked by"
          tasks={blockedByTasks}
          project={t.project}
          exclude={[t.id, ...t.blocks, ...dependentsOf(all, t.id)]}
          disabled={busy}
          onOpen={onSelect}
          onAdd={(b) => patch.mutate((latest) => ({ blockers: [...new Set([...(latest ?? t).blockers, b.id])] }))}
          onRemove={(b) => patch.mutate((latest) => ({ blockers: (latest ?? t).blockers.filter((x) => x !== b.id) }))}
        />
        {otherBlockers.length > 0 && (
          <div className="flex flex-wrap gap-1.5">
            {otherBlockers.map((raw) => (
              <Badge key={raw} variant="outline" className="max-w-full gap-1 pr-1 font-mono text-xs text-fg-secondary">
                <span className="truncate">{raw}</span>
                <button
                  type="button"
                  aria-label={`Remove blocker ${raw}`}
                  disabled={busy}
                  className="rounded-full hover:bg-layer-2"
                  onClick={() => patch.mutate((latest) => ({ blockers: (latest ?? t).blockers.filter((x) => x !== raw) }))}
                >
                  <X className="size-3" />
                </button>
              </Badge>
            ))}
          </div>
        )}

        <SectionLabel label={`Blocks ${t.blocks.length}`} />
        <TaskChips
          title="Blocks"
          tasks={blocksTasks}
          project={t.project}
          exclude={[t.id, ...taskBlockerIds, ...blockersOf(all, t.id)]}
          disabled={busy}
          onOpen={onSelect}
          onAdd={(target) => patchOther.mutate({ id: target.id, blockers: [...new Set([...target.blockers, t.id])] })}
          onRemove={(target) => patchOther.mutate({ id: target.id, blockers: target.blockers.filter((x) => x !== t.id) })}
        />
      </div>
    </div>
  )

  return (
    <TouchRowsProvider value={phone}>
    <div className={cn('flex min-h-0 flex-1 flex-col overflow-hidden', phone && PHONE_TOUCH)}>
      {/* Header */}
      <header className={cn('flex shrink-0 flex-wrap items-center gap-2 border-b border-border-subtle px-4 py-2.5', phone && 'min-h-14 pr-2')}>
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
          <ParentBreadcrumb task={t} onOpen={onSelect} />
          {t.key ? (
            <button
              type="button"
              data-slot="task-key"
              title={`Copy ${t.key}`}
              aria-label={`Copy task key ${t.key}`}
              onClick={() => {
                void navigator.clipboard?.writeText(t.key!)
                toast(`Copied ${t.key}`)
              }}
              className="inline-flex shrink-0 items-center gap-1 rounded-md border border-border-subtle bg-layer-2 px-1.5 py-0.5 font-mono text-xs font-medium text-fg-secondary transition-colors hover:bg-layer-3 hover:text-foreground pointer-coarse:min-h-11 pointer-coarse:px-2.5"
            >
              <span>{t.key}</span>
              <Copy className="size-3 opacity-60" aria-hidden />
            </button>
          ) : (
            <span className="font-mono text-xs text-fg-tertiary">#{shortId(t.id)}</span>
          )}
          {(busy || uploading) && <span className="text-[11px] text-fg-tertiary">{uploading ? 'Uploading…' : 'Saving…'}</span>}
        </div>
        <div className="ml-auto flex flex-wrap items-center gap-2">
          {!phone && <AccentField task={t} />}
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Copy link"
            title="Copy link"
            className="text-fg-secondary"
            onClick={() => void copyDeepLink(taskDeepLink(t.id), 'task link')}
          >
            <Link2 className="size-3.5" />
          </Button>
          {isPopout() ? (
            <Button
              type="button"
              variant="ghost"
              size="xs"
              className="text-fg-secondary"
              onClick={() => void openPopout({ kind: 'page', path: `/tasks/${encodeURIComponent(t.id)}` })}
            >
              <ExternalLink className="size-3.5" /> Open full page
            </Button>
          ) : (
            <Button asChild variant="ghost" size="xs" className="text-fg-secondary">
              <Link to="/tasks/$id" params={{ id: t.id }} onClick={onClose}>
                <ExternalLink className="size-3.5" /> Open full page
              </Link>
            </Button>
          )}
          <Button type="button" variant="ghost" size="icon-sm" aria-label="Close" className="text-fg-secondary" onClick={onClose}>
            <X className="size-4" />
          </Button>
        </div>
      </header>

      {/* Scrollable body */}
      <div
        ref={body}
        className={cn(
          'flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto overscroll-contain px-5 py-4 text-sm max-md:px-4',
          SCROLL_CHILDREN,
          phone && 'pb-4',
        )}
      >
        <div className="flex flex-col gap-1">
          <input
            type="text"
            aria-label="Task title"
            className={cn('w-full bg-transparent text-base font-semibold tracking-tight text-foreground focus:outline-none', phone && 'min-h-11')}
            {...title.field}
            onKeyDown={(e) => {
              if (e.key === 'Enter') e.currentTarget.blur()
            }}
          />
          <ConflictBanner draft={title} />
        </div>

        {phone ? (
          <>
            {briefBlock}
            <div className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1/60">
              {projectField}
              {stateField}
              {priorityField}
            </div>
            {closingBlock}
            <TaskCostBlock task={t} />
            <MoreOptions open={moreOpen} onToggle={() => setMoreOpen((o) => !o)}>
              <div className="divide-y divide-border-subtle overflow-hidden rounded-lg border border-border-subtle bg-layer-1/60">
                {ownerField}
                {reviewerField}
                {whereField}
                {harnessField}
              </div>
              <AccentRow>
                <AccentField task={t} />
              </AccentRow>
              {doneWhenBlock}
              {attachmentsBlock}
              {relationships}
            </MoreOptions>
          </>
        ) : (
          <>
            {/* Compact property pill strip */}
            <div className="flex flex-wrap items-center gap-2 rounded-lg border border-border-subtle bg-layer-1/60 p-2.5 text-xs">
              {stateField}
              {priorityField}
              {ownerField}
              {reviewerField}
              {projectField}
              {whereField}
              {harnessField}
            </div>
            {closingBlock}
            <TaskCostBlock task={t} />
            {briefBlock}
            {doneWhenBlock}
            {attachmentsBlock}
            {relationships}
          </>
        )}
      </div>
    </div>
    </TouchRowsProvider>
  )
}

/** One property: the compact labelled pill of the desktop strip, or a full-width 44 px row (label left, value right) on a phone. */
function Field({ phone, label, hint, children }: { phone: boolean; label: string; hint?: string; children: ReactNode }) {
  if (!phone) return <PropPill label={label} hint={hint}>{children}</PropPill>
  return (
    <div className="relative flex min-h-11 items-center gap-3 px-3">
      <span className="shrink-0 text-sm text-fg-secondary">
        {label}
        {hint && <span className="text-fg-tertiary"> · {hint}</span>}
      </span>
      <div className="flex min-w-0 flex-1 items-center justify-end gap-2">{children}</div>
    </div>
  )
}

/** Phone: the accent swatches on a row of their own, label above in normal flow (eleven 44 px swatches wrap to several lines and must not cover it). */
function AccentRow({ children }: { children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <span className="px-1 text-sm text-fg-secondary">Accent</span>
      {children}
    </div>
  )
}

/**
 * A native `<select>` property. Phone: the select is an invisible layer over the whole row, so the OS picker opens
 * from any tap on it, and the row shows the chosen text and a chevron.
 */
function NativeField({
  phone,
  label,
  id,
  value,
  disabled,
  onChange,
  children,
}: {
  phone: boolean
  label: string
  id: string
  value: string
  disabled?: boolean
  onChange(v: string): void
  children: ReactNode
}) {
  if (!phone) {
    return (
      <PropPill label={label}>
        <select
          id={id}
          aria-label={label}
          disabled={disabled}
          className="h-7 rounded-md border border-input bg-background px-2 text-xs"
          value={value}
          onChange={(e) => onChange(e.target.value)}
        >
          {children}
        </select>
      </PropPill>
    )
  }
  return (
    <Field phone label={label}>
      <span className="min-w-0 truncate text-sm">{value || 'theuth decides'}</span>
      <ChevronDown className="size-4 shrink-0 opacity-50" aria-hidden />
      <select
        id={id}
        aria-label={label}
        disabled={disabled}
        className="absolute inset-0 h-full w-full appearance-none opacity-0"
        value={value}
        onChange={(e) => onChange(e.target.value)}
      >
        {children}
      </select>
    </Field>
  )
}

function WhereOptions({ mesh }: { mesh: Parameters<typeof nodesOf>[0] }) {
  return (
    <>
      <option value="">theuth decides</option>
      {nodesOf(mesh).map((n) => (
        <option key={n.name} value={n.name} disabled={!n.reachable}>
          {n.name}
          {n.here ? ' (this node)' : n.reachable ? '' : ' (unreachable)'}
        </option>
      ))}
    </>
  )
}

function HarnessOptions() {
  return (
    <>
      <option value="">theuth decides</option>
      {HARNESSES.map((h) => (
        <option key={h} value={h}>
          {h}
        </option>
      ))}
    </>
  )
}

/** Phone only: the secondary fields behind one 44 px disclosure row. Collapsed content stays mounted (hidden) so a paste still reaches the attachments editor. */
function MoreOptions({ open, onToggle, children }: { open: boolean; onToggle(): void; children: ReactNode }) {
  const id = useId()
  return (
    <div className="flex flex-col gap-3">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        onClick={onToggle}
        className="flex min-h-11 w-full items-center justify-between rounded-lg border border-border-subtle bg-layer-1/60 px-3 text-sm font-medium text-fg-secondary"
      >
        More options
        <ChevronDown className={cn('size-4 transition-transform', open && 'rotate-180')} aria-hidden />
      </button>
      <div id={id} hidden={!open} className={cn('flex-col gap-4', open ? 'flex' : 'hidden')}>
        {children}
      </div>
    </div>
  )
}

function PropPill({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1">
      <span className="text-[11px] font-medium text-fg-secondary">
        {label}
        {hint && <span className="font-normal text-fg-tertiary"> · {hint}</span>}
      </span>
      {children}
    </div>
  )
}

function SectionLabel({ label, hint }: { label: string; hint?: string }) {
  return (
    <h4 className="text-xs font-semibold tracking-wide text-fg-secondary uppercase">
      {label}
      {hint && <span className="font-normal tracking-normal text-fg-tertiary normal-case"> · {hint}</span>}
    </h4>
  )
}
