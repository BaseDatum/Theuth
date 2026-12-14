import '@/components/settings/test-dom'
import { createElement } from 'react'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { buttonByText, builtinCategories, click, field, radio, render, skillMetas, summary, type Rendered, type as typeInto } from '@/components/profiles/test-kit'
import { flush } from '@/components/settings/link-test-kit'
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileDraftChoice } from '@/rpc/bindings/method.roster.input'
import type { ProfileDraftCard as ProfileDraftPayload, ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import type { Entry } from '@/store/sessions'
import { ProfileDraftCard } from './ProfileDraftCard'
import { parseProfileDraftCard } from './profile-draft'

type ToolEntry = Extract<Entry, { kind: 'tool' }>

const api = vi.hoisted(() => ({
  profiles_list: vi.fn(),
  profile_draft_decide: vi.fn(),
  profile_measure: vi.fn(),
  list_builtins: vi.fn(),
  list_skills: vi.fn(),
  list_mcp: vi.fn(),
  list_tools: vi.fn(),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const DRAFT_3D: ProfileDraftPayload = {
  draft_id: 'pd-3dprint00001',
  name: '3d-printing',
  description: 'CAD modeling, STL slicing, and OctoPrint printer control',
  groups: { files: 'included', shell: 'included', web: 'on_request', browser: 'off', knowledge: 'on_request', subagents: 'off' },
  skills: ['openscad', 'slicing'],
  mcp: ['mcp:octoprint'],
  tools: ['read_file'],
  assign_to: 'maker',
  exists: false,
  token_size: 12_400,
  measured_bytes: 49_600,
  everything_token_size: 42_000,
  everything_measured_bytes: 168_000,
  token_model: 'claude-sonnet-4',
}

const toolFor = (over: Partial<ToolEntry> = {}): ToolEntry => ({
  kind: 'tool',
  id: 't1',
  callId: 'c1',
  name: 'profile_draft',
  args: {
    name: DRAFT_3D.name,
    description: DRAFT_3D.description,
    groups: DRAFT_3D.groups,
    skills: DRAFT_3D.skills,
    mcp: DRAFT_3D.mcp,
    tools: DRAFT_3D.tools,
    assign_to: DRAFT_3D.assign_to,
  },
  pending: false,
  child: false,
  result: {
    isError: false,
    files: [],
    output: JSON.stringify(DRAFT_3D),
  },
  ...over,
})

const legacy = (): Discovery => ({ ...disconnected(), phase: 'legacy' })

let mounted: Rendered | undefined
beforeEach(() => {
  useConnection.setState({ discovery: legacy() })
  api.profiles_list.mockResolvedValue([summary('research', { token_size: 14_200 })])
  api.list_builtins.mockResolvedValue(builtinCategories())
  api.list_skills.mockResolvedValue(skillMetas())
  api.list_mcp.mockResolvedValue([])
  api.list_tools.mockResolvedValue([])
  api.profile_measure.mockResolvedValue({
    token_size: 15_100,
    everything_size: 42_000,
    measured_bytes: 60_400,
    everything_measured_bytes: 168_000,
    token_model: 'claude-sonnet-4',
  })
  api.profile_draft_decide.mockImplementation(
    async (draftId: string, choice: ProfileDraftChoice, assignTo: string | null, edited: Profile | null): Promise<ProfileDraftDecideResult> => ({
      draft_id: draftId,
      choice,
      saved_profile: choice === 'discard' ? null : (edited?.name ?? DRAFT_3D.name),
      profile:
        choice === 'discard'
          ? null
          : {
              name: edited?.name ?? DRAFT_3D.name,
              description: edited?.description ?? DRAFT_3D.description,
              groups: edited?.groups ?? DRAFT_3D.groups,
              skills: edited?.skills ?? DRAFT_3D.skills,
              mcp: edited?.mcp ?? DRAFT_3D.mcp,
              tools: edited?.tools ?? DRAFT_3D.tools,
            },
      assigned_to: choice === 'save_and_assign' ? (assignTo ?? DRAFT_3D.assign_to) : null,
      agent_profiles: choice === 'save_and_assign' ? [edited?.name ?? DRAFT_3D.name] : null,
      card: DRAFT_3D,
    }),
  )
})
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  document.body.innerHTML = ''
  vi.clearAllMocks()
})

test('parses the engine text receipt line together with tool.args when output is not JSON', () => {
  const receipt =
    'drafted profile `3d-printing` (pd-abc123456789) · assign_to `maker` · measured 12400 tokens vs 42000 for Everything (29%). Nothing has been written; wait for the owner\'s decision on the card (Save, Save & Assign, Edit, or Discard).'
  const parsed = parseProfileDraftCard(
    {
      name: '3d-printing',
      description: 'STL slicing and printer control',
      groups: { files: 'included', web: 'on_request' },
      skills: ['openscad'],
      mcp: ['octoprint'],
      tools: ['read_file'],
    },
    receipt,
    ['files', 'shell', 'web'],
  )
  expect(parsed).not.toBeNull()
  expect(parsed!.draft_id).toBe('pd-abc123456789')
  expect(parsed!.name).toBe('3d-printing')
  expect(parsed!.assign_to).toBe('maker')
  expect(parsed!.token_size).toBe(12_400)
  expect(parsed!.everything_token_size).toBe(42_000)
  expect(parsed!.groups).toEqual({ files: 'included', shell: 'off', web: 'on_request' })
  expect(parsed!.mcp).toEqual(['mcp:octoprint'])
  expect(parsed!.exists).toBe(false)
})

test('renders name, description, three-state group chips, skills, MCP, tools, engine-measured size, and all buttons', async () => {
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(), session: 's1' }))
  await flush()
  const text = mounted.host.textContent!
  expect(text).toContain('3d-printing')
  expect(text).toContain('CAD modeling, STL slicing, and OctoPrint printer control')
  expect(text).toContain('12.4k tok')
  expect(text).toContain('vs 42k tok Everything (30%)')

  expect(mounted.host.querySelector('[data-group="files"]')?.getAttribute('data-state')).toBe('included')
  expect(mounted.host.querySelector('[data-group="web"]')?.getAttribute('data-state')).toBe('on_request')
  expect(mounted.host.querySelector('[data-group="browser"]')?.getAttribute('data-state')).toBe('off')

  expect(mounted.host.querySelector('[aria-label="Skills"]')?.textContent).toContain('openscad')
  expect(mounted.host.querySelector('[aria-label="MCP servers"]')?.textContent).toContain('octoprint')
  expect(mounted.host.querySelector('[aria-label="Single tools"]')?.textContent).toContain('read_file')

  expect(buttonByText(mounted.host, 'Save')).toBeDefined()
  expect(buttonByText(mounted.host, 'Save and assign to maker')).toBeDefined()
  expect(buttonByText(mounted.host, 'Edit')).toBeDefined()
  expect(buttonByText(mounted.host, 'Discard')).toBeDefined()
})

