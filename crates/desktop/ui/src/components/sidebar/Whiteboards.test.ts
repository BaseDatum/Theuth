import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToString } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { usePanes } from '@/lib/panes'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import { POPOVER_CAP } from './Rail'
import { WhiteboardsMenu, WhiteboardsRail, WhiteboardsRow } from './Whiteboards'

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => vi.fn(),
  useRouterState: ({ select }: { select: (s: { location: { pathname: string } }) => unknown }) =>
    select({ location: { pathname: '/whiteboards' } }),
  Link: ({ to, params, children, onClick: _o, ...rest }: { to: string; params?: { id: string }; children: ReactNode; onClick?: unknown }) =>
    h('a', { href: params ? to.replace('$id', params.id) : to, ...rest }, children),
}))

vi.mock('@/components/whiteboard/useWhiteboards', () => ({
  useWhiteboards: () => ({ data: [] }),
  useCreateWhiteboard: () => vi.fn(async () => 'wb-new'),
}))

const wb = (i: number) => ({ id: `w${i}`, title: `Board ${i}`, updated_ms: 1_700_000_000_000 - i * 1000 }) as unknown as DocSummary

test('the popover caps at POPOVER_CAP, offers New whiteboard and All whiteboards', () => {
  const rows = Array.from({ length: POPOVER_CAP + 3 }, (_, i) => wb(i))
  const html = renderToString(h(WhiteboardsMenu, { rows, active: 'w1', onNew: () => {}, onPick: () => {} }))
  expect(html.match(/data-whiteboard=/g)).toHaveLength(POPOVER_CAP)
  expect(html).toContain('href="/whiteboards/w0"')
  expect(html).not.toContain(`/whiteboards/w${POPOVER_CAP}"`)
  expect(html).toContain('New whiteboard')
  expect(html).toContain('href="/whiteboards"')
  expect(html.replace(/<!-- -->/g, "")).toContain(`All whiteboards (${POPOVER_CAP + 3})`)
})

test('an empty list still offers New whiteboard and All whiteboards', () => {
  const html = renderToString(h(WhiteboardsMenu, { rows: [], onNew: () => {}, onPick: () => {} }))
  expect(html).toContain('New whiteboard')
  expect(html).not.toContain('data-whiteboard=')
  expect(html).toContain('All whiteboards')
})

test('WhiteboardsRow and WhiteboardsRail display the "Boards" label, keep the Presentation icon, and open the /whiteboards popover', async () => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient()
  try {
    await act(async () => {
      root.render(
        h(
          QueryClientProvider,
          { client: qc },
          h(
            SidebarProvider,
            { defaultOpen: true },
            h(WhiteboardsRow),
            h(WhiteboardsRail, { itemClass: 'rail-item', wrap: (t) => t }),
          ),
        ),
      )
    })
    const rowBtn = host.querySelector<HTMLButtonElement>('[data-sidebar="menu-button"][aria-label="Boards"]')!
    expect(rowBtn).not.toBeNull()
    expect(rowBtn.textContent?.trim()).toBe('Boards')
    expect(rowBtn.querySelector('.lucide-presentation')).not.toBeNull()
    expect(rowBtn.getAttribute('data-active')).toBe('true')

    const railBtn = host.querySelector<HTMLButtonElement>('button.rail-item[aria-label="Boards"]')!
    expect(railBtn).not.toBeNull()
    expect(railBtn.querySelector('.lucide-presentation')).not.toBeNull()
    expect(railBtn.getAttribute('data-active')).toBe('true')

    await act(async () => {
      railBtn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }))
    })
    expect(document.querySelector('[data-whiteboards-menu] a[href="/whiteboards"]')).not.toBeNull()
  } finally {
    await act(async () => root.unmount())
    qc.clear()
    host.remove()
  }
})

test('WhiteboardsRow, WhiteboardsRail, and WhiteboardsMenu items are drag sources with /whiteboards pane payloads', async () => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient()
  const ptr = (type: string, clientX: number, clientY: number) =>
    Object.assign(
      new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }),
      { pointerId: 1, pointerType: 'mouse' },
    )
  const dragFrom = async (el: HTMLElement) => {
    usePanes.setState({ drag: null })
    el.setPointerCapture = () => {}
    el.releasePointerCapture = () => {}
    el.hasPointerCapture = () => false
    await act(async () => {
      el.dispatchEvent(ptr('pointerdown', 10, 10))
    })
    await act(async () => {
      el.dispatchEvent(ptr('pointermove', 35, 10))
    })
    const live = usePanes.getState().drag
    await act(async () => {
      el.dispatchEvent(ptr('pointerup', 35, 10))
    })
    usePanes.setState({ drag: null })
    return live
  }

  try {
    await act(async () => {
      root.render(
        h(
          QueryClientProvider,
          { client: qc },
          h(
            SidebarProvider,
            { defaultOpen: true },
            h(WhiteboardsRow),
            h(WhiteboardsRail, { itemClass: 'rail-item', wrap: (t) => t }),
            h(WhiteboardsMenu, { rows: [wb(0)], onNew: () => {}, onPick: () => {} }),
          ),
        ),
      )
    })

    const rowBtn = host.querySelector<HTMLButtonElement>('[data-sidebar="menu-button"][aria-label="Boards"]')!
    expect((await dragFrom(rowBtn))?.payload).toEqual({ kind: 'view', path: '/whiteboards', title: 'Boards' })
    // Trailing click after drag is swallowed so the popover stays closed.
    await act(async () => {
      rowBtn.click()
    })
    expect(document.body.querySelector('[data-slot="popover-content"]')).toBeNull()

    const railBtn = host.querySelector<HTMLButtonElement>('button.rail-item[aria-label="Boards"]')!
    expect((await dragFrom(railBtn))?.payload).toEqual({ kind: 'view', path: '/whiteboards', title: 'Boards' })
    await act(async () => {
      railBtn.click()
    })
    expect(document.body.querySelector('[data-slot="popover-content"]')).toBeNull()

    const item = host.querySelector<HTMLElement>('[data-whiteboard="w0"]')!
    expect((await dragFrom(item))?.payload).toEqual({ kind: 'view', path: '/whiteboards/w0', title: 'Board 0' })

    const allLink = host.querySelector<HTMLElement>('[data-whiteboards-menu] a[href="/whiteboards"]')!
    expect((await dragFrom(allLink))?.payload).toEqual({ kind: 'view', path: '/whiteboards', title: 'Whiteboards' })

    const newBtn = [...host.querySelectorAll<HTMLButtonElement>('[data-whiteboards-menu] button')].find((b) =>
      b.textContent?.includes('New whiteboard'),
    )!
    const newDrag = await dragFrom(newBtn)
    expect(newDrag?.session).toBe('')
    expect(newDrag?.payload).toBeUndefined()
    expect(newDrag?.title).toBe('New whiteboard')
  } finally {
    await act(async () => root.unmount())
    qc.clear()
    host.remove()
  }
})
