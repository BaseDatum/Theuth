import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { hydrateWorkspaces, STORAGE_KEY, usePanes, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { PROJECT_COLOR_KEYS } from '@/lib/project-style'
import { tiling, untile } from '@/lib/panes.testing'
import { WorkspaceHost } from './WorkspaceSwitcher'
import { WorkspacesRailMenu } from './Workspaces'

const navigate = vi.hoisted(() => vi.fn())
const routerEnv = vi.hoisted(() => ({ present: false, pathname: '/', searchStr: '' }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => navigate,
  useRouter: () => (routerEnv.present ? {} : undefined),
  useRouterState: (opts?: { select?: (s: { location: { pathname: string; searchStr: string } }) => unknown }) => {
    const state = { location: { pathname: routerEnv.pathname, searchStr: routerEnv.searchStr } }
    return opts?.select ? opts.select(state) : state
  },
}))

let unmount = async () => {}

async function mountHost() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => {
    root.render(h(SidebarProvider, { defaultOpen: true }, h(WorkspaceHost)))
  })
  unmount = async () => {
    await act(async () => root.unmount())
  }
  return host
}

beforeEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  hydrateWorkspaces()
  navigate.mockClear()
  routerEnv.present = false
  routerEnv.pathname = '/'
  routerEnv.searchStr = ''
})

afterEach(async () => {
  await unmount()
  untile()
  document.body.innerHTML = ''
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
})

test('WorkspaceHost switches via theuth:switch-workspace, opens switcher via theuth:workspace-switcher, filters and switches on Enter', async () => {
  tiling(['a'])
  const review = usePanes.getState().createWorkspace('Review', { color: 'lapis' })
  usePanes.getState().switchWorkspaceByIndex(0)
  await mountHost()

  // ⌘2 event switches directly to Review (empty -> navigates to /workspace).
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:switch-workspace', { detail: { index: 1 } }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe(review.id)
  expect(navigate).toHaveBeenCalledWith({ to: '/workspace' })

  // ⌘` opens switcher palette; typing "mai" filters to Main and Enter switches back to Main (/c/a).
  navigate.mockClear()
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:workspace-switcher'))
  })
  const input = document.querySelector<HTMLInputElement>('input[aria-label="Filter workspaces"]')!
  expect(input).not.toBeNull()
  expect(document.querySelectorAll('[data-workspace-item]').length).toBe(2)

  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
    setter.call(input, 'mai')
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  expect(document.querySelectorAll('[data-workspace-item]').length).toBe(1)

  await act(async () => {
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe('main')
  expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'a' } })
})

test('NewWorkspaceDialog defaults to "Workspace N", creates an EMPTY workspace, and activates it', async () => {
  tiling(['a'])
  await mountHost()

  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:new-workspace'))
  })
  const nameInput = document.querySelector<HTMLInputElement>('#new-workspace-name')!
  expect(nameInput).not.toBeNull()
  expect(nameInput.value).toBe('Workspace 2')

  await act(async () => {
    const form = nameInput.closest('form')!
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  })

  const state = usePanes.getState()
  expect(state.workspaces.map((w) => w.name)).toEqual(['Main', 'Workspace 2'])
  expect(state.activeWorkspaceId).toBe(state.workspaces[1]!.id)
  expect(state.leaves).toEqual([])
  expect(navigate).toHaveBeenCalledWith({ to: '/workspace' })
})

