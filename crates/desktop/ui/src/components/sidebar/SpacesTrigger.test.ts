import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { SidebarMenu, SidebarProvider } from '@/components/ui/sidebar'
import { hydrateWorkspaces, STORAGE_KEY, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { registerSpaceNavigate } from '@/lib/space-route'
import { WorkspaceRail, WorkspaceRow } from './Workspaces'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => navigate,
  useRouter: () => undefined,
  useRouterState: (opts?: { select?: (s: { location: { pathname: string; searchStr: string } }) => unknown }) => {
    const state = { location: { pathname: '/', searchStr: '' } }
    return opts?.select ? opts.select(state) : state
  },
}))

type Variant = 'rail' | 'row'

let unmount = async () => {}
let unregisterNavigate = () => {}
let restoreMedia = () => {}
let switcherOpens = 0
const onSwitcher = () => {
  switcherOpens++
}

function stubFinePointer() {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: query.includes('pointer: fine'),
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

async function mount(variant: Variant) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const entry =
    variant === 'rail'
      ? h(WorkspaceRail, { itemClass: 'size-9', wrap: (trigger) => trigger })
      : h(SidebarMenu, null, h(WorkspaceRow, { className: 'h-9' }))
  await act(async () => {
    root.render(h(SidebarProvider, { defaultOpen: variant === 'row' }, entry))
  })
  unmount = async () => {
    await act(async () => root.unmount())
  }
  return host.querySelector<HTMLButtonElement>('button[aria-label="Spaces"]')!
}

const popover = () => document.body.querySelector<HTMLElement>('[data-slot="popover-content"][aria-label="Spaces"]')

const pointer = (type: string, pointerType = 'mouse') =>
  Object.assign(new MouseEvent(type, { bubbles: true, cancelable: true }), { pointerId: 1, pointerType })

async function hover(btn: HTMLElement) {
  await act(async () => {
    btn.dispatchEvent(pointer('pointerover'))
    btn.dispatchEvent(pointer('pointerenter'))
  })
}

beforeEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
  navigate.mockClear()
  unregisterNavigate = registerSpaceNavigate(navigate)
  switcherOpens = 0
  window.addEventListener('theuth:workspace-switcher', onSwitcher)
  restoreMedia = stubFinePointer()
})

afterEach(async () => {
  await unmount()
  unregisterNavigate()
  window.removeEventListener('theuth:workspace-switcher', onSwitcher)
  restoreMedia()
  usePanes.setState({ drag: null })
  untile()
  document.body.innerHTML = ''
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
})

// The collapsed rail entry and the expanded row share `useSpacesTrigger` / `SpacesPopover`: any divergence fails here.
describe.each<Variant>(['rail', 'row'])('Spaces entry (%s)', (variant) => {
  beforeEach(() => {
    tiling(['a'])
  })

  test('mouse pointer-enter opens the Spaces popover listing every Space; touch pointer does not', async () => {
    const review = usePanes.getState().createWorkspace('Review', { color: 'lapis' })
    usePanes.getState().switchWorkspaceByIndex(0)
    const btn = await mount(variant)

    await act(async () => {
      btn.dispatchEvent(pointer('pointerover', 'touch'))
      btn.dispatchEvent(pointer('pointerenter', 'touch'))
    })
    expect(popover()).toBeNull()

    await hover(btn)
    const content = popover()
    expect(content).not.toBeNull()
    expect(content!.querySelector('[data-rail-workspace="main"]')).not.toBeNull()
    expect(content!.querySelector(`[data-rail-workspace="${review.id}"]`)).not.toBeNull()
  })

  test('mouse click navigates to the active Space and closes the popover', async () => {
    const btn = await mount(variant)
    await hover(btn)
    expect(popover()).not.toBeNull()

    await act(async () => {
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, detail: 1 }))
    })
    expect(navigate).toHaveBeenCalledTimes(1)
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'a' } })
    expect(popover()).toBeNull()
  })

  test('mouse click without prior hover navigates and does not leave the popover toggled open', async () => {
    const btn = await mount(variant)
    await act(async () => {
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, detail: 1 }))
    })
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'a' } })
    expect(popover()).toBeNull()
  })

  test('keyboard click (detail 0) toggles the popover instead of navigating; ArrowRight opens it', async () => {
    const btn = await mount(variant)
    await act(async () => btn.click())
    expect(popover()).not.toBeNull()
    expect(navigate).not.toHaveBeenCalled()

    await act(async () => btn.click())
    expect(popover()).toBeNull()
    expect(navigate).not.toHaveBeenCalled()

    await act(async () => {
      btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
    })
    expect(popover()).not.toBeNull()
    expect(navigate).not.toHaveBeenCalled()
  })

  test('right-click opens the centered switcher dialog, not the popover', async () => {
    const btn = await mount(variant)
    await hover(btn)
    expect(popover()).not.toBeNull()

    const ev = new MouseEvent('contextmenu', { bubbles: true, cancelable: true })
    await act(async () => {
      btn.dispatchEvent(ev)
    })
    expect(ev.defaultPrevented).toBe(true)
    expect(switcherOpens).toBe(1)
    expect(popover()).toBeNull()
    expect(navigate).not.toHaveBeenCalled()
  })

  test('choosing a Space in the popover switches to it, navigates and closes', async () => {
    const review = usePanes.getState().createWorkspace('Review', { color: 'lapis' })
    usePanes.getState().switchWorkspaceByIndex(0)
    const btn = await mount(variant)
    await hover(btn)

    navigate.mockClear()
    await act(async () => {
      popover()!.querySelector<HTMLButtonElement>(`[data-rail-workspace="${review.id}"]`)!.click()
    })
    expect(usePanes.getState().activeWorkspaceId).toBe(review.id)
    expect(navigate).toHaveBeenCalledWith({ to: '/workspace' })
    expect(popover()).toBeNull()
  })

  test('a drag in progress blocks hover-open and ArrowRight-open', async () => {
    const btn = await mount(variant)
    usePanes.setState({ drag: { session: '', title: 'x', x: 0, y: 0, target: null } })

    await hover(btn)
    expect(popover()).toBeNull()

    await act(async () => {
      btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
    })
    expect(popover()).toBeNull()
  })

  test('pointer-leave closes after the delay unless the pointer moves onto the popover', async () => {
    vi.useFakeTimers()
    try {
      const btn = await mount(variant)
      await hover(btn)
      expect(popover()).not.toBeNull()

      // Cross the gap: leave the trigger, enter the content before CLOSE_DELAY elapses.
      await act(async () => {
        btn.dispatchEvent(pointer('pointerout'))
        btn.dispatchEvent(pointer('pointerleave'))
      })
      await act(async () => {
        popover()!.dispatchEvent(pointer('pointerover'))
        popover()!.dispatchEvent(pointer('pointerenter'))
        await vi.advanceTimersByTimeAsync(500)
      })
      expect(popover()).not.toBeNull()

      await act(async () => {
        popover()!.dispatchEvent(pointer('pointerout'))
        popover()!.dispatchEvent(pointer('pointerleave'))
        await vi.advanceTimersByTimeAsync(500)
      })
      expect(popover()).toBeNull()
    } finally {
      vi.useRealTimers()
    }
  })
})
