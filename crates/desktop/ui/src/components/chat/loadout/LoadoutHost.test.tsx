import '@/components/settings/test-dom'
import { createElement, createRef, type RefObject } from 'react'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { buttonByText, builtinCategories, click, render, summary, type Rendered } from '@/components/profiles/test-kit'
import { flush } from '@/components/settings/link-test-kit'
import type { SessionLoadout, SessionLoadoutInfo } from '@/rpc/bindings/method.agent.output'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { LoadoutChip, LoadoutHost } from './LoadoutHost'
import { loadoutLabel, lockedToEverything, neverEntries } from './queries'

const api = vi.hoisted(() => ({
  session_loadout: vi.fn(),
  session_restart_with_profiles: vi.fn(),
  profiles_list: vi.fn(),
  list_builtins: vi.fn(),
}))
const navigate = vi.hoisted(() => vi.fn())
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))

const SESSION = '0194c5a2-0000-7000-8000-000000000001'
const FROZEN = Date.UTC(2026, 11, 9, 8, 30)
const LOADED = Date.UTC(2026, 11, 9, 9, 15)

const loadout = (over: Partial<SessionLoadout> = {}): SessionLoadout => ({
  all_mcp: false,
  all_skills: false,
  extra_tools: [],
  frozen_at_ms: FROZEN,
  groups: { files: 'included', shell: 'on_request', web: 'on_request', browser: 'off', knowledge: 'off', subagents: 'off' },
  is_everything: false,
  loaded_on_request: [],
  mcp_servers: [],
  never_all_mcp: false,
  never_groups: [],
  never_mcp: [],
  never_tools: [],
  profiles: ['research', 'minimal'],
  skills: [],
  ...over,
})
const info = (over: Partial<SessionLoadout> = {}, events: SessionLoadoutInfo['events'] = []): SessionLoadoutInfo => ({ session: SESSION, loadout: loadout(over), events })

const everything = (): Partial<SessionLoadout> => ({
  is_everything: true,
  profiles: [],
  all_mcp: true,
  all_skills: true,
  groups: Object.fromEntries(['files', 'shell', 'web', 'browser', 'knowledge', 'subagents'].map((g) => [g, 'included'])),
})

/** A ready engine that offers only `methods`. */
const engineWith = (...methods: string[]): Discovery => ({ ...disconnected(), phase: 'ready', document: { methods: methods.map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never })

let mounted: Rendered | undefined
let stubbed: (() => void) | undefined

/** `matches` for every media query: a phone is the `max-width: 767px` one. */
function stubMedia(matches: boolean) {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({ matches, media: query, onchange: null, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, dispatchEvent: () => false })) as typeof window.matchMedia
  stubbed = () => {
    window.matchMedia = prev
  }
}

function Harness({ locked = false, running = false, header }: { locked?: boolean; running?: boolean; header: RefObject<HTMLElement | null> }) {
  return createElement(LoadoutHost, { session: SESSION, header, chipRef: createRef<HTMLButtonElement>(), open: true, onOpenChange: () => {}, locked, running })
}

async function open(over: { locked?: boolean; running?: boolean } = {}) {
  const header = createRef<HTMLElement>()
  mounted = await render(createElement('div', null, createElement('header', { ref: header }), createElement(Harness, { ...over, header })))
  await flush()
}

const dialog = () => document.querySelector<HTMLElement>('[role=dialog]')!
const section = (title: string) => document.querySelector<HTMLElement>(`section[aria-label="${title}"]`)
const texts = (root: ParentNode, selector: string) => [...root.querySelectorAll(selector)].map((e) => e.textContent)

beforeEach(() => {
  useConnection.setState({ discovery: { ...disconnected(), phase: 'legacy' } })
  api.session_loadout.mockResolvedValue(info())
  api.session_restart_with_profiles.mockResolvedValue({ old_session: SESSION, new_session: 'new-session-1', loadout: loadout({ profiles: ['research'] }) })
  api.profiles_list.mockResolvedValue([summary('research', { token_size: 14_200 }), summary('minimal', { token_size: 800 }), summary('writing', { token_size: 3_100 })])
  api.list_builtins.mockResolvedValue(builtinCategories())
})
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  stubbed?.()
  stubbed = undefined
  document.body.innerHTML = ''
  vi.clearAllMocks()
})