test('switcher supports rename, delete (disabled on last workspace), and right-click context menu', async () => {
  await mountHost()
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:workspace-switcher'))
  })

  // Only 1 workspace: delete button is disabled.
  const delOnly = document.querySelector<HTMLButtonElement>('button[aria-label="Delete Main"]')!
  expect(delOnly.disabled).toBe(true)

  // Add a second workspace; now delete is enabled.
  await act(async () => {
    usePanes.getState().createWorkspace('Docs')
  })
  const delDocs = document.querySelector<HTMLButtonElement>('button[aria-label="Delete Docs"]')!
  expect(delDocs.disabled).toBe(false)

  // Right-click Docs item opens context menu with Rename and Delete.
  const docsRow = document.querySelector<HTMLElement>('[data-workspace-item]:last-child')!
  await act(async () => {
    docsRow.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 50, clientY: 50 }))
  })
  const menu = document.querySelector('[data-workspace-context-menu]')!
  expect(menu).not.toBeNull()
  expect(menu.textContent).toContain('Rename')
  expect(menu.textContent).toContain('Delete')

  // Click Delete in context menu removes Docs and keeps Main.
  const deleteMenuBtn = [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) =>
    b.textContent?.includes('Delete'),
  )!
  await act(async () => deleteMenuBtn.click())
  expect(usePanes.getState().workspaces.map((w) => w.name)).toEqual(['Main'])

  // Inline rename from the switcher row button updates the workspace name on Enter.
  const renameBtn = document.querySelector<HTMLButtonElement>('button[aria-label="Rename Main"]')!
  await act(async () => renameBtn.click())
  const renameInput = document.querySelector<HTMLInputElement>('input[aria-label="Rename Main"]')!
  expect(renameInput).not.toBeNull()
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
    setter.call(renameInput, 'Primary')
    renameInput.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await act(async () => {
    renameInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
  })
  expect(usePanes.getState().workspaces[0]!.name).toBe('Primary')
})

test('WorkspacesRailMenu lists all workspaces with ⌘N hints and switches on click', async () => {
  const onSelect = vi.fn()
  const onNew = vi.fn()
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const list = [
    { id: 'main', name: 'Main', color: 'carnelian', layout: null },
    { id: 'rev', name: 'Review', color: 'lapis', layout: null },
  ]
  await act(async () => {
    root.render(h(WorkspacesRailMenu, { workspaces: list, activeWorkspaceId: 'main', onSelect, onNew }))
  })
  expect(host.querySelector('[data-workspaces-rail-menu] > div')?.textContent).toBe('Spaces')
  const buttons = [...host.querySelectorAll<HTMLButtonElement>('[data-rail-workspace]')]
  expect(buttons).toHaveLength(2)
  expect(buttons[0]!.textContent).toContain('Main')
  expect(buttons[1]!.textContent).toContain('Review')
  await act(async () => buttons[1]!.click())
  expect(onSelect).toHaveBeenCalledExactlyOnceWith(list[1])
  await act(async () => root.unmount())
})

test('switching via WorkspaceHost restores a workspace saved full-screen route', async () => {
  tiling(['a'])
  const review = usePanes.getState().createWorkspace('Review')
  usePanes.getState().setActiveWorkspaceRoute('/tasks')
  usePanes.getState().switchWorkspaceByIndex(0)
  await mountHost()

  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:switch-workspace', { detail: { index: 1 } }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe(review.id)
  expect(navigate).toHaveBeenCalledWith({ href: '/tasks' })
})

test('WorkspaceHost tracks router pathname per workspace, ignores transient routes, and clears on pane routes', async () => {
  tiling(['a'])
  const review = usePanes.getState().createWorkspace('Review')
  routerEnv.present = true
  routerEnv.pathname = '/tasks'
  routerEnv.searchStr = '?filter=mine'

  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const renderHost = () => act(async () => root.render(h(SidebarProvider, { defaultOpen: true }, h(WorkspaceHost))))
  unmount = async () => act(async () => root.unmount())

  await renderHost()
  expect(usePanes.getState().workspaces.find((w) => w.id === review.id)?.route).toBe('/tasks?filter=mine')

  // Transient / popout routes are ignored.
  routerEnv.pathname = '/link'
  routerEnv.searchStr = ''
  await renderHost()
  expect(usePanes.getState().workspaces.find((w) => w.id === review.id)?.route).toBe('/tasks?filter=mine')

  // Switch to Main (panes [a]), router lands on /c/a -> Main has no saved route, Review keeps /tasks?filter=mine.
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:switch-workspace', { detail: { index: 0 } }))
  })
  expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'a' } })
  routerEnv.pathname = '/c/a'
  await renderHost()
  expect(usePanes.getState().workspaces.find((w) => w.id === 'main')?.route).toBeUndefined()
  expect(usePanes.getState().workspaces.find((w) => w.id === review.id)?.route).toBe('/tasks?filter=mine')

  // Switch back to Review -> navigates directly to /tasks?filter=mine.
  navigate.mockClear()
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:switch-workspace', { detail: { index: 1 } }))
  })
  expect(navigate).toHaveBeenCalledWith({ href: '/tasks?filter=mine' })
})

