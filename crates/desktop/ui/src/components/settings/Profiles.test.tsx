import './test-dom'
import { createElement } from 'react'
import { act } from 'react'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { INSTALLED_SKILLS, buttonByText, builtinCategories, byLabel, click, field, radio, render, skillMetas, summary, type Rendered, type as typeInto } from '@/components/profiles/test-kit'
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileSummary } from '@/rpc/bindings/method.agent.output'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useDrafts } from '@/lib/drafts'
import { useConnection } from '@/store/connection'
import { flush } from './link-test-kit'
import { placeOf, tabShown } from './registry'
import { Profiles } from './Profiles'

const notify = vi.hoisted(() => Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn(), warning: vi.fn() }))
const navigate = vi.hoisted(() => vi.fn())
const api = vi.hoisted(() => ({
  profiles_list: vi.fn(),
  profile_put: vi.fn(),
  profile_delete: vi.fn(),
  profile_measure: vi.fn(),
  agents_list: vi.fn(),
  list_builtins: vi.fn(),
  list_skills: vi.fn(),
  list_mcp: vi.fn(),
  list_tools: vi.fn(),
}))
vi.mock('@/lib/notify', () => ({ notify }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useRouter: () => ({ navigate }) }))

const research = () =>
  summary('research', {
    description: 'Reading and web',
    states: { files: 'included', web: 'on_request' },
    skills: INSTALLED_SKILLS,
    mcp: ['mcp:github'],
    tools: ['grep'],
    token_size: 14_200,
  })
let stored: ProfileSummary[]
let mounted: Rendered | undefined

const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })

beforeEach(() => {
  useConnection.setState({ discovery: legacy() })
  stored = [research(), summary('minimal', { token_size: 800 }), summary('huge', { states: { files: 'included', shell: 'included', web: 'included', browser: 'included', knowledge: 'included', subagents: 'included' }, token_size: 1_250_000 })]
  api.profiles_list.mockImplementation(async () => structuredClone(stored))
  api.profile_put.mockImplementation(async (p: Profile) => ({ name: p.name!, description: p.description, groups: p.groups!, skills: p.skills!, mcp: p.mcp!, tools: p.tools! }))
  api.profile_delete.mockResolvedValue(null)
  api.profile_measure.mockResolvedValue({ token_size: 16_600, measured_bytes: 66_400, everything_size: 42_000, everything_measured_bytes: 168_000, token_model: 'claude-sonnet-4' })
  api.agents_list.mockResolvedValue([])
  api.list_builtins.mockResolvedValue(builtinCategories())
  api.list_skills.mockResolvedValue(skillMetas())
  api.list_mcp.mockResolvedValue([])
  api.list_tools.mockResolvedValue([])
})
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  vi.clearAllMocks()
})

async function open() {
  mounted = await render(createElement(Profiles))
  await flush()
  return mounted.host
}
const heading = (host: HTMLElement) => host.querySelector('section[aria-label="Profile editor"] h3')?.textContent
const rowOf = (host: HTMLElement, name: string) => [...host.querySelectorAll<HTMLButtonElement>('aside li button')].find((b) => b.textContent?.includes(name))!
const alertDialog = () => document.querySelector('[role=alertdialog]')

test('lists the profiles with the engine-measured token size and description', async () => {
  const host = await open()
  const rows = [...host.querySelectorAll('aside li button')].map((b) => b.textContent)
  expect(rows[0]).toContain('research')
  expect(rows[0]).toContain('Reading and web')
  expect(rows[0]).toContain('14.2k tok')
  expect(rows[1]).toContain('800 tok')
  expect(rows[2]).toContain('1.3M tok')
  expect(api.profiles_list).toHaveBeenCalledWith()
})

