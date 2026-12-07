import '../../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { InsideTileProvider } from '@/components/tiles/tile-context'
import { SidebarProvider } from '@/components/ui/sidebar'
import type { Task } from '@/rpc/bindings/method.roster.output'

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
  taskCreate: vi.fn(),
  taskUpdate: vi.fn(),
  docDelete: vi.fn(),
  docRename: vi.fn(),
  invalidateTasks: vi.fn(),
  toast: Object.assign(vi.fn(), { error: vi.fn() }),
  liveDoc: {
    status: { kind: 'live' as const },
    provider: {
      meta: { id: 'n-1', title: 'Untitled', kind: 'note' as const },
      onStatus: () => () => {},
    },
    error: null,
  } as Record<string, unknown>,
  docChangedListeners: new Set<(e: unknown) => void>(),
}))

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children?: ReactNode }) => <a>{children}</a>,
  getRouteApi: () => ({ useParams: () => ({ id: 'n-1' }), useSearch: () => ({}) }),
  useNavigate: () => mocks.navigate,
  useRouterState: () => ({ pathname: '/c/s1', search: {} }),
}))

vi.mock('@/lib/rpc', () => ({
  queryKeys: {
    notes: ['notes'],
    meeting: (id: string) => ['meeting', id],
  },
  useApi: () => ({
    task_create: mocks.taskCreate,
    task_update: mocks.taskUpdate,
    doc_delete: mocks.docDelete,
    doc_rename: mocks.docRename,
    meeting_get: vi.fn(),
    doc_snapshots: vi.fn(async () => []),
    doc_restore: vi.fn(),
  }),
}))

vi.mock('@/lib/notify', () => ({
  notify: mocks.toast,
}))

vi.mock('@/lib/popout', async (original) => ({
  ...(await original<typeof import('@/lib/popout')>()),
  canPopout: () => false,
  closePopout: vi.fn(),
  isPopout: () => false,
  isSoloPopout: () => false,
  openPopout: vi.fn(async () => {}),
}))

vi.mock('@/rpc/capabilities', () => ({
  Capability: ({ children }: { children?: ReactNode }) => <>{children}</>,
  useQuerySupport: () => false,
  useSupported: () => false,
}))

vi.mock('@/store/sessions', () => ({
  on: (_topic: string, _event: string, cb: (e: unknown) => void) => {
    mocks.docChangedListeners.add(cb)
    return () => {
      mocks.docChangedListeners.delete(cb)
    }
  },
  useSessionField: () => undefined,
}))

// TaskModal helper dependencies
vi.mock('@/components/tasks/queries', () => ({
  useAgents: () => ({ data: [] }),
  useBoardProjects: () => ['alpha', 'beta'],
  useCloseDone: () => ({ mutate: vi.fn(), isPending: false }),
  useInvalidateTasks: () => mocks.invalidateTasks,
  useMesh: () => ({ data: undefined }),
  useMoveTask: () => ({ mutate: vi.fn(), isPending: false }),
  useTask: () => ({ data: undefined, isLoading: false }),
  useTasks: () => ({ data: [] }),
  useTaskUpdate: () => ({ mutate: vi.fn(), isPending: false }),
}))

vi.mock('@/components/sidebar/ProjectStyle', () => ({
  ProjectIcon: () => null,
}))

vi.mock('@/components/tasks/Attachments', () => ({
  AttachmentsEditor: () => <div data-testid="attachments" />,
}))

vi.mock('@/components/tasks/HierarchyFields', () => ({
  AccentField: () => null,
  AccentSwatches: () => null,
  ChildrenList: () => null,
  ParentBreadcrumb: () => null,
  ParentField: () => null,
}))

vi.mock('@/components/tasks/OwnerSelect', () => ({
  OwnerSelect: ({ id, value, onChange }: { id?: string; value: string; onChange: (v: string) => void }) => (
    <input id={id} value={value} onChange={(e) => onChange(e.target.value)} />
  ),
}))

vi.mock('@/components/tasks/TaskChips', () => ({
  TaskChips: () => null,
}))

vi.mock('@/components/tasks/TaskPicker', () => ({
  TaskPicker: () => null,
}))

// NotePage heavy sub-components
vi.mock('@/components/editor/useDocument', () => ({
  useDocument: () => mocks.liveDoc,
}))

