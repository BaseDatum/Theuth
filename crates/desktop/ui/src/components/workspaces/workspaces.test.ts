import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { PhoneStatusLine } from '@/components/status/PhoneStatusLine'
import { WorkspaceRow } from '@/components/sidebar/Workspaces'
import { useSpacesUi } from '@/lib/lens'
import {
  hydrateWorkspaces,
  STORAGE_KEY,
  usePanes,
  WORKSPACE_LAYOUTS_V2_KEY,
  WORKSPACES_STORAGE_KEY,
} from '@/lib/panes'
import type { RpcCaller } from '@/lib/workspaces-api'
import type { Project } from '@/rpc/bindings/method.agent.output'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { ArchiveSpaceDialog } from './ArchiveSpaceDialog'
import { DeleteSpaceDialog } from './DeleteSpaceDialog'
import { SpaceArchivedBanner } from './SpaceArchivedBanner'
import { SpaceEditorDialog } from './SpaceEditorDialog'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => navigate,
  useRouterState: (opts?: { select?: (s: { location: { pathname: string } }) => unknown }) => {
    const state = { location: { pathname: '/workspace' } }
    return opts?.select ? opts.select(state) : state
  },
}))
const mobileState = vi.hoisted(() => ({ mobile: true }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => mobileState.mobile }))

const st = scope('local')
let unmount = async () => {}

async function renderEl(el: React.ReactElement) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(el))
  unmount = async () => {
    await act(async () => root.unmount())
  }
  return host
}

function makeProject(name: string): Project {
  return {
    name,
    key: null,
    description: null,
    status: 'active',
    icon: null,
    color: null,
    metadata: {},
    created_ms: null,
    implicit: false,
  }
}

beforeEach(() => {
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
  useSpacesUi.setState({ remoteArchivedSpace: null })
  st.connection.setState({
    state: 'open',
    retryAt: null,
    attempt: 0,
    info: null,
    client: { retryNow: vi.fn() } as unknown as RpcClient,
  })
  navigate.mockClear()
  mobileState.mobile = true
})

afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  useSpacesUi.setState({ remoteArchivedSpace: null })
})

test('SpaceEditorDialog shows "also in <space>" badge, toggles projects, and manages environments via RPC', async () => {
  const other = usePanes.getState().createWorkspace('Client B', { projects: ['shared'], activate: false })
  const target = usePanes.getState().createWorkspace('Client A', { projects: ['alpha'], color: 'lapis', activate: true })

  const envList = [{ env: 'dev-box', mode: 'on' }]
  const call = vi.fn(async (method: string, params: unknown[]) => {
    if (method === 'get_workspace_environments') return { environments: [...envList] }
    if (method === 'set_workspace_environments') {
      const [, env, on, mode] = params as [string, string, boolean, string | null]
      const idx = envList.findIndex((e) => e.env === env)
      if (on) {
        if (idx >= 0) envList[idx] = { env, mode: mode ?? 'on' }
        else envList.push({ env, mode: mode ?? 'on' })
      } else if (idx >= 0) {
        envList.splice(idx, 1)
      }
      return { environments: [...envList] }
    }
    if (method === 'workspace_set_projects') {
      const [id, add, remove] = params as [string, string[] | null, string[] | null]
      const current = new Set(usePanes.getState().workspaces.find((w) => w.id === id)?.projects ?? [])
      for (const a of add ?? []) current.add(a)
      for (const r of remove ?? []) current.delete(r)
      return {
        id,
        name: 'Client A',
        status: 'active',
        sort_key: 'a',
        color: 'lapis',
        icon: null,
        created_ms: 1000,
        projects: [...current].sort(),
        environments: [...envList],
      }
    }
    return {}
  })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }

  await renderEl(
    h(SpaceEditorDialog, {
      spaceId: target.id,
      open: true,
      onOpenChange: vi.fn(),
      projects: [makeProject('alpha'), makeProject('shared')],
      caller,
    }),
  )

  const editor = document.querySelector<HTMLElement>('[data-space-editor]')!
  expect(editor.textContent).toContain('Checked projects belong to this space. Uncheck to remove one.')

  const sharedOption = document.querySelector<HTMLElement>('[data-project-option="shared"]')!
  expect(sharedOption.textContent).toContain('also in Client B')
  expect(other.id).not.toBe(target.id)

  // Toggle "shared" project on.
  const sharedCheckbox = sharedOption.querySelector<HTMLInputElement>('input[type="checkbox"]')!
  await act(async () => sharedCheckbox.click())
  expect(call).toHaveBeenCalledWith('workspace_set_projects', [target.id, ['shared'], null])

  // Environments section shows dev-box and toggles mode to "available".
  const envRow = document.querySelector<HTMLElement>('[data-space-env="dev-box"]')!
  expect(envRow).not.toBeNull()
  const availBtn = [...envRow.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'Available')!
  await act(async () => availBtn.click())
  expect(call).toHaveBeenCalledWith('set_workspace_environments', [target.id, 'dev-box', true, 'available'])

  // Free-text add new environment "staging".
  const envInput = document.querySelector<HTMLInputElement>('input[aria-label="Add environment"]')!
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
    setter.call(envInput, 'staging')
    envInput.dispatchEvent(new Event('input', { bubbles: true }))
  })
  const addEnvBtn = [...document.querySelectorAll<HTMLButtonElement>('[data-space-environments] button')].find((b) =>
    b.textContent?.includes('Add'),
  )!
  await act(async () => addEnvBtn.click())
  expect(call).toHaveBeenCalledWith('set_workspace_environments', [target.id, 'staging', true, 'on'])
})