test('library cards show agents holding each profile, three-state group chips, and measured size', async () => {
  api.agents_list.mockResolvedValue([
    { file: { name: 'writer', title: 'Technical writer', profiles: ['research', 'minimal'] } },
    { file: { name: 'ops', title: 'Operations lead', profiles: ['research'] } },
    { file: { name: 'theuth', title: 'theuth', profiles: null } },
  ])
  const host = await open()
  const researchCard = rowOf(host, 'research')
  const minimalCard = rowOf(host, 'minimal')
  const hugeCard = rowOf(host, 'huge')

  // Holders from agents_list
  expect(researchCard.querySelector('[data-profile-holders]')?.textContent).toContain('ops')
  expect(researchCard.querySelector('[data-profile-holders]')?.textContent).toContain('writer')
  expect(minimalCard.querySelector('[data-profile-holders]')?.textContent).toContain('writer')
  expect(hugeCard.querySelector('[data-profile-holders]')?.textContent).toContain('Not assigned')

  // Three-state group chips with engine labels and data-state
  const chip = (card: HTMLElement, id: string) => card.querySelector(`[data-profile-groups] [data-group="${id}"]`)
  expect(chip(researchCard, 'files')?.getAttribute('data-state')).toBe('included')
  expect(chip(researchCard, 'files')?.textContent).toContain('Files tools')
  expect(chip(researchCard, 'web')?.getAttribute('data-state')).toBe('on_request')
  expect(chip(researchCard, 'web')?.textContent).toContain('Web tools')
  expect(chip(researchCard, 'shell')?.getAttribute('data-state')).toBe('off')
  expect(chip(researchCard, 'shell')?.textContent).toContain('Shell tools')

  // Measured size from engine
  expect(researchCard.textContent).toContain('14.2k tok')
})

test('opens the first profile, selecting another shows its groups from the engine with readable labels', async () => {
  const host = await open()
  expect(heading(host)).toBe('research')
  expect(rowOf(host, 'research').getAttribute('aria-current')).toBe('true')
  expect(radio(host, 'files', 'included').getAttribute('aria-checked')).toBe('true')
  expect(radio(host, 'web', 'on_request').getAttribute('aria-checked')).toBe('true')
  expect(radio(host, 'shell', 'off').getAttribute('aria-checked')).toBe('true')
  // The engine's own label and one-line description (list_builtins), one row per group the engine returned.
  expect(host.textContent).toContain('Files tools')
  expect(host.textContent).toContain('The files group')
  expect(host.querySelectorAll('[role=radiogroup]')).toHaveLength(6)
  await click(rowOf(host, 'huge'))
  expect(heading(host)).toBe('huge')
  expect(radio(host, 'subagents', 'included').getAttribute('aria-checked')).toBe('true')
  await click(rowOf(host, 'minimal'))
  expect(radio(host, 'files', 'off').getAttribute('aria-checked')).toBe('true')
})

test('says what Included, On request and Off mean, and that a change applies from the next session', async () => {
  const host = await open()
  const text = host.textContent!
  expect(text).toMatch(/Included: .*On request: .*Off: /)
  expect(text).toContain('applies from the next session')
  expect(text).toContain('measured by the engine from the real request; updates after save')
})

test('Save sends the one profile object: only non-off groups, skills * when all are on, then shows the re-measured size', async () => {
  const host = await open()
  const save = () => buttonByText(host, 'Save')!
  expect(save().disabled).toBe(true)
  await click(radio(host, 'web', 'included'))
  await click(radio(host, 'files', 'off'))
  expect(save().disabled).toBe(false)
  api.profiles_list.mockImplementation(async () => [{ ...research(), token_size: 15_000, groups: { ...research().groups, web: 'included', files: 'off' } }, ...stored.slice(1)])
  await click(save())
  await flush()
  expect(api.profile_put).toHaveBeenCalledTimes(1)
  expect(api.profile_put).toHaveBeenCalledWith({
    name: 'research',
    description: 'Reading and web',
    groups: { web: 'included' },
    skills: ['*'],
    mcp: ['mcp:github'],
    tools: ['grep'],
  })
  expect(api.profiles_list).toHaveBeenCalledTimes(2)
  expect(host.querySelector('section[aria-label="Profile editor"] header')!.textContent).toContain('15k tok')
  expect(rowOf(host, 'research').textContent).toContain('15k tok')
  // Saved: nothing left to save.
  expect(save().disabled).toBe(true)
  expect(host.textContent).not.toContain('Discard changes')
})