describe('loadout view', () => {
  test('shows the source profiles as chips, each group read-only at its frozen state, and when it froze', async () => {
    await open()
    expect(api.session_loadout).toHaveBeenCalledWith(SESSION)
    expect(texts(dialog(), '[aria-label="Profiles"] li')).toEqual(['research', 'minimal'])
    const state = (g: string) => dialog().querySelector(`[data-group="${g}"] [data-state]`)
    expect([state('files')?.textContent, state('shell')?.textContent, state('browser')?.textContent]).toEqual(['Included', 'On request', 'Off'])
    // The engine's own labels (list_builtins), not names made up here; nothing in it is a control.
    expect(dialog().querySelector('[data-group="files"]')?.textContent).toContain('Files tools')
    expect(dialog().querySelector('[role=radio], [role=radiogroup], input, select')).toBeNull()
    const when = dialog().querySelector('time[datetime]')!
    expect(when.getAttribute('datetime')).toBe(new Date(FROZEN).toISOString())
    expect(dialog().textContent).toContain('Frozen at')
  })

  test('says plainly that a chat runs on Everything, with no per-group list', async () => {
    api.session_loadout.mockResolvedValue(info(everything()))
    await open()
    expect(dialog().textContent).toContain('This chat runs on Everything')
    expect(dialog().querySelector('[data-group]')).toBeNull()
    expect(section('Loaded on request')).toBeNull()
    expect(section('Skills')).toBeNull()
  })

  test('lists what was loaded on request with its time, the never lists, extra tools, skills and MCP servers', async () => {
    api.session_loadout.mockResolvedValue(
      info(
        {
          loaded_on_request: [{ group: 'web', loaded_at_ms: LOADED }],
          never_groups: ['browser'],
          never_tools: ['shell_exec'],
          never_mcp: ['github'],
          extra_tools: ['grep'],
          skills: ['rust', 'k8s'],
          mcp_servers: ['linear'],
        },
        [{ id: 1, event_kind: 'load_group', group_name: 'web', loaded_at_ms: LOADED, detail: 'asked by the agent' }],
      ),
    )
    await open()
    const loaded = section('Loaded on request')!
    expect(loaded.querySelectorAll('[data-loaded]')).toHaveLength(1)
    expect(loaded.querySelector('[data-loaded="web"]')?.textContent).toContain('Web tools')
    expect(loaded.querySelector('time')?.getAttribute('datetime')).toBe(new Date(LOADED).toISOString())
    // The event log adds its detail to the same row instead of listing the load twice.
    expect(loaded.textContent).toContain('asked by the agent')
    const never = section('Never available')!
    expect([texts(never, '[aria-label="Never groups"] li'), texts(never, '[aria-label="Never tools"] li'), texts(never, '[aria-label="Never MCP servers"] li')]).toEqual([['Browser tools'], ['shell_exec'], ['github']])
    expect(texts(section('Extra tools')!, 'li')).toEqual(['grep'])
    expect(texts(section('Skills')!, 'li')).toEqual(['rust', 'k8s'])
    expect(texts(section('MCP servers')!, 'li')).toEqual(['linear'])
  })

  test('all skills, all MCP, never every MCP, and nothing loaded yet are each said in words', async () => {
    api.session_loadout.mockResolvedValue(info({ all_skills: true, all_mcp: true, never_all_mcp: true }))
    await open()
    expect(section('Skills')?.textContent).toContain('All skills')
    expect(section('MCP servers')?.textContent).toContain('All MCP servers')
    expect(texts(section('Never available')!, '[aria-label="Never MCP"] li')).toEqual(['All MCP servers'])
    // Groups are on request but none loaded: an empty log, not a missing section.
    expect(section('Loaded on request')?.textContent).toContain('Nothing loaded yet')
  })

  test('an engine without session_loadout gets a plain note and no call', async () => {
    useConnection.setState({ discovery: engineWith('list_builtins', 'profiles_list') })
    await open()
    expect(dialog().textContent).toContain('needs a newer engine')
    expect(api.session_loadout).not.toHaveBeenCalled()
  })

  test('an engine error is shown with Try again, which asks again', async () => {
    api.session_loadout.mockRejectedValueOnce(new Error('unknown session'))
    await open()
    expect(dialog().querySelector('[role=alert]')?.textContent).toContain('unknown session')
    await click(buttonByText(dialog(), 'Try again')!)
    await flush()
    expect(api.session_loadout).toHaveBeenCalledTimes(2)
    expect(dialog().querySelector('[role=alert]')).toBeNull()
  })
})

