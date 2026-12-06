import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Popout from '@/lib/popout'
import { usePanes, type WorkspaceRecord } from '@/lib/panes'
import { SessionMenu, type SessionActions } from './SessionItem'

vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }))
vi.mock('@/lib/meeting-link', () => ({ useMeetingForSession: () => null, openMeeting: vi.fn() }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: () => false, openPopout: vi.fn() }))
const projects = vi.hoisted(() => ({ list: [] as string[] }))
vi.mock('@/components/chat/ProjectPicker', () => ({ useProjects: () => projects.list }))

const space = (id: string, name: string, list: string[], status: 'active' | 'archived' = 'active'): WorkspaceRecord => ({ id, name, status, projects: list, layout: null })
const SPACES = [
  { id: 'main', name: 'Main', layout: null, projects: null },
  space('ws-1', '4aDay', ['alpha']),
  space('ws-2', 'Work', ['alpha', 'beta', 'delta']),
  space('ws-3', 'Side', []),
  space('ws-4', 'Old', ['gamma'], 'archived'),
]

const move = vi.fn()
let unmount = async () => {}
async function mount(project: string | null) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const actions = { move, pin: vi.fn(), archive: vi.fn(), take: vi.fn(), remove: vi.fn(), rename: vi.fn() } as unknown as SessionActions
  await act(async () =>
    root.render(
      h(QueryClientProvider, { client: new QueryClient() }, h(SessionMenu, {
        id: 's1', shown: 'Chat', pinned: false, archived: false, project, here: true, actions, open: true, onOpenChange: () => {},
        confirming: false, onConfirmingChange: () => {}, onEdit: () => {}, trigger: h('button', null, '⋯'),
      })),
    ),
  )
  unmount = async () => act(async () => root.unmount())
}
const rows = () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
/** A row by its label: the first span of a hinted row, else its whole text. */
const row = (label: string) => rows().find((m) => (m.querySelector('span')?.textContent ?? m.textContent) === label)!
const open = (label: string) => act(async () => void row(label).dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true })))
const click = (label: string) => act(async () => void row(label).dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true })))
const hint = (label: string) => row(label).querySelectorAll('span')[1]?.textContent ?? null

beforeEach(() => {
  vi.clearAllMocks()
  projects.list = ['alpha', 'beta', 'gamma']
  usePanes.setState({ workspaces: SPACES })
})
afterEach(async () => {
  await unmount()
  document.body.innerHTML = ''
})

test('Move to project hints the custom Spaces of each project, none for an unfiled one, and still leaves out the current project', async () => {
  await mount('beta')
  await open('Move to project')
  expect(row('alpha').getAttribute('aria-label')).toBe('alpha, in 4aDay, Work')
  expect(row('alpha').getAttribute('title')).toBe('alpha, in 4aDay, Work')
  expect(hint('alpha')).toBe('in 4aDay, Work')
  expect(row('gamma')).toBeDefined()
  expect(hint('gamma')).toBeNull()
  expect(row('gamma').getAttribute('aria-label')).toBeNull()
  expect(rows().some((m) => m.textContent?.startsWith('beta'))).toBe(false)
  expect(row('New project…')).toBeDefined()
  await click('alpha')
  expect(move).toHaveBeenCalledWith('alpha')
})

test('Move to space: a single-project Space moves the chat straight to its project', async () => {
  await mount(null)
  await open('Move to space')
  expect(rows().map((m) => m.querySelector('span')?.textContent).filter(Boolean)).toEqual(['4aDay', 'Work', 'Side'])
  expect(hint('4aDay')).toBe('alpha')
  await click('4aDay')
  expect(move).toHaveBeenCalledExactlyOnceWith('alpha')
})

test('Move to space: a several-project Space lists its projects (the current one disabled) and picking one moves the chat', async () => {
  await mount('beta')
  await open('Move to space')
  expect(hint('Work')).toBe('3 projects')
  await open('Work')
  expect(row('alpha').getAttribute('aria-disabled')).toBeNull()
  expect(row('beta').getAttribute('aria-disabled')).toBe('true')
  expect(hint('beta')).toBe('current')
  expect(row('delta')).toBeDefined()
  await click('beta')
  expect(move).not.toHaveBeenCalled()
  await click('delta')
  expect(move).toHaveBeenCalledExactlyOnceWith('delta')
})

test('Move to space: an empty Space and the Space the chat already sits in are disabled', async () => {
  await mount('alpha')
  await open('Move to space')
  expect(row('Side').getAttribute('aria-disabled')).toBe('true')
  expect(hint('Side')).toBe('no projects')
  expect(row('4aDay').getAttribute('aria-disabled')).toBe('true')
  expect(hint('4aDay')).toBe('already here')
  await click('Side')
  await click('4aDay')
  expect(move).not.toHaveBeenCalled()
})

test('without a custom Space (Main and archived ones do not count) there is no Move to space entry', async () => {
  usePanes.setState({ workspaces: [SPACES[0]!, space('ws-4', 'Old', ['gamma'], 'archived')] })
  await mount(null)
  expect(rows().some((m) => m.textContent === 'Move to space')).toBe(false)
  expect(row('Move to project')).toBeDefined()
})
