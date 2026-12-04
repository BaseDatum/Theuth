import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarMenu, SidebarProvider, useSidebar } from '@/components/ui/sidebar'
import { hydrateWorkspaces, STORAGE_KEY, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { PROJECT_COLOR_KEYS } from '@/lib/project-style'
import { tiling, untile } from '@/lib/panes.testing'
import { WorkspaceHost } from './WorkspaceSwitcher'
import { WorkspaceRail, WorkspaceRow, WorkspacesRailMenu } from './Workspaces'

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
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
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
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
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
  const input = document.querySelector<HTMLInputElement>('input[aria-label="Filter spaces"]')!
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

test('NewWorkspaceDialog defaults to "Space N", creates an EMPTY space, and activates it', async () => {
  tiling(['a'])
  await mountHost()

  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:new-workspace'))
  })
  const nameInput = document.querySelector<HTMLInputElement>('#new-workspace-name')!
  expect(nameInput).not.toBeNull()
  expect(nameInput.value).toBe('Space 2')

  await act(async () => {
    const form = nameInput.closest('form')!
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  })

  const state = usePanes.getState()
  expect(state.workspaces.map((w) => w.name)).toEqual(['Main', 'Space 2'])
  expect(state.activeWorkspaceId).toBe(state.workspaces[1]!.id)
  expect(state.leaves).toEqual([])
  expect(navigate).toHaveBeenCalledWith({ to: '/workspace' })
})

test('switcher protects Main from delete/rename, supports rename, delete dialog, Archived group, and right-click context menu', async () => {
  await mountHost()
  await act(async () => {
    window.dispatchEvent(new CustomEvent('theuth:workspace-switcher'))
  })

  // Main delete button is always disabled.
  const delMain = document.querySelector<HTMLButtonElement>('button[aria-label="Delete Main"]')!
  expect(delMain.disabled).toBe(true)

  // Add a second space and an archived space.
  let docsId = ''
  let archivedId = ''
  await act(async () => {
    docsId = usePanes.getState().createWorkspace('Docs', { activate: false }).id
    archivedId = usePanes.getState().createWorkspace('Old', { status: 'archived', activate: false }).id
  })
  expect(document.querySelector<HTMLButtonElement>('button[aria-label="Delete Main"]')!.disabled).toBe(true)
  const delDocs = document.querySelector<HTMLButtonElement>('button[aria-label="Delete Docs"]')!
  expect(delDocs.disabled).toBe(false)

  // Archived section renders Old with a Restore button.
  const archivedGroup = document.querySelector('[data-workspace-archived-group]')!
  expect(archivedGroup).not.toBeNull()
  expect(archivedGroup.textContent).toContain('Old')
  const restoreOld = archivedGroup.querySelector<HTMLButtonElement>('button[aria-label="Restore Old"]')!
  await act(async () => restoreOld.click())
  expect(usePanes.getState().workspaces.find((w) => w.id === archivedId)?.status).toBe('active')

  // Inline rename on Docs updates its name on Enter.
  const renameBtn = document.querySelector<HTMLButtonElement>('button[aria-label="Rename Docs"]')!
  await act(async () => renameBtn.click())
  const renameInput = document.querySelector<HTMLInputElement>('input[aria-label="Rename Docs"]')!
  expect(renameInput).not.toBeNull()
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
    setter.call(renameInput, 'Notes')
    renameInput.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await act(async () => {
    renameInput.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }))
  })
  expect(usePanes.getState().workspaces.find((w) => w.id === docsId)?.name).toBe('Notes')

  // Right-click Notes item opens context menu with Rename, Archive, and Delete.
  const notesRow = document.querySelector<HTMLElement>(`[data-workspace-item="${docsId}"]`)!
  await act(async () => {
    notesRow.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 50, clientY: 50 }))
  })
  const menu = document.querySelector('[data-workspace-context-menu]')!
  expect(menu).not.toBeNull()
  expect(menu.textContent).toContain('Rename')
  expect(menu.textContent).toContain('Delete')

  // Click Delete in context menu opens confirmation dialog ("removes the space only; nothing in it is deleted").
  const deleteMenuBtn = [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) =>
    b.textContent?.includes('Delete'),
  )!
  await act(async () => deleteMenuBtn.click())
  const deleteDialog = document.querySelector('[data-delete-space-dialog]')!
  expect(deleteDialog).not.toBeNull()
  expect(deleteDialog.textContent).toContain('removes the space only; nothing in it is deleted')
  const confirmDel = [...deleteDialog.querySelectorAll<HTMLButtonElement>('button')].find((b) =>
    b.textContent?.includes('Delete space'),
  )!
  await act(async () => confirmDel.click())
  expect(usePanes.getState().workspaces.some((w) => w.id === docsId)).toBe(false)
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