test('ArchiveSpaceDialog shows required copy, defaults projects_only_here checkboxes on, and archives checked projects', async () => {
  usePanes.getState().createWorkspace('Other', { projects: ['shared'], activate: false })
  const target = usePanes.getState().createWorkspace('Client X', { projects: ['only-a', 'only-b', 'shared'], activate: true })

  const archiveProject = vi.fn().mockResolvedValue({})
  const call = vi.fn(async (method: string) => {
    if (method === 'workspace_archive') return { projects_only_here: ['only-a', 'only-b'] }
    return {}
  })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }
  const onOpenChange = vi.fn()

  await renderEl(
    h(ArchiveSpaceDialog, {
      spaceId: target.id,
      open: true,
      onOpenChange,
      caller,
      archiveProject,
    }),
  )

  const dialog = document.querySelector<HTMLElement>('[data-archive-space-dialog]')!
  expect(dialog.textContent).toContain(
    'Archive “Client X”? The space leaves ⌘1–9 and moves to Archived. Nothing is deleted and nothing stops running.',
  )
  const checkboxes = [...dialog.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')]
  expect(checkboxes).toHaveLength(2)
  expect(checkboxes.every((c) => c.checked)).toBe(true)

  // Uncheck only-b, keep only-a checked.
  await act(async () => checkboxes[1]!.click())
  expect(checkboxes[1]!.checked).toBe(false)

  const archiveBtn = [...dialog.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'Archive')!
  await act(async () => archiveBtn.click())

  expect(call).toHaveBeenCalledWith('workspace_archive', [target.id])
  expect(archiveProject).toHaveBeenCalledExactlyOnceWith('only-a')
  expect(usePanes.getState().activeWorkspaceId).toBe('main')
})