describe('restart with profiles', () => {
  const choose = () => document.querySelector<HTMLElement>('[role=dialog][aria-label="Restart with profiles"], [role=dialog]:has([aria-label="Profiles"] button)')!
  const chip = (name: string) => [...choose().querySelectorAll<HTMLButtonElement>('[aria-label="Profiles"] button')].find((b) => b.textContent?.startsWith(name))!
  const primary = () => [...choose().querySelectorAll('button')].find((b) => /^Restart this chat|^Pick at least/.test(b.textContent ?? ''))!

  async function openRestart(over: { locked?: boolean; running?: boolean } = {}) {
    await open(over)
    await click(buttonByText(dialog(), 'Restart with profiles…')!)
    await flush()
  }

  test('preselects the current profiles with their token sizes; toggling changes the button; pressing it sends positional params and opens the new chat', async () => {
    await openRestart()
    expect(chip('research').getAttribute('aria-pressed')).toBe('true')
    expect(chip('minimal').getAttribute('aria-pressed')).toBe('true')
    expect(chip('writing').getAttribute('aria-pressed')).toBe('false')
    expect(chip('research').textContent).toContain('14.2k tok')
    expect(primary().textContent).toBe('Restart this chat with 2 profiles')
    expect(choose().textContent).toContain('A change applies from the next session')
    expect(choose().textContent).toContain('This chat is archived')

    await click(chip('minimal'))
    expect(primary().textContent).toBe('Restart this chat with 1 profile')
    await click(chip('writing'))
    await click(primary())
    await flush()
    expect(api.session_restart_with_profiles).toHaveBeenCalledTimes(1)
    expect(api.session_restart_with_profiles).toHaveBeenCalledWith(SESSION, ['research', 'writing'], null, null)
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'new-session-1' } })
  })

  test('a restart carries what this chat never allowed, and sends no tools_extra', async () => {
    api.session_loadout.mockResolvedValue(info({ never_groups: ['browser'], never_tools: ['shell_exec'], never_mcp: ['github'], extra_tools: ['grep'] }))
    await openRestart()
    await click(primary())
    await flush()
    expect(api.session_restart_with_profiles).toHaveBeenCalledWith(SESSION, ['research', 'minimal'], null, ['cat:browser', 'tool:shell_exec', 'mcp:github'])
  })

  test('no profile picked: the button says so and is disabled; a running turn is announced', async () => {
    await openRestart({ running: true })
    await click(chip('research'))
    await click(chip('minimal'))
    expect(primary().textContent).toBe('Pick at least one profile')
    expect(primary().disabled).toBe(true)
    expect(choose().textContent).toContain('The turn in progress is stopped')
  })

  test("the engine's refusal shows inline and the chat does not navigate", async () => {
    api.session_restart_with_profiles.mockRejectedValueOnce(new Error('root theuth desk always resolves to Everything; narrower profiles are refused'))
    await openRestart()
    await click(primary())
    await flush()
    expect(choose().querySelector('[role=alert]')?.textContent).toContain('root theuth desk always resolves to Everything')
    expect(navigate).not.toHaveBeenCalled()
    expect(primary().disabled).toBe(false)
  })

  test('a chat that always runs on Everything cannot be restarted: disabled, with the reason beside it', async () => {
    api.session_loadout.mockResolvedValue(info(everything()))
    await open({ locked: true })
    const button = buttonByText(dialog(), 'Restart with profiles…')!
    expect(button.disabled).toBe(true)
    const why = document.getElementById(button.getAttribute('aria-describedby')!)!
    expect(why.textContent).toContain('This chat always runs on Everything')
    expect(api.profiles_list).not.toHaveBeenCalled()
  })

  test('an engine without the restart methods shows the loadout and no action', async () => {
    useConnection.setState({ discovery: engineWith('session_loadout', 'list_builtins', 'profiles_list') })
    await open()
    expect(dialog().textContent).toContain('Frozen at')
    expect(buttonByText(dialog(), 'Restart with profiles…')).toBeUndefined()
  })
})

