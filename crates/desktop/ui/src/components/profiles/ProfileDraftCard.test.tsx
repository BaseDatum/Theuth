import '@/components/settings/test-dom'
import { createElement } from 'react'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { isDeliverable } from '@/components/chat/ToolRunCard'
import { MessageTool } from '@/components/chat/MessageTool'
import { flush } from '@/components/settings/link-test-kit'
import { buttonByText, builtinCategories, click, render, type Rendered } from '@/components/profiles/test-kit'
import { ProfileDraftCard } from '@/components/profiles/ProfileDraftCard'
import { useProfileDraftStore } from '@/components/profiles/profile-draft'
import type { ProfileDraftCard as WireProfileDraftCard, ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import type { Entry } from '@/store/sessions'

const navigate = vi.hoisted(() => vi.fn())
const notify = vi.hoisted(() => Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn(), warning: vi.fn() }))
const api = vi.hoisted(() => ({
  profile_draft_decide: vi.fn(),
  list_builtins: vi.fn(),
}))

vi.mock('@tanstack/react-router', () => ({ useNavigate: () => navigate }))
vi.mock('@/lib/notify', () => ({ notify }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

type Tool = Extract<Entry, { kind: 'tool' }>

function sampleCard(over: Partial<WireProfileDraftCard> = {}): WireProfileDraftCard {
  return {
    draft_id: 'pd-3dprint00001',
    name: '3d-printing',
    description: 'Slicing, STL inspection, and OctoPrint printer control.',
    groups: {
      files: 'included',
      web: 'on_request',
      shell: 'off',
    },
    skills: ['cad-review'],
    mcp: ['mcp:octoprint'],
    tools: ['show_file'],
    assign_to: null,
    exists: false,
    token_size: 3_420,
    measured_bytes: 13_680,
    everything_token_size: 18_400,
    everything_measured_bytes: 73_600,
    token_model: 'claude-sonnet-4',
    ...over,
  }
}

function draftTool(card: WireProfileDraftCard, over: Partial<Tool> = {}): Tool {
  return {
    id: 'e1',
    kind: 'tool',
    callId: 'c1',
    name: 'profile_draft',
    args: {
      name: card.name,
      description: card.description,
      groups: card.groups,
      skills: card.skills,
      mcp: card.mcp,
      tools: card.tools,
      ...(card.assign_to ? { assign_to: card.assign_to } : {}),
    },
    pending: false,
    child: false,
    result: { output: JSON.stringify(card), isError: false, files: [] },
    ...over,
  }
}

function decideReply(card: WireProfileDraftCard, choice: ProfileDraftDecideResult['choice'], assignTo?: string | null): ProfileDraftDecideResult {
  return {
    draft_id: card.draft_id,
    choice,
    saved_profile: choice === 'discard' ? null : card.name,
    profile:
      choice === 'discard'
        ? null
        : {
            name: card.name,
            description: card.description ?? null,
            groups: card.groups,
            skills: card.skills,
            mcp: card.mcp,
            tools: card.tools,
          },
    assigned_to: choice === 'save_and_assign' ? (assignTo ?? card.assign_to ?? null) : null,
    agent_profiles: choice === 'save_and_assign' ? [card.name] : null,
    card,
  }
}

let mounted: Rendered | undefined

beforeEach(() => {
  useConnection.setState({ discovery: { ...disconnected(), phase: 'legacy' } })
  useProfileDraftStore.getState().reset()
  api.list_builtins.mockResolvedValue(builtinCategories())
  api.profile_draft_decide.mockReset()
  navigate.mockReset()
})

afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  vi.clearAllMocks()
})

const chips = (root: ParentNode, label: string) =>
  [...root.querySelectorAll(`ul[aria-label="${label}"] li`)].map((li) => ({
    text: li.textContent?.replace(/\s+/g, ' ').trim() ?? '',
    group: li.getAttribute('data-group'),
    state: li.getAttribute('data-state'),
  }))