test('the description and pickers are part of the saved profile; an emptied description is sent as null', async () => {
  const host = await open()
  await typeInto(byLabel<HTMLInputElement>(host, 'Add tool'), 'read_file')
  await act(async () => byLabel(host, 'Add tool').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))
  await typeInto(host.querySelector<HTMLInputElement>('input[placeholder="What this profile is for"]')!, '')
  await click(buttonByText(host, 'Save')!)
  await flush()
  expect(api.profile_put).toHaveBeenCalledWith({ name: 'research', description: null, groups: { files: 'included', web: 'on_request' }, skills: ['*'], mcp: ['mcp:github'], tools: ['grep', 'read_file'] })
})

describe('New profile', () => {
  test('validates the name: non-empty, [a-z0-9][a-z0-9_-]*, unique; Create stays disabled until valid', async () => {
    const host = await open()
    await click(buttonByText(host, 'New profile')!)
    const name = field(host, 'Name')
    expect(name.readOnly).toBe(false)
    const create = () => buttonByText(host, 'Create profile')!
    expect(create().disabled).toBe(true)
    const touch = () => act(async () => (name.focus(), name.blur()))
    await touch()
    expect(host.textContent).toContain('Give the profile a name.')
    await typeInto(name, 'Bad Name')
    expect(host.textContent).toContain('Use lowercase letters, digits')
    expect(name.getAttribute('aria-invalid')).toBe('true')
    expect(create().disabled).toBe(true)
    await typeInto(name, 'research')
    expect(host.textContent).toContain('already exists')
    expect(create().disabled).toBe(true)
    await typeInto(name, 'fresh-one_2')
    expect(host.textContent).not.toContain('already exists')
    // A name alone is something to save.
    expect(create().disabled).toBe(false)
    await click(radio(host, 'files', 'included'))
    await click(create())
    await flush()
    expect(api.profile_put).toHaveBeenCalledWith({ name: 'fresh-one_2', description: null, groups: { files: 'included' }, skills: [], mcp: [], tools: [] })
  })

  test('after create the new profile is selected once the list refetch shows it', async () => {
    const host = await open()
    await click(buttonByText(host, 'New profile')!)
    await typeInto(field(host, 'Name'), 'fresh')
    api.profiles_list.mockImplementation(async () => [...stored, summary('fresh', { token_size: 2_000 })])
    await click(buttonByText(host, 'Create profile')!)
    await flush()
    expect(heading(host)).toBe('fresh')
    expect(field(host, 'Name').readOnly).toBe(true)
    expect(rowOf(host, 'fresh').textContent).toContain('2k tok')
  })
})

describe('Duplicate and Start from a template', () => {
  test('Duplicate seeds a new profile from the open one with a unique name and saves via profile_put', async () => {
    const host = await open()
    await click(buttonByText(host, 'Duplicate')!)
    const name = field(host, 'Name')
    expect(name.readOnly).toBe(false)
    expect(name.value).toBe('research-copy')
    expect(radio(host, 'files', 'included').getAttribute('aria-checked')).toBe('true')
    expect(radio(host, 'web', 'on_request').getAttribute('aria-checked')).toBe('true')
    const create = buttonByText(host, 'Create profile')!
    expect(create.disabled).toBe(false)
    await typeInto(name, 'research-v2')
    await click(create)
    await flush()
    expect(api.profile_put).toHaveBeenCalledWith({
      name: 'research-v2',
      description: 'Reading and web',
      groups: { files: 'included', web: 'on_request' },
      skills: ['*'],
      mcp: ['mcp:github'],
      tools: ['grep'],
    })
  })

  test('Start from a template lists only built-in profiles and seeds a new profile from the chosen template', async () => {
    // None built-in: button is hidden.
    const hostNoBuiltins = await open()
    expect(buttonByText(hostNoBuiltins, 'Start from a template')).toBeUndefined()
    await mounted!.unmount()

    stored = [
      summary('coding', { builtin: true, source: 'builtin', description: 'Software dev', states: { files: 'included', shell: 'included' }, token_size: 11_400 }),
      summary('writing', { builtin: true, source: 'builtin', description: 'Drafting docs', states: { knowledge: 'included' }, token_size: 4_200 }),
      research(),
    ]
    const host = await open()
    await click(buttonByText(host, 'Start from a template')!)
    const picker = host.querySelector('[aria-label="Built-in templates"]')!
    expect(picker).not.toBeNull()
    const options = [...picker.querySelectorAll('button')].map((b) => b.textContent)
    expect(options.join('|')).toContain('coding')
    expect(options.join('|')).toContain('writing')
    expect(options.join('|')).not.toContain('research')

    await click([...picker.querySelectorAll('button')].find((b) => b.textContent?.includes('coding'))!)
    const name = field(host, 'Name')
    expect(name.readOnly).toBe(false)
    expect(name.value).toBe('coding-custom')
    expect(radio(host, 'files', 'included').getAttribute('aria-checked')).toBe('true')
    expect(radio(host, 'shell', 'included').getAttribute('aria-checked')).toBe('true')
    await click(buttonByText(host, 'Create profile')!)
    await flush()
    expect(api.profile_put).toHaveBeenCalledWith({
      name: 'coding-custom',
      description: 'Software dev',
      groups: { files: 'included', shell: 'included' },
      skills: [],
      mcp: [],
      tools: [],
    })
  })
})

