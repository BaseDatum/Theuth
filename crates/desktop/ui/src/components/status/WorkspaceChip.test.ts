import '../settings/test-dom'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { WorkspaceHost } from '@/components/sidebar/WorkspaceSwitcher'
import { SidebarProvider } from '@/components/ui/sidebar'
import { useAnimations } from '@/lib/animations'
import { hydrateWorkspaces, STORAGE_KEY, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { registerSpaceNavigate } from '@/lib/space-route'
import type { RpcClient } from '@/rpc/client'
import { scope } from '@/store/engine-scope'
import { useEventRate } from '@/store/event-rate'
import { useNotices } from '@/store/notices'
import { StatusBar } from './StatusBar'
import { LONG_PRESS_MS, WorkspaceChip } from './WorkspaceChip'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))
const layout = vi.hoisted(() => ({ mobile: false }))
vi.mock('@/hooks/use-mobile', () => ({ useIsMobile: () => layout.mobile }))

const st = scope('local')
let unmount = async () => {}
let unregisterNavigate = () => {}

function pointer(
  type: 'pointerdown' | 'pointermove' | 'pointerup' | 'pointercancel',
  init: { clientX: number; clientY: number; pointerId?: number; pointerType?: string; button?: number },
): Event {
  const { clientX, clientY, pointerId = 1, pointerType = 'touch', button = 0 } = init
  if (typeof PointerEvent === 'function') {
    return new PointerEvent(type, { bubbles: true, cancelable: true, clientX, clientY, pointerId, pointerType, button })
  }
  const ev = new MouseEvent(type, { bubbles: true, cancelable: true, clientX, clientY, button })
  Object.defineProperty(ev, 'pointerId', { value: pointerId })
  Object.defineProperty(ev, 'pointerType', { value: pointerType })
  return ev
}

async function mount(el: ReactElement = h(StatusBar)) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(el))
  unmount = async () => {
    await act(async () => root.unmount())
  }
  return { host, root }
}

beforeEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
  useNotices.getState().clear()
  useEventRate.getState().reset()
  useAnimations.getState().setEnabled(true)
  st.connection.setState({ state: 'open', retryAt: null, attempt: 0, info: null, client: { retryNow: vi.fn() } as unknown as RpcClient })
  st.approvals.setState({ pending: [] })
  st.asks.setState({ pending: [] })
  st.secretRequests.setState({ pending: [] })
  navigate.mockClear()
  unregisterNavigate = registerSpaceNavigate(navigate)
  layout.mobile = false
  unmount = async () => {}
})

afterEach(async () => {
  await unmount()
  unregisterNavigate()
  untile()
  document.body.innerHTML = ''
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  useAnimations.getState().setEnabled(true)
  vi.useRealTimers()
})

test('chip renders active workspace name, optional colour dot, and ▴ in StatusBar; hidden on phone and guest bar', async () => {
  await mount(h(StatusBar))
  const chip = () => document.querySelector<HTMLButtonElement>('[data-workspace-chip]')!
  expect(chip()).not.toBeNull()
  expect(chip().textContent).toContain('Main')
  expect(chip().textContent).toContain('▴')
  expect(chip().querySelector('[data-workspace-chip-dot]')).toBeNull()

  await act(async () => {
    usePanes.getState().setWorkspaceColor('main', 'carnelian')
  })
  const dot = chip().querySelector<HTMLElement>('[data-workspace-chip-dot]')!
  expect(dot).not.toBeNull()
  expect(dot.className).toContain('bg-project-carnelian')
  expect(dot.style.backgroundColor).toBe('')
  await unmount()

  // Guest bar stays notices-only: no workspace chip.
  await mount(h(StatusBar, { guest: true }))
  expect(document.querySelector('[data-workspace-chip]')).toBeNull()
  await unmount()

  // Phone layout hides StatusBar (and therefore the chip).
  layout.mobile = true
  await mount(h(StatusBar))
  expect(document.querySelector('[data-status-bar]')).toBeNull()
  expect(document.querySelector('[data-workspace-chip]')).toBeNull()
})