describe('ProfileDraftCard', () => {
  test('renders name, description, state-coloured group chips, skills, MCP servers, tools, and engine token size vs Everything', async () => {
    const card = sampleCard()
    mounted = await render(createElement(ProfileDraftCard, { tool: draftTool(card), session: 's1' }))
    await flush()

    const host = mounted.host
    expect(host.textContent).toContain('3d-printing')
    expect(host.textContent).toContain('Slicing, STL inspection, and OctoPrint printer control.')

    // Group chips with state attributes and labels
    const groupChips = chips(host, 'Groups')
    expect(groupChips).toEqual([
      expect.objectContaining({ group: 'files', state: 'included' }),
      expect.objectContaining({ group: 'web', state: 'on_request' }),
      expect.objectContaining({ group: 'shell', state: 'off' }),
    ])
    expect(groupChips[0]!.text).toContain('Included')
    expect(groupChips[1]!.text).toContain('On request')
    expect(groupChips[2]!.text).toContain('Off')

    // Skills, MCP servers, single tools
    expect(chips(host, 'Skills').map((c) => c.text)).toEqual(['cad-review'])
    expect(chips(host, 'MCP servers').map((c) => c.text)).toEqual(['octoprint'])
    expect(chips(host, 'Single tools').map((c) => c.text)).toEqual(['show_file'])

    // Engine-measured token comparison vs Everything
    expect(host.textContent).toContain('3.4k tok')
    expect(host.textContent).toContain('18.4k tok')
    expect(host.textContent).toContain('Everything')

    // Buttons when assign_to is unset: Save, Edit, Discard — no Save and assign
    expect(buttonByText(host, 'Save')).toBeDefined()
    expect(buttonByText(host, 'Edit')).toBeDefined()
    expect(buttonByText(host, 'Discard')).toBeDefined()
    expect([...host.querySelectorAll('button')].find((b) => b.textContent?.includes('Save and assign'))).toBeUndefined()
  })

  test('parses the engine text receipt combined with tool.args without computing token sizes in the UI', async () => {
    const tool: Tool = {
      id: 'e2',
      kind: 'tool',
      callId: 'c2',
      name: 'profile_draft',
      args: {
        name: '3d-printing',
        description: 'Ready for slicing and printer monitoring.',
        groups: { files: 'included', web: 'on_request', shell: 'off' },
        skills: ['*'],
        mcp: ['octoprint'],
        tools: ['show_file'],
        assign_to: 'maker',
      },
      pending: false,
      child: false,
      result: {
        output:
          'drafted profile `3d-printing` (pd-abcdef123456) · assign_to `maker` · measured 4100 tokens vs 20500 for Everything (20%). Nothing has been written; wait for the owner\'s decision on the card (Save, Save & Assign, Edit, or Discard).',
        isError: false,
        files: [],
      },
    }
    mounted = await render(createElement(ProfileDraftCard, { tool, session: 's1' }))
    await flush()

    const host = mounted.host
    expect(host.textContent).toContain('3d-printing')
    expect(host.textContent).toContain('4.1k tok')
    expect(host.textContent).toContain('20.5k tok')
    expect(chips(host, 'Skills').map((c) => c.text)).toEqual(['All skills'])
    expect(chips(host, 'MCP servers').map((c) => c.text)).toEqual(['octoprint'])
    expect(buttonByText(host, 'Save and assign to maker')).toBeDefined()
  })

  test('pressing Save calls profile_draft_decide, shows Saved outcome, and disables buttons', async () => {
    const card = sampleCard()
    api.profile_draft_decide.mockResolvedValue(decideReply(card, 'save'))
    mounted = await render(createElement(ProfileDraftCard, { tool: draftTool(card), session: 's1' }))
    await flush()

    await click(buttonByText(mounted.host, 'Save')!)
    await flush()

    expect(api.profile_draft_decide).toHaveBeenCalledWith('pd-3dprint00001', 'save')
    expect(mounted.host.textContent).toContain('Saved')
    expect(buttonByText(mounted.host, 'Save')?.disabled).toBe(true)
    expect(buttonByText(mounted.host, 'Edit')?.disabled).toBe(true)
    expect(buttonByText(mounted.host, 'Discard')?.disabled).toBe(true)
  })

  test('pressing Save and assign to <agent> calls profile_draft_decide, shows Saved and assigned to <agent>, and disables buttons', async () => {
    const card = sampleCard({ draft_id: 'pd-assign000001', assign_to: 'maker' })
    api.profile_draft_decide.mockResolvedValue(decideReply(card, 'save_and_assign', 'maker'))
    mounted = await render(createElement(ProfileDraftCard, { tool: draftTool(card), session: 's1' }))
    await flush()

    const assignBtn = buttonByText(mounted.host, 'Save and assign to maker')
    expect(assignBtn).toBeDefined()
    await click(assignBtn!)
    await flush()

    expect(api.profile_draft_decide).toHaveBeenCalledWith('pd-assign000001', 'save_and_assign', 'maker')
    expect(mounted.host.textContent).toContain('Saved and assigned to maker')
    expect(buttonByText(mounted.host, 'Save and assign to maker')?.disabled).toBe(true)
    expect(buttonByText(mounted.host, 'Save')?.disabled).toBe(true)
    expect(buttonByText(mounted.host, 'Edit')?.disabled).toBe(true)
    expect(buttonByText(mounted.host, 'Discard')?.disabled).toBe(true)
  })

  test('pressing Discard calls profile_draft_decide, shows Discarded outcome, and disables buttons', async () => {
    const card = sampleCard({ draft_id: 'pd-discard00001' })
    api.profile_draft_decide.mockResolvedValue(decideReply(card, 'discard'))
    mounted = await render(createElement(ProfileDraftCard, { tool: draftTool(card), session: 's1' }))
    await flush()

    await click(buttonByText(mounted.host, 'Discard')!)
    await flush()

    expect(api.profile_draft_decide).toHaveBeenCalledWith('pd-discard00001', 'discard')
    expect(mounted.host.textContent).toContain('Discarded')
    expect(buttonByText(mounted.host, 'Save')?.disabled).toBe(true)
    expect(buttonByText(mounted.host, 'Edit')?.disabled).toBe(true)
    expect(buttonByText(mounted.host, 'Discard')?.disabled).toBe(true)
  })

  test('pressing Edit stores the prefilled draft and navigates to Settings › Profiles', async () => {
    const card = sampleCard({ draft_id: 'pd-edit00000001', assign_to: 'maker' })
    mounted = await render(createElement(ProfileDraftCard, { tool: draftTool(card), session: 's1' }))
    await flush()

    await click(buttonByText(mounted.host, 'Edit')!)
    await flush()

    expect(useProfileDraftStore.getState().pendingEdit).toMatchObject({
      draftId: 'pd-edit00000001',
      assignTo: 'maker',
      draft: {
        name: '3d-printing',
        description: 'Slicing, STL inspection, and OctoPrint printer control.',
        groups: { files: 'included', web: 'on_request', shell: 'off' },
        skills: ['cad-review'],
        mcp: ['mcp:octoprint'],
        tools: ['show_file'],
      },
    })
    expect(navigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'profiles' } })
  })

  test('shows error banner on tool error or RPC refusal and keeps buttons active on RPC refusal', async () => {
    const card = sampleCard({ draft_id: 'pd-clash0000001', exists: true })
    api.profile_draft_decide.mockRejectedValueOnce(new Error('user profile `3d-printing` already exists'))
    mounted = await render(createElement(ProfileDraftCard, { tool: draftTool(card), session: 's1' }))
    await flush()

    expect(mounted.host.textContent).toContain('already exists')
    await click(buttonByText(mounted.host, 'Save')!)
    await flush()

    const alert = mounted.host.querySelector('[role=alert]')
    expect(alert?.textContent).toContain('already exists')
    expect(buttonByText(mounted.host, 'Edit')?.disabled).toBe(false)
  })

  test('pending tool call disables actions and failed tool call shows error without action buttons', async () => {
    const card = sampleCard()
    mounted = await render(createElement(ProfileDraftCard, { tool: draftTool(card, { pending: true, result: undefined }), session: 's1' }))
    await flush()
    expect(mounted.host.textContent).toContain('3d-printing')
    expect(buttonByText(mounted.host, 'Save')?.disabled).toBe(true)

    await mounted.rerender(
      createElement(ProfileDraftCard, {
        tool: draftTool(card, { pending: false, result: { output: 'profile_draft: unknown tool group `bogus`', isError: true, files: [] } }),
        session: 's1',
      }),
    )
    await flush()
    expect(mounted.host.querySelector('[role=alert]')?.textContent).toContain('unknown tool group')
    expect(buttonByText(mounted.host, 'Save')).toBeUndefined()
  })

  test('readOnly mode omits action buttons and MessageTool routes profile_draft to ProfileDraftCard', async () => {
    const card = sampleCard({ draft_id: 'pd-ro00000001' })
    mounted = await render(createElement(MessageTool, { tool: draftTool(card), session: 's1', readOnly: true }))
    await flush()

    expect(mounted.host.querySelector('[data-profile-draft-card="pd-ro00000001"]')).not.toBeNull()
    expect(buttonByText(mounted.host, 'Save')).toBeUndefined()
    expect(buttonByText(mounted.host, 'Edit')).toBeUndefined()
    expect(buttonByText(mounted.host, 'Discard')).toBeUndefined()
  })

  test('profile_draft is a deliverable tool that never folds into collapsed runs', () => {
    expect(isDeliverable(draftTool(sampleCard()))).toBe(true)
  })
})