function stubMatchMedia(matcher: (query: string) => boolean) {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: matcher(query),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  return () => {
    window.matchMedia = prev
  }
}

test('expanded desktop Spaces row renders anchored popover (not centered dialog), closes on Escape/outside/selection, and keeps sidebar open', async () => {
  tiling(['a'])
  const review = usePanes.getState().createWorkspace('Review', { color: 'lapis' })
  usePanes.getState().switchWorkspaceByIndex(0)

  let sidebarState: ReturnType<typeof useSidebar> | null = null
  function Capture() {
    sidebarState = useSidebar()
    return null
  }

  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => {
    root.render(
      h(
        SidebarProvider,
        { rail: true, defaultOpen: true },
        h(Capture),
        h(SidebarMenu, null, h(WorkspaceRow, { className: 'h-9' })),
        h(WorkspaceHost),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
  }

  expect(sidebarState!.isMobile).toBe(false)
  expect(sidebarState!.open).toBe(true)
  expect(host.querySelector('button[aria-label="Switch space"]')).toBeNull()

  const spacesBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!
  await act(async () => spacesBtn.click())

  // Renders anchored popover with unified SpacesPopoverBody, never the centered switcher dialog.
  const popoverContent = document.body.querySelector<HTMLElement>('[data-slot="popover-content"][aria-label="Spaces"]')
  expect(popoverContent).not.toBeNull()
  expect(popoverContent!.querySelector('[data-spaces-popover]')).not.toBeNull()
  expect(popoverContent!.querySelector('[data-workspaces-rail-menu]')).not.toBeNull()
  expect(document.body.querySelector('input[aria-label="Filter spaces"]')).toBeNull()
  expect(document.body.querySelector('[data-slot="dialog-content"]')).toBeNull()

  // Escape closes the popover.
  await act(async () => {
    popoverContent!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
  })
  expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()

  // ArrowRight opens the popover.
  await act(async () => {
    spacesBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
  })
  expect(document.body.querySelector('[data-spaces-popover]')).not.toBeNull()

  // Outside click closes the popover (flush a tick so Radix's DismissableLayer attaches its document listener).
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0))
  })
  await act(async () => {
    document.body.dispatchEvent(
      Object.assign(new MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0 }), {
        pointerId: 1,
        pointerType: 'mouse',
      }),
    )
    document.body.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, button: 0 }))
  })
  expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()

  // Reopen and select Review: switches workspace, navigates, closes popover, keeps sidebar expanded.
  navigate.mockClear()
  await act(async () => spacesBtn.click())
  const reviewBtn = document.body.querySelector<HTMLButtonElement>(`[data-rail-workspace="${review.id}"]`)!
  expect(reviewBtn).not.toBeNull()
  await act(async () => reviewBtn.click())
  expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
  expect(usePanes.getState().activeWorkspaceId).toBe(review.id)
  expect(navigate).toHaveBeenCalledWith({ to: '/workspace' })
  expect(sidebarState!.open).toBe(true)

  // Clicking "New workspace…" closes the popover and opens NewWorkspaceDialog.
  await act(async () => spacesBtn.click())
  const newBtn = document.body.querySelector<HTMLButtonElement>('[data-spaces-new]')!
  await act(async () => newBtn.click())
  expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
  expect(document.body.querySelector('#new-workspace-name')).not.toBeNull()
})