test('ArchiveSpaceDialog offers sole non-archived environments and archives checked ones', async () => {
  const other = usePanes.getState().createWorkspace('Other', { projects: ['shared'], activate: false })
  const target = usePanes.getState().createWorkspace('Client Y', { projects: ['only-y'], activate: true })

  const archiveEnvironment = vi.fn().mockResolvedValue({})
  const call = vi.fn(async (method: string, params?: unknown[]) => {
    if (method === 'list_environments') {
      return [
        { name: 'sole-env', title: 'Sole Env', status: 'approved', archived: false, active_sessions: ['s1'] },
        { name: 'shared-env', title: 'Shared Env', status: 'approved', archived: false, active_sessions: [] },
        { name: 'already-archived', title: 'Old Env', status: 'archived', archived: true, active_sessions: [] },
      ]
    }
    if (method === 'get_workspace_environments') {
      const wsId = params?.[0]
      if (wsId === target.id) {
        return {
          environments: [
            { env: 'sole-env', mode: 'on' },
            { env: 'shared-env', mode: 'available' },
            { env: 'already-archived', mode: 'on' },
          ],
        }
      }
      if (wsId === other.id) {
        return { environments: [{ env: 'shared-env', mode: 'on' }] }
      }
    }
    if (method === 'workspace_archive') return { projects_only_here: [] }
    return {}
  })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }

  await renderEl(
    h(ArchiveSpaceDialog, {
      spaceId: target.id,
      open: true,
      onOpenChange: vi.fn(),
      caller,
      archiveEnvironment,
    }),
  )
  await act(async () => Promise.resolve())

  const envBox = document.querySelector<HTMLElement>('[data-archive-space-envs]')!
  expect(envBox).not.toBeNull()
  expect(envBox.textContent).toContain('Sole Env')
  expect(envBox.textContent).toContain('pauses 1 active')
  expect(envBox.textContent).not.toContain('Shared Env')
  expect(envBox.textContent).not.toContain('Old Env')

  const envCb = envBox.querySelector<HTMLInputElement>('input[data-archive-env="sole-env"]')!
  expect(envCb.checked).toBe(false)
  await act(async () => envCb.click())
  expect(envCb.checked).toBe(true)

  const archiveBtn = [...document.querySelectorAll<HTMLButtonElement>('[data-archive-space-dialog] button')].find(
    (b) => b.textContent === 'Archive',
  )!
  await act(async () => archiveBtn.click())

  expect(archiveEnvironment).toHaveBeenCalledExactlyOnceWith('sole-env')
})

test('DeleteSpaceDialog states space-only deletion and deletes on confirm', async () => {
  const target = usePanes.getState().createWorkspace('Temp', { activate: true })
  const call = vi.fn().mockResolvedValue({ deleted: true })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }

  await renderEl(
    h(DeleteSpaceDialog, {
      spaceId: target.id,
      open: true,
      onOpenChange: vi.fn(),
      caller,
    }),
  )

  const dialog = document.querySelector<HTMLElement>('[data-delete-space-dialog]')!
  expect(dialog.textContent).toContain('removes the space only; nothing in it is deleted')
  const delBtn = [...dialog.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'Delete space')!
  await act(async () => delBtn.click())

  expect(call).toHaveBeenCalledWith('workspace_delete', [target.id])
  expect(usePanes.getState().workspaces.some((w) => w.id === target.id)).toBe(false)
})

test('SpaceArchivedBanner renders for remotely archived active space with Switch to Main and Restore', async () => {
  const target = usePanes.getState().createWorkspace('Sunset', { status: 'archived', activate: true })
  useSpacesUi.setState({ remoteArchivedSpace: { id: target.id, name: 'Sunset' } })

  await renderEl(h(SpaceArchivedBanner))
  const banner = document.querySelector<HTMLElement>('[data-space-archived-banner]')!
  expect(banner).not.toBeNull()
  expect(banner.textContent).toContain('Sunset')
  expect(banner.textContent).toContain('archived')

  const switchBtn = [...banner.querySelectorAll<HTMLButtonElement>('button')].find((b) =>
    b.textContent?.includes('Switch to Main'),
  )!
  await act(async () => switchBtn.click())
  expect(usePanes.getState().activeWorkspaceId).toBe('main')
  expect(document.querySelector('[data-space-archived-banner]')).toBeNull()
})

test('PhoneStatusLine renders tappable Space switcher pill and Workspaces row keeps chevron visible on coarse pointers', async () => {
  const opened = vi.fn()
  window.addEventListener('theuth:workspace-switcher', opened)
  try {
    await renderEl(h(PhoneStatusLine))
    const pill = document.querySelector<HTMLButtonElement>('[data-phone-space-switcher]')!
    expect(pill).not.toBeNull()
    expect(pill.textContent).toContain('Main')
    await act(async () => pill.click())
    expect(opened).toHaveBeenCalledTimes(1)
  } finally {
    window.removeEventListener('theuth:workspace-switcher', opened)
  }

  await unmount()
  await renderEl(h(SidebarProvider, { defaultOpen: true }, h(WorkspaceRow)))
  const chevron = document.querySelector<HTMLButtonElement>('[data-space-switch-chevron]')!
  expect(chevron).not.toBeNull()
  expect(chevron.className).toContain('pointer-coarse:opacity-100')
})