describe('on a phone', () => {
  test('the loadout and the restart form are full-screen sheets built on MobileScreen, one over the other', async () => {
    stubMedia(true)
    await open()
    const screens = () => document.querySelectorAll('[data-mobile-screen]')
    expect(screens()).toHaveLength(1)
    const sheet = screens()[0]!
    expect(sheet.getAttribute('role')).toBe('dialog')
    // The primitive's own markers: its edge-to-edge background layer and the inset-carrying content layer.
    expect(sheet.querySelector('[data-safe-chrome-background]')).not.toBeNull()
    expect(sheet.querySelector('[data-safe-chrome]')).not.toBeNull()
    expect(document.querySelector('[data-radix-popper-content-wrapper]')).toBeNull()
    expect(sheet.textContent).toContain('Frozen at')

    await click(buttonByText(sheet as HTMLElement, 'Restart with profiles…')!)
    await flush()
    expect(screens()).toHaveLength(2)
    expect(sheet.hasAttribute('inert')).toBe(true)
    const form = screens()[1] as HTMLElement
    expect(form.getAttribute('aria-label')).toBe('Restart with profiles')
    await click(buttonByText(form, 'Restart this chat with 2 profiles')!)
    await flush()
    expect(api.session_restart_with_profiles).toHaveBeenCalledWith(SESSION, ['research', 'minimal'], null, null)
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'new-session-1' } })
  })
})

describe('what the engine locks', () => {
  const row = (over: Partial<Parameters<typeof lockedToEverything>[0] & object> = {}) => ({ parent: null, desk: null, kind: 'chat' as const, stream_of: null, ...over })
  test('only the root theuth desk is locked; owner chats, subagents, desk agents and streams are not', () => {
    expect(lockedToEverything(row({ desk: 'theuth', kind: 'system' }))).toBe(true)
    expect(lockedToEverything(row({ desk: 'theuth' }))).toBe(true)
    expect(lockedToEverything(row())).toBe(false)
    expect(lockedToEverything(row({ kind: 'ask' }))).toBe(false)
    expect(lockedToEverything(row({ parent: 'p1', desk: 'theuth' }))).toBe(false)
    expect(lockedToEverything(row({ parent: 'p1' }))).toBe(false)
    expect(lockedToEverything(row({ desk: 'ops' }))).toBe(false)
    expect(lockedToEverything(row({ stream_of: 's1', kind: 'stream' }))).toBe(false)
    expect(lockedToEverything(row({ kind: 'advisor' }))).toBe(false)
    expect(lockedToEverything(undefined)).toBe(false)
  })

  test('the never list is rebuilt in the engine\'s entry forms', () => {
    expect(neverEntries({ never_groups: [], never_tools: [], never_mcp: [], never_all_mcp: false })).toEqual([])
    expect(neverEntries({ never_groups: ['web'], never_tools: ['x'], never_mcp: ['a', 'b'], never_all_mcp: false })).toEqual(['cat:web', 'tool:x', 'mcp:a', 'mcp:b'])
    expect(neverEntries({ never_groups: [], never_tools: [], never_mcp: ['a'], never_all_mcp: true })).toEqual(['mcp:*'])
  })
})

describe('session header chip', () => {
  test('formats stacked profile names as readable names ("Coding + Testing"), not a generic label', () => {
    expect(loadoutLabel({ is_everything: false, profiles: ['coding', 'testing'] })).toBe('Coding + Testing')
    expect(loadoutLabel({ is_everything: false, profiles: ['docs-and-slides'] })).toBe('Docs and slides')
    expect(loadoutLabel({ is_everything: false, profiles: ['3d-modeling'] })).toBe('3D modeling')
    expect(loadoutLabel({ is_everything: true, profiles: [] })).toBe('Everything')
  })

  test('LoadoutChip renders the stacked profile names with title and accessible label', async () => {
    api.session_loadout.mockResolvedValue(info({ profiles: ['coding', 'testing'] }))
    const ref = createRef<HTMLButtonElement>()
    mounted = await render(createElement(LoadoutChip, { session: SESSION, open: false, onToggle: () => {}, buttonRef: ref }))
    await flush()
    const chip = mounted.host.querySelector<HTMLButtonElement>('button')!
    expect(chip.textContent).toBe('Coding + Testing')
    expect(chip.getAttribute('title')).toBe('Coding + Testing')
    expect(chip.getAttribute('aria-label')).toBe('Session loadout: Coding + Testing')
  })
})