test('hides Save and assign when assign_to is absent', async () => {
  const noAssign: ProfileDraftPayload = { ...DRAFT_3D, assign_to: null }
  mounted = await render(createElement(ProfileDraftCard, { card: noAssign, session: 's1' }))
  await flush()
  expect(buttonByText(mounted.host, 'Save')).toBeDefined()
  expect([...mounted.host.querySelectorAll('button')].some((b) => b.textContent?.includes('Save and assign'))).toBe(false)
})

test('Save records the outcome and disables all action buttons', async () => {
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(), session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Save')!)
  await flush()
  expect(api.profile_draft_decide).toHaveBeenCalledWith(DRAFT_3D.draft_id, 'save', null, null)
  expect(mounted.host.querySelector('[role=status]')?.textContent).toContain('Saved profile “3d-printing”')
  expect(buttonByText(mounted.host, 'Save')!.disabled).toBe(true)
  expect(buttonByText(mounted.host, 'Save and assign to maker')!.disabled).toBe(true)
  expect(buttonByText(mounted.host, 'Edit')!.disabled).toBe(true)
  expect(buttonByText(mounted.host, 'Discard')!.disabled).toBe(true)
})

test('Save and assign shows the assigned outcome and disables all buttons', async () => {
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(), session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Save and assign to maker')!)
  await flush()
  expect(api.profile_draft_decide).toHaveBeenCalledWith(DRAFT_3D.draft_id, 'save_and_assign', 'maker', null)
  expect(mounted.host.querySelector('[role=status]')?.textContent).toContain('assigned it to maker')
  expect(buttonByText(mounted.host, 'Save')!.disabled).toBe(true)
})

test('Discard shows the discarded outcome and disables all buttons', async () => {
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(), session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Discard')!)
  await flush()
  expect(api.profile_draft_decide).toHaveBeenCalledWith(DRAFT_3D.draft_id, 'discard', null, null)
  expect(mounted.host.querySelector('[role=status]')?.textContent).toContain('discarded')
  expect(buttonByText(mounted.host, 'Discard')!.disabled).toBe(true)
})

test('Edit opens the reused ProfileEditor prefilled and sends edited via profile_draft_decide', async () => {
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(), session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Edit')!)
  await flush()

  const dialog = document.querySelector<HTMLElement>('[role=dialog]')!
  expect(dialog).not.toBeNull()
  const nameInput = field<HTMLInputElement>(dialog, 'Name')
  expect(nameInput.value).toBe('3d-printing')
  await typeInto(nameInput, '3d-printing-pro')
  await click(radio(dialog, 'browser', 'on_request'))
  await click(buttonByText(dialog, 'Save')!)
  await flush()

  expect(api.profile_draft_decide).toHaveBeenCalledWith(DRAFT_3D.draft_id, 'save', null, {
    name: '3d-printing-pro',
    description: DRAFT_3D.description,
    groups: { files: 'included', shell: 'included', web: 'on_request', browser: 'on_request', knowledge: 'on_request' },
    skills: ['openscad', 'slicing'],
    mcp: ['mcp:octoprint'],
    tools: ['read_file'],
  })
  expect(mounted.host.querySelector('[role=status]')?.textContent).toContain('Saved profile “3d-printing-pro”')
  expect(buttonByText(mounted.host, 'Save')!.disabled).toBe(true)
})

test('inline error keeps buttons enabled when profile_draft_decide rejects', async () => {
  api.profile_draft_decide.mockRejectedValueOnce(new Error('profile already exists'))
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(), session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Save')!)
  await flush()
  expect(mounted.host.querySelector('[role=alert]')?.textContent).toContain('profile already exists')
  expect(buttonByText(mounted.host, 'Save')!.disabled).toBe(false)
})

describe('phone', () => {
  const real = window.matchMedia
  beforeEach(() => {
    window.matchMedia = (() => ({ matches: true, addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {} })) as never
  })
  afterEach(() => {
    window.matchMedia = real
  })

  test('Edit opens the prefilled ProfileEditor inside the safe-chrome MobileScreen wrapper', async () => {
    mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(), session: 's1' }))
    await flush()
    await click(buttonByText(mounted.host, 'Edit')!)
    await flush()
    const sheet = mounted.host.querySelector<HTMLElement>('[data-mobile-screen]')!
    expect(sheet).not.toBeNull()
    expect(sheet.querySelector('[data-safe-chrome]')).not.toBeNull()
    expect(field<HTMLInputElement>(sheet, 'Name').value).toBe('3d-printing')
  })
})