test('tapping the chip opens the popover listing workspaces; selecting switches activeWorkspaceId and navigates', async () => {
  tiling(['chat-a'])
  usePanes.getState().setWorkspaceColor('main', 'carnelian')
  const review = usePanes.getState().createWorkspace('Review', { color: 'lapis' })
  usePanes.getState().switchWorkspace('main')

  await mount(h(StatusBar))
  const chip = document.querySelector<HTMLButtonElement>('[data-workspace-chip]')!

  await act(async () => chip.click())

  const popover = document.querySelector<HTMLElement>('[data-workspace-chip-popover]')!
  expect(popover).not.toBeNull()
  expect(popover.getAttribute('data-side')).toBe('top')

  const items = [...popover.querySelectorAll<HTMLButtonElement>('[data-workspace-chip-item]')]
  expect(items).toHaveLength(2)
  expect(items[0]!.textContent).toContain('Main')
  expect(items[0]!.querySelector('[data-workspace-chip-check]')).not.toBeNull()
  expect(items[0]!.getAttribute('data-active')).toBe('true')
  expect(items[0]!.className).toContain('pointer-coarse:min-h-11')
  expect(items[0]!.querySelector('kbd')?.textContent).toMatch(/^(⌘|Ctrl\+)1$/)

  expect(items[1]!.textContent).toContain('Review')
  expect(items[1]!.querySelector('[data-workspace-chip-check]')).toBeNull()
  expect(items[1]!.querySelector('kbd')?.textContent).toMatch(/^(⌘|Ctrl\+)2$/)

  // Selecting Review switches activeWorkspaceId, updates chip, navigates, closes popover, emits no notices.
  await act(async () => items[1]!.click())
  expect(usePanes.getState().activeWorkspaceId).toBe(review.id)
  expect(document.querySelector('[data-workspace-chip]')!.textContent).toContain('Review')
  expect(document.querySelector('[data-workspace-chip-popover]')).toBeNull()
  expect(navigate).toHaveBeenCalledWith({ to: '/workspace' })
  expect(useNotices.getState().history).toHaveLength(0)
})

test('horizontal swipe left/right on the chip steps workspaces with wrap-around without opening the popover', async () => {
  const review = usePanes.getState().createWorkspace('Review', { color: 'lapis' })
  const meetings = usePanes.getState().createWorkspace('Meetings', { color: 'malachite' })
  usePanes.getState().switchWorkspace('main')

  await mount(h(WorkspaceChip))
  const chip = () => document.querySelector<HTMLButtonElement>('[data-workspace-chip]')!

  // Swipe left (dx = -40): Main -> Review, followed by browser's synthetic click which must be suppressed.
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 120, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointermove', { clientX: 80, clientY: 22, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 80, clientY: 22, pointerType: 'touch' }))
    chip().click()
  })
  expect(usePanes.getState().activeWorkspaceId).toBe(review.id)
  expect(chip().textContent).toContain('Review')
  expect(chip().querySelector('[data-workspace-chip-label]')!.getAttribute('data-slide-dir')).toBe('next')
  expect(document.querySelector('[data-workspace-chip-popover]')).toBeNull()

  // Swipe left again: Review -> Meetings.
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 120, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointermove', { clientX: 85, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 85, clientY: 20, pointerType: 'touch' }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe(meetings.id)

  // Swipe left wraps around: Meetings -> Main.
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 120, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 80, clientY: 20, pointerType: 'touch' }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe('main')

  // Swipe right wraps backward: Main -> Meetings.
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 80, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointermove', { clientX: 120, clientY: 21, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 120, clientY: 21, pointerType: 'touch' }))
    chip().click()
  })
  expect(usePanes.getState().activeWorkspaceId).toBe(meetings.id)
  expect(chip().querySelector('[data-workspace-chip-label]')!.getAttribute('data-slide-dir')).toBe('prev')
  expect(document.querySelector('[data-workspace-chip-popover]')).toBeNull()

  // A short tap (< 30 px jitter) does NOT switch workspaces and DOES open the popover.
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 100, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointermove', { clientX: 108, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 108, clientY: 20, pointerType: 'touch' }))
    chip().click()
  })
  expect(usePanes.getState().activeWorkspaceId).toBe(meetings.id)
  expect(document.querySelector('[data-workspace-chip-popover]')).not.toBeNull()
  expect(useNotices.getState().history).toHaveLength(0)

  // With animations off, swipe still switches without setting slide animation state.
  useAnimations.getState().setEnabled(false)
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 120, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointermove', { clientX: 80, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 80, clientY: 20, pointerType: 'touch' }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe('main')
  expect(chip().querySelector('[data-workspace-chip-label]')!.getAttribute('data-slide-dir')).toBeNull()

})

test('New space… in the popover opens NewWorkspaceDialog and defaults to "Space N"', async () => {
  await mount(h(SidebarProvider, { defaultOpen: true }, h(WorkspaceHost), h(StatusBar)))

  await act(async () => document.querySelector<HTMLButtonElement>('[data-workspace-chip]')!.click())
  const newBtn = document.querySelector<HTMLButtonElement>('[data-workspace-chip-new]')!
  expect(newBtn).not.toBeNull()
  expect(newBtn.textContent).toContain('New space…')
  expect(newBtn.className).toContain('pointer-coarse:min-h-11')

  await act(async () => newBtn.click())

  expect(document.querySelector('[data-workspace-chip-popover]')).toBeNull()
  const nameInput = document.querySelector<HTMLInputElement>('#new-workspace-name')!
  expect(nameInput).not.toBeNull()
  expect(nameInput.value).toBe('Space 2')
})