test('SpacesPopoverBody exposes edit button for non-Main spaces, footer edit action, and right-click edit opening SpaceEditorDialog', async () => {
  tiling(['a'])
  const review = usePanes.getState().createWorkspace('Review', { color: 'lapis', projects: ['alpha'] })
  usePanes.getState().switchWorkspaceByIndex(0)

  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => {
    root.render(
      h(
        SidebarProvider,
        { rail: true, defaultOpen: true },
        h(SidebarMenu, null, h(WorkspaceRow, { className: 'h-9' })),
        h(WorkspaceHost),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
  }

  const spacesBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!
  await act(async () => spacesBtn.click())

  // Edit button exists for non-Main space with touch visibility and no hover-only opacity-0, and never for Main.
  expect(document.body.querySelector('button[aria-label="Edit Main"]')).toBeNull()
  const editReviewBtn = document.body.querySelector<HTMLButtonElement>('button[aria-label="Edit Review"]')!
  expect(editReviewBtn).not.toBeNull()
  expect(editReviewBtn.getAttribute('title')).toBe('Edit space')
  expect(editReviewBtn.className).toContain('pointer-coarse:opacity-100')
  expect(editReviewBtn.className).not.toContain('opacity-0')

  // Footer "Edit <current>…" is absent while Main is active.
  expect(document.body.querySelector('[data-spaces-edit-current]')).toBeNull()

  // Clicking the row edit button closes the popover, dispatches theuth:edit-space, and opens SpaceEditorDialog.
  const editEvents: string[] = []
  const onEdit = (e: Event) => {
    const id = (e as CustomEvent<{ id?: string }>).detail?.id
    if (id) editEvents.push(id)
  }
  window.addEventListener('theuth:edit-space', onEdit)
  try {
    await act(async () => editReviewBtn.click())
    expect(editEvents).toEqual([review.id])
    expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    const editor = document.body.querySelector<HTMLElement>('[data-space-editor]')!
    expect(editor).not.toBeNull()
    expect(editor.querySelector<HTMLInputElement>('#edit-space-name')!.value).toBe('Review')
    expect(editor.textContent).toContain('Checked projects belong to this space. Uncheck to remove one.')

    // Close the editor via Cancel.
    const cancelBtn = [...editor.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'Cancel')!
    await act(async () => cancelBtn.click())
    expect(document.body.querySelector('[data-space-editor]')).toBeNull()

    // Right-clicking a non-Main row in the popover opens SpaceEditorDialog (not the switcher dialog).
    await act(async () => spacesBtn.click())
    const reviewRowBtn = document.body.querySelector<HTMLButtonElement>(`[data-rail-workspace="${review.id}"]`)!
    await act(async () => {
      reviewRowBtn.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
    })
    expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    expect(document.body.querySelector('input[aria-label="Filter spaces"]')).toBeNull()
    expect(document.body.querySelector('[data-space-editor]')).not.toBeNull()
    const cancelBtn2 = [...document.body.querySelectorAll<HTMLButtonElement>('[data-space-editor] button')].find(
      (b) => b.textContent === 'Cancel',
    )!
    await act(async () => cancelBtn2.click())

    // Switching to Review reveals the footer "Edit Review…" row, which also opens SpaceEditorDialog.
    await act(async () => {
      usePanes.getState().switchWorkspace(review.id)
    })
    await act(async () => spacesBtn.click())
    const footerEdit = document.body.querySelector<HTMLButtonElement>('[data-spaces-edit-current]')!
    expect(footerEdit).not.toBeNull()
    expect(footerEdit.textContent).toContain('Edit Review…')
    await act(async () => footerEdit.click())
    expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    expect(document.body.querySelector('[data-space-editor]')).not.toBeNull()
    expect(editEvents).toEqual([review.id, review.id, review.id])
  } finally {
    window.removeEventListener('theuth:edit-space', onEdit)
  }
})

test('collapsed desktop Spaces rail popover uses the same popover component and keeps sidebar collapsed on switch', async () => {
  tiling(['a'])
  const review = usePanes.getState().createWorkspace('Review', { color: 'lapis' })
  usePanes.getState().switchWorkspaceByIndex(0)

  let sidebarState: ReturnType<typeof useSidebar> | null = null
  function Capture() {
    sidebarState = useSidebar()
    return null
  }

  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => {
    root.render(
      h(
        SidebarProvider,
        { rail: true, defaultOpen: false },
        h(Capture),
        h(WorkspaceRail, { itemClass: 'size-9', wrap: (trigger) => trigger }),
        h(WorkspaceHost),
      ),
    )
  })
  unmount = async () => {
    await act(async () => root.unmount())
  }

  expect(sidebarState!.open).toBe(false)
  const railBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!
  const ptr = (type: string) =>
    Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true }), { pointerId: 1, pointerType: 'mouse' })

  await act(async () => {
    railBtn.dispatchEvent(ptr('pointerover'))
    railBtn.dispatchEvent(ptr('pointerenter'))
  })

  const popoverContent = document.body.querySelector<HTMLElement>('[data-slot="popover-content"][aria-label="Spaces"]')
  expect(popoverContent).not.toBeNull()
  expect(popoverContent!.querySelector('[data-spaces-popover]')).not.toBeNull()
  expect(document.body.querySelector('[data-slot="dialog-content"]')).toBeNull()
  expect(document.body.querySelector('input[aria-label="Filter spaces"]')).toBeNull()

  navigate.mockClear()
  await act(async () => {
    popoverContent!.querySelector<HTMLButtonElement>(`[data-rail-workspace="${review.id}"]`)!.click()
  })
  expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
  expect(usePanes.getState().activeWorkspaceId).toBe(review.id)
  expect(navigate).toHaveBeenCalledWith({ to: '/workspace' })
  expect(sidebarState!.open).toBe(false)
})