vi.mock('@/components/editor/DocumentPage', () => ({
  ownedByMeeting: (_kind: unknown, meeting: unknown) => meeting !== undefined,
  useNotebookBack: () => ({ back: undefined, chip: null }),
  Action: ({ label, onClick, disabled }: { label: string; onClick: () => void; disabled?: boolean }) => (
    <button type="button" aria-label={label} onClick={onClick} disabled={disabled}>
      {label}
    </button>
  ),
  DocumentPage: ({ title, actions, children }: { title: ReactNode; actions?: ReactNode; children?: ReactNode }) => (
    <div data-testid="document-page">
      <div data-testid="doc-title">{title}</div>
      <div data-testid="doc-actions">{actions}</div>
      {children}
    </div>
  ),
}))

vi.mock('@/components/board/BoardReader', () => ({ BoardReader: () => null }))
vi.mock('@/components/cells/NoteKernelPill', () => ({ NoteKernelPill: () => null }))
vi.mock('@/components/chat/Composer', () => ({ prefillDraft: vi.fn() }))
vi.mock('@/components/knowledge/Document', () => ({ UndoAgentAction: () => null }))
vi.mock('@/components/notes/ChatPicker', () => ({ ChatPicker: () => null }))
vi.mock('@/components/notes/ExportMenu', () => ({ ExportMenu: () => null }))
vi.mock('@/components/notes/MoveNote', () => ({ MoveNote: () => null }))
vi.mock('@/components/notes/NoteChat', () => ({ NoteChat: () => null }))
vi.mock('@/components/notes/useNotes', () => ({ useNotes: () => ({ data: [] }) }))
vi.mock('@/components/sidebar/AgentTree', () => ({ ago: () => 'now' }))
vi.mock('@/components/ui/dictation', () => ({
  DictationButton: () => null,
  MicButton: () => null,
  splitLayout: (c?: string) => [undefined, c] as const,
  useFieldDictation: () => ({ dictating: false, active: false, button: null, overlay: null }),
}))

const { CreateTaskForm } = await import('@/components/tasks/TaskModal')
const { NoteView } = await import('@/components/notes/NotePage')
const { newTaskTile } = await import('./newTask')

let cleanup = async () => {}

afterEach(async () => {
  await cleanup()
  cleanup = async () => {}
  document.body.innerHTML = ''
  mocks.docChangedListeners.clear()
  mocks.liveDoc = {
    status: { kind: 'live' },
    provider: {
      meta: { id: 'n-1', title: 'Untitled', kind: 'note' },
      onStatus: () => () => {},
    },
    error: null,
  }
  vi.clearAllMocks()
})

function makeTask(overrides: Partial<Task> = {}): Task {
  return {
    id: 't-1',
    title: 'Ship tiles',
    brief: '',
    done_when: null,
    state: 'todo',
    priority: 'medium',
    owner: { kind: 'user' },
    reviewer: { kind: 'user' },
    parent: null,
    project: 'alpha',
    where: null,
    harness: null,
    external: [],
    attachments: [],
    blockers: [],
    blocks: [],
    accent: null,
    cost: null,
    cost_flag: null,
    ...overrides,
  } as unknown as Task
}

async function render(node: ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => {
    root.render(<QueryClientProvider client={qc}>{node}</QueryClientProvider>)
  })
  cleanup = async () => {
    await act(async () => root.unmount())
    qc.clear()
  }
  return host
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
  setter.call(input, value)
  input.dispatchEvent(new Event('input', { bubbles: true }))
}

