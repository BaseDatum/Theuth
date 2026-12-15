import '@/components/settings/test-dom'
import { createElement } from 'react'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { flush } from '@/components/settings/link-test-kit'
import { Profiles } from '@/components/settings/Profiles'
import { ProfileDraftCard } from '@/components/profiles/ProfileDraftCard'
import { useProfileDraftStore } from '@/components/profiles/profile-draft'
import { INSTALLED_SKILLS, buttonByText, builtinCategories, click, radio, render, skillMetas, summary, type as typeInto, type Rendered } from '@/components/profiles/test-kit'
import { makeApi } from '@/rpc/bindings/client'
import type { ProfileDraftCard as WireProfileDraftCard, ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import type { Entry } from '@/store/sessions'

// Real `makeApi` over a recording transport: pins the JSON-RPC params the engine's positional
// `profile_draft_decide(draft_id, choice, assign_to?, edited?)` takes (crates/roster/src/rpc.rs).
const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => navigate, useRouter: () => ({ navigate }) }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn(), message: vi.fn(), warning: vi.fn() }) }))

type Tool = Extract<Entry, { kind: 'tool' }>

const calls: { method: string; params: unknown[] }[] = []
const listed = [summary('research', { description: 'Reading and web', states: { files: 'included', web: 'on_request' }, skills: INSTALLED_SKILLS })]

function makeCard(over: Partial<WireProfileDraftCard> = {}): WireProfileDraftCard {
  return {
    draft_id: 'pd-wire00000001',
    name: '3d-printing',
    description: 'Slicing and printer control.',
    groups: { files: 'included', web: 'on_request', shell: 'off' },
    skills: ['rust'],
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

function toolFor(card: WireProfileDraftCard): Tool {
  return {
    id: `e-${card.draft_id}`,
    kind: 'tool',
    callId: `c-${card.draft_id}`,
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
  }
}

const transport = {
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'profile_draft_decide': {
        const [draftId, choice, assignTo, edited] = params
        if (params.length < 2 || params.length > 4 || typeof draftId !== 'string' || typeof choice !== 'string') {
          throw new Error('-32602 invalid params for profile_draft_decide')
        }
        const editedRec = typeof edited === 'object' && edited !== null ? (edited as Record<string, unknown>) : null
        const savedName = typeof editedRec?.name === 'string' ? editedRec.name : '3d-printing'
        const reply: ProfileDraftDecideResult = {
          draft_id: draftId,
          choice: choice as ProfileDraftDecideResult['choice'],
          saved_profile: choice === 'discard' ? null : savedName,
          profile:
            choice === 'discard'
              ? null
              : {
                  name: savedName,
                  description: typeof editedRec?.description === 'string' ? editedRec.description : 'Slicing and printer control.',
                  groups: (editedRec?.groups as Record<string, 'included' | 'on_request' | 'off'>) ?? { files: 'included', web: 'on_request' },
                  skills: (editedRec?.skills as string[]) ?? ['rust'],
                  mcp: (editedRec?.mcp as string[]) ?? ['mcp:octoprint'],
                  tools: (editedRec?.tools as string[]) ?? ['show_file'],
                },
          assigned_to: choice === 'save_and_assign' && typeof assignTo === 'string' ? assignTo : null,
          agent_profiles: choice === 'save_and_assign' ? [savedName] : null,
          card: makeCard({ draft_id: draftId, assign_to: typeof assignTo === 'string' ? assignTo : null }),
        }
        return reply as T
      }
      case 'profiles_list':
        return listed as T
      case 'list_builtins':
        return builtinCategories() as T
      case 'list_skills':
        return skillMetas() as T
      case 'list_mcp':
      case 'list_tools':
      case 'agents_list':
        return [] as T
      default:
        throw new Error(`unexpected ${method}`)
    }
  },
}

const sent = (method: string) => calls.filter((c) => c.method === method)

let mounted: Rendered | undefined

beforeEach(() => {
  useConnection.setState({ api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })
  useProfileDraftStore.getState().reset()
  navigate.mockReset()
})

afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  calls.length = 0
})

test("Save reaches the transport as profile_draft_decide with params ['pd-wire-save', 'save']", async () => {
  const card = makeCard({ draft_id: 'pd-wire-save' })
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(card), session: 's1' }))
  await flush()

  await click(buttonByText(mounted.host, 'Save')!)
  await flush()

  const decided = sent('profile_draft_decide')
  expect(decided).toHaveLength(1)
  expect(JSON.parse(JSON.stringify(decided[0]))).toEqual({
    method: 'profile_draft_decide',
    params: ['pd-wire-save', 'save'],
  })
  expect(mounted.host.textContent).toContain('Saved')
})

test("Save and assign reaches the transport as profile_draft_decide with params ['pd-wire-assign', 'save_and_assign', 'maker']", async () => {
  const card = makeCard({ draft_id: 'pd-wire-assign', assign_to: 'maker' })
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(card), session: 's1' }))
  await flush()

  await click(buttonByText(mounted.host, 'Save and assign to maker')!)
  await flush()

  const decided = sent('profile_draft_decide')
  expect(decided).toHaveLength(1)
  expect(JSON.parse(JSON.stringify(decided[0]))).toEqual({
    method: 'profile_draft_decide',
    params: ['pd-wire-assign', 'save_and_assign', 'maker'],
  })
  expect(mounted.host.textContent).toContain('Saved and assigned to maker')
})

test('Edit prefills Settings › Profiles editor and Save sends edited profile as 4th positional param to profile_draft_decide', async () => {
  const card = makeCard({ draft_id: 'pd-wire-edit' })
  mounted = await render(createElement(ProfileDraftCard, { tool: toolFor(card), session: 's1' }))
  await flush()

  await click(buttonByText(mounted.host, 'Edit')!)
  await flush()
  await mounted.unmount()

  mounted = await render(createElement(Profiles))
  await flush()

  const nameInput = mounted.host.querySelector<HTMLInputElement>('input[id$="-name"]')!
  expect(nameInput.value).toBe('3d-printing')
  await typeInto(nameInput, '3d-printing-custom')
  await click(radio(mounted.host, 'web', 'included'))
  await click(buttonByText(mounted.host, 'Save draft')!)
  await flush()

  const decided = sent('profile_draft_decide')
  expect(decided).toHaveLength(1)
  expect(JSON.parse(JSON.stringify(decided[0]))).toEqual({
    method: 'profile_draft_decide',
    params: [
      'pd-wire-edit',
      'save',
      null,
      {
        name: '3d-printing-custom',
        description: 'Slicing and printer control.',
        groups: { files: 'included', web: 'included' },
        skills: ['rust'],
        mcp: ['mcp:octoprint'],
        tools: ['show_file'],
      },
    ],
  })
  expect(useProfileDraftStore.getState().pendingEdit).toBeNull()
  expect(useProfileDraftStore.getState().outcomes['pd-wire-edit']).toEqual({ kind: 'saved', profileName: '3d-printing-custom' })
})