test('chip swipe skips archived spaces and popover lists Archived group with Restore', async () => {
  const archived = usePanes.getState().createWorkspace('Old', { status: 'archived', activate: false })
  const active = usePanes.getState().createWorkspace('Work', { activate: false })
  usePanes.getState().switchWorkspace('main')

  await mount(h(WorkspaceChip))
  const chip = () => document.querySelector<HTMLButtonElement>('[data-workspace-chip]')!

  // Swipe left from Main skips archived Old and lands directly on Work.
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 120, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointermove', { clientX: 80, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 80, clientY: 20, pointerType: 'touch' }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe(active.id)

  // Swipe left again wraps to Main, skipping Old.
  await act(async () => {
    chip().dispatchEvent(pointer('pointerdown', { clientX: 120, clientY: 20, pointerType: 'touch' }))
    chip().dispatchEvent(pointer('pointerup', { clientX: 80, clientY: 20, pointerType: 'touch' }))
  })
  expect(usePanes.getState().activeWorkspaceId).toBe('main')

  // Popover shows Archived group with Restore button (wait a tick after swipe suppression clears).
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0))
    chip().click()
  })
  const archivedGroup = document.querySelector('[data-workspace-chip-archived]')!
  expect(archivedGroup).not.toBeNull()
  expect(archivedGroup.textContent).toContain('Old')
  const restoreBtn = archivedGroup.querySelector<HTMLButtonElement>('button[aria-label="Restore Old"]')!
  await act(async () => restoreBtn.click())
  expect(usePanes.getState().workspaces.find((w) => w.id === archived.id)?.status).toBe('active')
})

test('right-click and long-press on a popover item support rename and delete (disabled on last workspace)', async () => {
  vi.useFakeTimers()
  await mount(h(WorkspaceChip))

  // Open popover with only 1 workspace: right-click Main -> Delete is disabled.
  await act(async () => document.querySelector<HTMLButtonElement>('[data-workspace-chip]')!.click())
  const mainItem = () => document.querySelector<HTMLButtonElement>('[data-workspace-chip-item="main"]')!
  await act(async () => {
    mainItem().dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
  })
  const mainActions = document.querySelector<HTMLElement>('[data-workspace-chip-actions="main"]')!
  expect(mainActions).not.toBeNull()
  const delOnly = [...mainActions.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) =>
    b.textContent?.includes('Delete'),
  )!
  expect(delOnly.disabled).toBe(true)

  // Add a second workspace and long-press it to reveal Rename / Delete.
  let docsId = ''
  await act(async () => {
    docsId = usePanes.getState().createWorkspace('Docs', { activate: false }).id
  })
  const docsItem = () => document.querySelector<HTMLButtonElement>(`[data-workspace-chip-item="${docsId}"]`)!
  await act(async () => {
    docsItem().dispatchEvent(pointer('pointerdown', { clientX: 50, clientY: 80, pointerType: 'touch' }))
    vi.advanceTimersByTime(LONG_PRESS_MS)
    docsItem().dispatchEvent(pointer('pointerup', { clientX: 50, clientY: 80, pointerType: 'touch' }))
    docsItem().click()
  })
  // Long-press opened actions without switching to Docs.
  expect(usePanes.getState().activeWorkspaceId).toBe('main')
  const docsActions = document.querySelector<HTMLElement>(`[data-workspace-chip-actions="${docsId}"]`)!
  expect(docsActions).not.toBeNull()

  // Rename Docs -> Notes.
  const renameBtn = [...docsActions.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) =>
    b.textContent?.includes('Rename'),
  )!
  await act(async () => renameBtn.click())
  const renameInput = document.querySelector<HTMLInputElement>('input[aria-label="Rename Docs"]')!
  expect(renameInput).not.toBeNull()
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!
    setter.call(renameInput, 'Notes')
    renameInput.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await act(async () => {
    renameInput.closest('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  })
  expect(usePanes.getState().workspaces.find((w) => w.id === docsId)?.name).toBe('Notes')

  // Right-click Notes -> Delete removes it.
  await act(async () => {
    docsItem().dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))
  })
  const notesActions = document.querySelector<HTMLElement>(`[data-workspace-chip-actions="${docsId}"]`)!
  const deleteBtn = [...notesActions.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) =>
    b.textContent?.includes('Delete'),
  )!
  expect(deleteBtn.disabled).toBe(false)
  await act(async () => deleteBtn.click())
  expect(usePanes.getState().workspaces.map((w) => w.id)).toEqual(['main'])
})