test('an existing profile’s name is read-only', async () => {
  const host = await open()
  expect(field(host, 'Name').readOnly).toBe(true)
})

test('Delete asks once, states what happens, and calls profile_delete with the name', async () => {
  const host = await open()
  await click(buttonByText(host, 'Delete')!)
  expect(api.profile_delete).not.toHaveBeenCalled()
  expect(alertDialog()!.textContent).toContain('Delete “research”?')
  expect(alertDialog()!.textContent).toContain('cannot be undone')
  api.profiles_list.mockImplementation(async () => stored.slice(1))
  await click(buttonByText(alertDialog() as HTMLElement, 'Delete profile')!)
  await flush()
  expect(api.profile_delete).toHaveBeenCalledWith('research')
  expect(rowOf(host, 'research')).toBeUndefined()
  expect(heading(host)).toBe('minimal')
})

test('an engine error stays inline next to the form and is not a toast', async () => {
  const host = await open()
  api.profile_put.mockRejectedValue(new Error('unknown tool group `nope`'))
  await click(radio(host, 'web', 'included'))
  await click(buttonByText(host, 'Save')!)
  await flush()
  const alert = host.querySelector('[role=alert]')!
  expect(alert.textContent).toContain('Could not save: unknown tool group `nope`')
  expect(notify.error).not.toHaveBeenCalled()
  // Still dirty and editable: nothing was lost.
  expect(buttonByText(host, 'Save')!.disabled).toBe(false)
  // Editing again clears the stale error.
  await click(radio(host, 'web', 'off'))
  expect(host.querySelector('[role=alert]')).toBeNull()
})

test('unsaved changes are not lost on a switch: the owner is asked, Keep editing stays, Discard goes', async () => {
  const host = await open()
  await click(radio(host, 'shell', 'included'))
  await click(rowOf(host, 'minimal'))
  expect(alertDialog()!.textContent).toContain('Discard unsaved changes?')
  await click(buttonByText(alertDialog() as HTMLElement, 'Keep editing')!)
  expect(heading(host)).toBe('research')
  expect(radio(host, 'shell', 'included').getAttribute('aria-checked')).toBe('true')
  await click(rowOf(host, 'minimal'))
  await click(buttonByText(alertDialog() as HTMLElement, 'Discard changes')!)
  expect(heading(host)).toBe('minimal')
  await click(rowOf(host, 'research'))
  expect(radio(host, 'shell', 'off').getAttribute('aria-checked')).toBe('true')
})

test('loading, empty and error states', async () => {
  api.profiles_list.mockReturnValue(new Promise(() => undefined))
  mounted = await render(createElement(Profiles))
  expect(mounted.host.querySelector('[role=status]')!.textContent).toContain('Loading profiles')
  await mounted.unmount()

  api.profiles_list.mockResolvedValue([])
  const empty = await open()
  expect(empty.textContent).toContain('No profiles yet')
  expect(empty.textContent).toContain('Pick a profile, or create one.')
  await mounted!.unmount()

  api.profiles_list.mockRejectedValue(new Error('engine down'))
  const failed = await open()
  expect(failed.querySelector('[role=alert]')!.textContent).toContain('Could not load profiles: engine down')
  expect(buttonByText(failed, 'Try again')).toBeDefined()
})