test('context menu and NewWorkspaceDialog colour pickers render bg-project-* radios and store mineral keys', async () => {
  await mountHost()

  // NewWorkspaceDialog picker renders "No colour" + all 10 bg-project-* radios.
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:new-workspace'))
  })
  const newGroup = document.querySelector<HTMLElement>('[role="radiogroup"][aria-label="Colour"]')!
  expect(newGroup).not.toBeNull()
  const newRadios = [...newGroup.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
  expect(newRadios).toHaveLength(PROJECT_COLOR_KEYS.length + 1)
  expect(newRadios[0]!.getAttribute('aria-label')).toBe('No colour')
  expect(newRadios[0]!.getAttribute('aria-checked')).toBe('true')
  for (const key of PROJECT_COLOR_KEYS) {
    const label = key[0]!.toUpperCase() + key.slice(1)
    const radio = newGroup.querySelector<HTMLButtonElement>(`[role="radio"][aria-label="${label}"]`)!
    expect(radio).not.toBeNull()
    const swatch = radio.querySelector<HTMLElement>('span')!
    expect(swatch.className).toContain(`bg-project-${key}`)
    expect(swatch.style.backgroundColor).toBe('')
  }

  // Pick Faience and submit NewWorkspaceDialog.
  const faienceRadio = newGroup.querySelector<HTMLButtonElement>('[role="radio"][aria-label="Faience"]')!
  await act(async () => faienceRadio.click())
  expect(faienceRadio.getAttribute('aria-checked')).toBe('true')
  const form = document.querySelector<HTMLInputElement>('#new-workspace-name')!.closest('form')!
  await act(async () => {
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  })
  const created = usePanes.getState().workspaces[1]!
  expect(created.color).toBe('faience')

  // Open switcher and verify row dot uses bg-project-faience without inline style.
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:workspace-switcher'))
  })
  const createdRow = document.querySelector<HTMLElement>(`[data-workspace-item="${created.id}"]`)!
  const rowDot = createdRow.querySelector<HTMLElement>('span.rounded-full')!
  expect(rowDot.className).toContain('bg-project-faience')
  expect(rowDot.style.backgroundColor).toBe('')

  // Right-click opens context menu with bg-project-* radios; selecting Plum updates the workspace.
  await act(async () => {
    createdRow.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 50, clientY: 50 }))
  })
  const menu = document.querySelector<HTMLElement>('[data-workspace-context-menu]')!
  const menuGroup = menu.querySelector<HTMLElement>('[role="radiogroup"][aria-label="Colour"]')!
  expect(menuGroup).not.toBeNull()
  const menuRadios = [...menuGroup.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
  expect(menuRadios).toHaveLength(PROJECT_COLOR_KEYS.length + 1)
  expect(menuGroup.querySelector<HTMLButtonElement>('[role="radio"][aria-label="Faience"]')!.getAttribute('aria-checked')).toBe('true')
  const plumRadio = menuGroup.querySelector<HTMLButtonElement>('[role="radio"][aria-label="Plum"]')!
  expect(plumRadio.querySelector('span')!.className).toContain('bg-project-plum')

  await act(async () => plumRadio.click())
  expect(usePanes.getState().workspaces.find((w) => w.id === created.id)?.color).toBe('plum')
  expect(document.querySelector('[data-workspace-context-menu]')).toBeNull()
})