describe('CreateTaskForm (variant="pane") and newTaskTile', () => {
  test('renders without modal dialog chrome and omits the duplicate top-right Close button', async () => {
    const onClose = vi.fn()
    const host = await render(<CreateTaskForm variant="pane" project="alpha" onClose={onClose} />)

    expect(host.querySelector('[role="dialog"]')).toBeNull()
    expect(document.body.querySelector('[data-slot="dialog-content"]')).toBeNull()
    expect(host.querySelector('button[aria-label="Close"]')).toBeNull()
    expect(host.querySelector<HTMLInputElement>('input[aria-label="Task title"]')).not.toBeNull()

    const cancel = [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Cancel')
    expect(cancel).toBeDefined()
    await act(async () => {
      cancel!.click()
    })
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  test('submitting calls onCreated and onClose when Create another is unchecked', async () => {
    const created = makeTask({ id: 't-42', title: 'Write tests' })
    mocks.taskCreate.mockResolvedValueOnce(created)
    const onClose = vi.fn()
    const onCreated = vi.fn()

    const host = await render(<CreateTaskForm variant="pane" project="alpha" onClose={onClose} onCreated={onCreated} />)
    const titleInput = host.querySelector<HTMLInputElement>('input[aria-label="Task title"]')!
    await act(async () => {
      setInputValue(titleInput, 'Write tests')
    })

    const submit = [...host.querySelectorAll('button')].find((b) => b.textContent?.includes('Create & start'))!
    expect(submit.disabled).toBe(false)
    await act(async () => {
      submit.click()
      await Promise.resolve()
    })

    expect(mocks.taskCreate).toHaveBeenCalledTimes(1)
    expect(onCreated).toHaveBeenCalledWith(created)
    expect(onClose).toHaveBeenCalledTimes(1)
  })

  test('submitting with Create another checked resets the form and keeps the pane open', async () => {
    const created = makeTask({ id: 't-43', title: 'First task' })
    mocks.taskCreate.mockResolvedValueOnce(created)
    const onClose = vi.fn()
    const onCreated = vi.fn()

    const host = await render(<CreateTaskForm variant="pane" project="alpha" onClose={onClose} onCreated={onCreated} />)
    const titleInput = host.querySelector<HTMLInputElement>('input[aria-label="Task title"]')!
    const checkbox = host.querySelector<HTMLInputElement>('input[type="checkbox"]')!

    await act(async () => {
      checkbox.click()
      setInputValue(titleInput, 'First task')
    })
    expect(checkbox.checked).toBe(true)

    const submit = [...host.querySelectorAll('button')].find((b) => b.textContent?.includes('Create & start'))!
    await act(async () => {
      submit.click()
      await Promise.resolve()
    })

    expect(onCreated).toHaveBeenCalledWith(created)
    expect(onClose).not.toHaveBeenCalled()
    expect(titleInput.value).toBe('')
  })

  test('newTaskTile reports title "New task" and renders CreateTaskForm inside TileFrame', async () => {
    const close = vi.fn()
    const tile = { id: 'new-task::', kind: 'new-task', session: '', props: { project: 'alpha' } }
    expect(newTaskTile.title(tile)).toBe('New task')

    const host = await render(
      <SidebarProvider>{newTaskTile.render({ tile, first: false, close })}</SidebarProvider>,
    )
    expect(host.querySelector('[data-tile-header]')?.textContent).toContain('New task')
    expect(host.querySelector('input[aria-label="Task title"]')).not.toBeNull()
    expect(host.querySelector('button[aria-label="Close"]')).toBeNull()
    expect(host.querySelector('button[aria-label="Close pane"]')).not.toBeNull()
  })
})

describe('NoteView (embedded + isNew)', () => {
  test('selects the title input, calls onNewConsumed, and never calls outer navigate', async () => {
    const onNewConsumed = vi.fn()
    const onTitle = vi.fn()
    const selectSpy = vi.spyOn(HTMLInputElement.prototype, 'select')

    const host = await render(
      <InsideTileProvider onClose={vi.fn()} onTitle={onTitle}>
        <NoteView id="n-1" isNew embedded hidePopout onNewConsumed={onNewConsumed} />
      </InsideTileProvider>,
    )

    const titleInput = host.querySelector<HTMLInputElement>('input[aria-label="Title"]')
    expect(titleInput).not.toBeNull()
    expect(selectSpy).toHaveBeenCalledTimes(1)
    expect(onNewConsumed).toHaveBeenCalledTimes(1)
    expect(mocks.navigate).not.toHaveBeenCalled()
    expect(onTitle).toHaveBeenCalledWith('Untitled')

    selectSpy.mockRestore()
  })

  test('Delete calls onDeleted instead of navigating the outer router away', async () => {
    mocks.docDelete.mockResolvedValueOnce(undefined)
    const onDeleted = vi.fn()

    const host = await render(<NoteView id="n-1" embedded hidePopout onDeleted={onDeleted} />)
    const deleteBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Delete"]')!
    expect(deleteBtn).not.toBeNull()

    await act(async () => {
      deleteBtn.click()
      await Promise.resolve()
    })

    expect(mocks.docDelete).toHaveBeenCalledWith('n-1')
    expect(onDeleted).toHaveBeenCalledTimes(1)
    expect(mocks.navigate).not.toHaveBeenCalled()
  })

  test('Delete falls back to enclosing TileCloseCtx when embedded without explicit onDeleted', async () => {
    mocks.docDelete.mockResolvedValueOnce(undefined)
    const closeTile = vi.fn()

    const host = await render(
      <InsideTileProvider onClose={closeTile}>
        <NoteView id="n-1" embedded hidePopout />
      </InsideTileProvider>,
    )
    const deleteBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Delete"]')!

    await act(async () => {
      deleteBtn.click()
      await Promise.resolve()
    })

    expect(mocks.docDelete).toHaveBeenCalledWith('n-1')
    expect(closeTile).toHaveBeenCalledTimes(1)
    expect(mocks.navigate).not.toHaveBeenCalled()
  })
})