test('with no profile yet the groups still come from the engine catalog, so the first one can be created', async () => {
  api.profiles_list.mockResolvedValue([])
  const host = await open()
  await click(buttonByText(host, 'New profile')!)
  expect(host.querySelectorAll('[role=radiogroup]')).toHaveLength(6)
})

describe('gating', () => {
  const without: Discovery = { ...disconnected(), phase: 'ready', document: { methods: [{ name: 'list_models' }], 'x-theuth': { subscriptions: [], events: [] } } as never }

  test('an engine without profiles_list shows one line and makes no profile call', async () => {
    useConnection.setState({ discovery: without })
    const host = await open()
    expect(host.textContent).toContain('Profiles need a newer engine')
    expect(host.querySelector('button')).toBeNull()
    expect(api.profiles_list).not.toHaveBeenCalled()
  })

  test('the Settings tab is hidden on that engine and shown on one that has the three methods', () => {
    const { category, tab } = placeOf('profiles')!
    expect(tabShown(category, tab, without)).toBe(false)
    const has: Discovery = { ...without, document: { methods: ['profiles_list', 'profile_put', 'profile_delete'].map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never }
    expect(tabShown(category, tab, has)).toBe(true)
  })
})

describe('Describe it and let theuth draft it', () => {
  const withMethods = (...names: string[]): Discovery => ({
    ...disconnected(),
    phase: 'ready',
    document: { methods: names.map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never,
  })

  test('opens a new chat pre-filled with a profile_draft request when supported', async () => {
    useConnection.setState({ discovery: withMethods('profiles_list', 'profile_put', 'profile_delete', 'profile_draft_decide', 'list_builtins', 'list_skills') })
    useDrafts.getState().set('', { text: '', pastes: new Map() })
    const host = await open()
    const btn = buttonByText(host, 'Describe it and let theuth draft it')
    expect(btn).toBeDefined()
    await click(btn!)
    expect(useDrafts.getState().by['']?.text).toContain('profile_draft')
    expect(navigate).toHaveBeenCalledWith({ to: '/new' })
  })

  test('hidden when the engine does not advertise profile_draft', async () => {
    useConnection.setState({ discovery: withMethods('profiles_list', 'profile_put', 'profile_delete', 'list_builtins', 'list_skills') })
    const host = await open()
    expect(buttonByText(host, 'Describe it and let theuth draft it')).toBeUndefined()
  })
})

describe('Live token delta via profile_measure', () => {
  const waitDebounce = async () => {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 260))
    })
    await flush()
  }

  test('group toggle, skill/MCP/tool pick and remove show debounced engine-measured delta before Save', async () => {
    api.profile_measure.mockImplementation(async (p: Profile) => {
      const groups = Object.values(p.groups ?? {}).filter((s) => s === 'included').length
      const skills = (p.skills ?? []).length
      const mcp = (p.mcp ?? []).length
      const tools = (p.tools ?? []).length
      const token_size = 10_000 + groups * 2_000 + skills * 600 + mcp * 1_200 + tools * 400
      return { token_size, measured_bytes: token_size * 4, everything_size: 40_000, everything_measured_bytes: 160_000, token_model: 'claude-sonnet-4' }
    })
    const host = await open()
    // Clean saved profile: no profile_measure call yet.
    expect(api.profile_measure).not.toHaveBeenCalled()

    // 1. Rapid group toggles coalesce into one debounced call; research starts at 14_200.
    await click(radio(host, 'web', 'included'))
    await click(radio(host, 'shell', 'included'))
    expect(api.profile_measure).not.toHaveBeenCalled()
    await waitDebounce()
    expect(api.profile_measure).toHaveBeenCalledTimes(1)
    // 3 included groups (files, web, shell), 1 skill (*), 1 mcp, 1 tool -> 10000 + 6000 + 600 + 1200 + 400 = 18_200 (+4k tok vs 14.2k)
    expect(host.querySelector('[data-token-delta]')?.textContent).toContain('+4k tok')
    expect(host.textContent).toContain('18.2k tok')
    expect(api.profile_put).not.toHaveBeenCalled()

    // 2. Picking a single tool updates delta before Save.
    await typeInto(byLabel<HTMLInputElement>(host, 'Add tool'), 'read_file')
    await act(async () => byLabel(host, 'Add tool').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))
    await waitDebounce()
    expect(api.profile_measure).toHaveBeenCalledTimes(2)
    // +400 -> 18_600 (+4.4k tok)
    expect(host.querySelector('[data-token-delta]')?.textContent).toContain('+4.4k tok')

    // 3. Removing that single tool updates delta again.
    await click(byLabel(host, 'Remove read_file from single tools'))
    await waitDebounce()
    expect(api.profile_measure).toHaveBeenCalledTimes(3)
    expect(host.querySelector('[data-token-delta]')?.textContent).toContain('+4k tok')

    // 4. Adding an MCP server updates delta.
    await typeInto(byLabel<HTMLInputElement>(host, 'Add MCP server'), 'linear')
    await act(async () => byLabel(host, 'Add MCP server').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))
    await waitDebounce()
    expect(api.profile_measure).toHaveBeenCalledTimes(4)
    // +1200 -> 19_400 (+5.2k tok)
    expect(host.querySelector('[data-token-delta]')?.textContent).toContain('+5.2k tok')

    // 5. Removing an MCP server updates delta.
    await click(byLabel(host, 'Remove linear from mcp servers'))
    await waitDebounce()
    expect(api.profile_measure).toHaveBeenCalledTimes(5)
    expect(host.querySelector('[data-token-delta]')?.textContent).toContain('+4k tok')

    // 6. Toggling skills off (uncheck All skills) updates delta.
    const allSkillsBox = host.querySelector<HTMLInputElement>('[aria-label="Skills"] input[type="checkbox"]')!
    await click(allSkillsBox)
    await waitDebounce()
    expect(api.profile_measure).toHaveBeenCalledTimes(6)
    // 0 skills -> 17_600 (+3.4k tok)
    expect(host.querySelector('[data-token-delta]')?.textContent).toContain('+3.4k tok')
    expect(api.profile_put).not.toHaveBeenCalled()
  })

  test('an engine without profile_measure makes no profile_measure call and shows no estimated delta', async () => {
    useConnection.setState({
      discovery: {
        ...disconnected(),
        phase: 'ready',
        document: { methods: ['profiles_list', 'profile_put', 'profile_delete', 'list_builtins', 'list_skills'].map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never,
      },
    })
    const host = await open()
    await click(radio(host, 'web', 'included'))
    await waitDebounce()
    expect(api.profile_measure).not.toHaveBeenCalled()
    expect(host.querySelector('[data-token-delta]')).toBeNull()
  })
})

