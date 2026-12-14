import '@/components/settings/test-dom'
import { createElement } from 'react'
import { afterEach, beforeEach, expect, test } from 'vitest'
import { buttonByText, builtinCategories, click, field, radio, render, skillMetas, summary, type Rendered, type as typeInto } from '@/components/profiles/test-kit'
import { flush } from '@/components/settings/link-test-kit'
import { makeApi } from '@/rpc/bindings/client'
import type { Profile } from '@/rpc/bindings/method.agent.input'
import type { ProfileDraftCard as ProfileDraftPayload, ProfileDraftChoice, ProfileDraftDecideResult } from '@/rpc/bindings/method.roster.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { ProfileDraftCard } from './ProfileDraftCard'

// Real `makeApi` over a recording transport: pins the exact positional JSON-RPC params
// accepted by `profile_draft_decide(draft_id, choice, assign_to, edited)`.
const calls: { method: string; params: unknown[] }[] = []

const DRAFT: ProfileDraftPayload = {
  draft_id: 'pd-wire000001',
  name: '3d-printing',
  description: 'Slicing and printer control',
  groups: { files: 'included', shell: 'included', web: 'on_request', browser: 'off', knowledge: 'off', subagents: 'off' },
  skills: ['openscad'],
  mcp: ['mcp:octoprint'],
  tools: ['read_file'],
  assign_to: 'maker',
  exists: false,
  token_size: 11_800,
  measured_bytes: 47_200,
  everything_token_size: 42_000,
  everything_measured_bytes: 168_000,
  token_model: 'claude-sonnet-4',
}

const transport = {
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    switch (method) {
      case 'profile_draft_decide': {
        const [draftId, choice, assignTo, edited] = params as [string, ProfileDraftChoice, string | null, Profile | null]
        if (typeof draftId !== 'string' || typeof choice !== 'string') throw new Error('-32602 invalid params')
        const res: ProfileDraftDecideResult = {
          draft_id: draftId,
          choice,
          saved_profile: choice === 'discard' ? null : (edited?.name ?? DRAFT.name),
          profile:
            choice === 'discard'
              ? null
              : {
                  name: edited?.name ?? DRAFT.name,
                  description: edited?.description ?? DRAFT.description,
                  groups: edited?.groups ?? DRAFT.groups,
                  skills: edited?.skills ?? DRAFT.skills,
                  mcp: edited?.mcp ?? DRAFT.mcp,
                  tools: edited?.tools ?? DRAFT.tools,
                },
          assigned_to: choice === 'save_and_assign' ? (assignTo ?? DRAFT.assign_to) : null,
          agent_profiles: choice === 'save_and_assign' ? [edited?.name ?? DRAFT.name] : null,
          card: DRAFT,
        }
        return res as T
      }
      case 'profiles_list':
        return [summary('research')] as T
      case 'profile_measure':
        return { token_size: 13_000, everything_size: 42_000, measured_bytes: 52_000, everything_measured_bytes: 168_000, token_model: 'claude-sonnet-4' } as T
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
})
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  document.body.innerHTML = ''
  calls.length = 0
})

test('Save sends profile_draft_decide with [draft_id, "save", null, null]', async () => {
  mounted = await render(createElement(ProfileDraftCard, { card: DRAFT, session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Save')!)
  await flush()
  expect(sent('profile_draft_decide')).toEqual([
    { method: 'profile_draft_decide', params: ['pd-wire000001', 'save', null, null] },
  ])
})

test('Save and assign sends profile_draft_decide with [draft_id, "save_and_assign", assign_to, null]', async () => {
  mounted = await render(createElement(ProfileDraftCard, { card: DRAFT, session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Save and assign to maker')!)
  await flush()
  expect(sent('profile_draft_decide')).toEqual([
    { method: 'profile_draft_decide', params: ['pd-wire000001', 'save_and_assign', 'maker', null] },
  ])
})

test('Edit + Save sends profile_draft_decide with edited Profile payload', async () => {
  mounted = await render(createElement(ProfileDraftCard, { card: DRAFT, session: 's1' }))
  await flush()
  await click(buttonByText(mounted.host, 'Edit')!)
  await flush()
  const dialog = document.querySelector<HTMLElement>('[role=dialog]')!
  await typeInto(field<HTMLInputElement>(dialog, 'Name'), '3d-printing-v2')
  await click(radio(dialog, 'web', 'included'))
  await click(buttonByText(dialog, 'Save')!)
  await flush()
  expect(sent('profile_draft_decide')).toEqual([
    {
      method: 'profile_draft_decide',
      params: [
        'pd-wire000001',
        'save',
        null,
        {
          name: '3d-printing-v2',
          description: 'Slicing and printer control',
          groups: { files: 'included', shell: 'included', web: 'included' },
          skills: ['openscad'],
          mcp: ['mcp:octoprint'],
          tools: ['read_file'],
        },
      ],
    },
  ])
})