test('phone (isMobile) Spaces row still uses the centered WorkspaceSwitcherDialog and not the desktop popover', async () => {
  const restoreMedia = stubMatchMedia((q) => q.includes('max-width: 767px'))
  tiling(['a'])
  usePanes.getState().createWorkspace('Review', { color: 'lapis' })
  usePanes.getState().switchWorkspaceByIndex(0)

  let sidebarState: ReturnType<typeof useSidebar> | null = null
  function Capture() {
    sidebarState = useSidebar()
    return null
  }

  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  try {
    await act(async () => {
      root.render(
        h(
          SidebarProvider,
          { rail: true, defaultOpen: true },
          h(Capture),
          h(SidebarMenu, null, h(WorkspaceRow, { className: 'h-9' })),
          h(WorkspaceHost),
        ),
      )
    })
    unmount = async () => {
      await act(async () => root.unmount())
      restoreMedia()
    }

    expect(sidebarState!.isMobile).toBe(true)
    await act(async () => sidebarState!.setOpenMobile(true))

    // Tapping the Switch space chevron opens the centered WorkspaceSwitcherDialog, not a popover.
    const switchBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Switch space"]')!
    expect(switchBtn).not.toBeNull()
    await act(async () => switchBtn.click())
    expect(document.body.querySelector('[data-slot="dialog-content"][aria-label="Switch space"]')).not.toBeNull()
    expect(document.body.querySelector('input[aria-label="Filter spaces"]')).not.toBeNull()
    expect(document.body.querySelector('[data-slot="popover-content"]')).toBeNull()
    expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    expect(sidebarState!.openMobile).toBe(false)

    // Dismiss dialog, reopen sheet, tap Spaces button: navigates directly and never opens popover.
    await act(async () => {
      window.dispatchEvent(new CustomEvent('theuth:workspace-switcher'))
    })
    await act(async () => sidebarState!.setOpenMobile(true))
    navigate.mockClear()
    const spacesBtn = host.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!
    await act(async () => spacesBtn.click())
    expect(document.body.querySelector('[data-spaces-popover]')).toBeNull()
    expect(sidebarState!.openMobile).toBe(false)
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'a' } })
  } catch (err) {
    restoreMedia()
    throw err
  }
})