describe('phone', () => {
  const real = window.matchMedia
  beforeEach(() => {
    window.matchMedia = (() => ({ matches: true, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} })) as never
  })
  afterEach(() => {
    window.matchMedia = real
  })

  test('the list comes first; opening a profile is a full-screen sheet on the safe-chrome primitive, Back closes it', async () => {
    const host = await open()
    expect(host.querySelector('[data-mobile-screen]')).toBeNull()
    expect(host.querySelector('section[aria-label="Profile editor"]')).toBeNull()
    await click(rowOf(host, 'minimal'))
    const sheet = host.querySelector<HTMLElement>('[data-mobile-screen]')!
    expect(sheet).not.toBeNull()
    expect(sheet.querySelector('[data-safe-chrome]')).not.toBeNull()
    expect(sheet.getAttribute('role')).toBe('dialog')
    expect(sheet.querySelector('h3')!.textContent).toBe('minimal')
    expect(host.querySelector('[inert]')).not.toBeNull()
    await click(byLabel(sheet, 'Back to profiles'))
    expect(host.querySelector('[data-mobile-screen]')).toBeNull()
    expect(host.querySelector('[inert]')).toBeNull()
  })

  test('Escape closes the sheet, and a dirty sheet asks first', async () => {
    const host = await open()
    await click(rowOf(host, 'minimal'))
    await click(radio(host, 'files', 'included'))
    await act(async () => host.querySelector('[data-mobile-screen]')!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
    expect(alertDialog()!.textContent).toContain('Discard unsaved changes?')
    await click(buttonByText(alertDialog() as HTMLElement, 'Discard changes')!)
    expect(host.querySelector('[data-mobile-screen]')).toBeNull()
  })
})
