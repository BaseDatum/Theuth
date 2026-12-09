import '@/components/settings/test-dom'
import { createElement, Fragment } from 'react'
import { act } from 'react'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { Offers } from '@/components/attention/Offers'
import { flush } from '@/components/settings/link-test-kit'
import { Profiles } from '@/components/settings/Profiles'
import { buttonByText, builtinCategories, click, key, render, skillMetas, summary, type Rendered, type as typeInto } from '@/components/profiles/test-kit'
import { OfferCard } from '@/components/profiles/OfferCard'
import type { Profile, ProfileOffer, ProfileSummary } from '@/rpc/bindings/method.agent.output'
import { disconnected } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

const notify = vi.hoisted(() => Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn(), warning: vi.fn() }))
const api = vi.hoisted(() => ({
  profiles_list: vi.fn(),
  profile_put: vi.fn(),
  profile_delete: vi.fn(),
  profile_offers_list: vi.fn(),
  profile_offer_accept: vi.fn(),
  profile_offer_dismiss: vi.fn(),
  list_builtins: vi.fn(),
  list_skills: vi.fn(),
  list_mcp: vi.fn(),
  list_tools: vi.fn(),
}))
vi.mock('@/lib/notify', () => ({ notify }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const offer = (id: string, source: string, profile: Partial<Profile> & { name: string }, offered_at_ms = 1_000): ProfileOffer => ({
  id,
  source,
  profile: { groups: {}, skills: [], mcp: [], tools: [], ...profile },
  content_sha256: `sha-${id}`,
  offered_at_ms,
})

const fromPlugin = () =>
  offer('plugin:demo:1', 'plugin:demo', { name: 'demo-reader', description: 'Read the docs', groups: { files: 'included', web: 'on_request', shell: 'off' }, skills: ['rust', 'writing'], mcp: ['mcp:plugin.demo'], tools: [] }, 2_000)
const fromMcp = () => offer('mcp:github:1', 'mcp:github', { name: 'github-triage', groups: { web: 'included' }, skills: [], mcp: ['mcp:github'], tools: ['grep'] }, 3_000)

const clash = (name: string) => `cannot accept profile offer \`plugin:demo:1\`: user profile \`${name}\` already exists; pass a different \`name\` to rename it`
const builtinClash = (name: string) => `cannot accept profile offer \`plugin:demo:1\`: \`${name}\` collides with a built-in profile; pass a different \`name\` to rename it`

let offers: ProfileOffer[]
let stored: ProfileSummary[]
let mounted: Rendered | undefined

beforeEach(() => {
  useConnection.setState({ discovery: { ...disconnected(), phase: 'legacy' } })
  offers = [fromPlugin(), fromMcp()]
  stored = [summary('research', { token_size: 14_200 }), summary('coding', { builtin: true, source: 'builtin', token_size: 5_000 }), summary('minimal', { builtin: true, source: 'builtin', token_size: 800 })]
  api.profiles_list.mockImplementation(async () => structuredClone(stored))
  api.profile_offers_list.mockImplementation(async () => structuredClone(offers))
  // The engine's accept: refuses a built-in or existing name and keeps the offer pending; else creates the profile.
  api.profile_offer_accept.mockImplementation(async (id: string, name?: string) => {
    const o = offers.find((x) => x.id === id)!
    const chosen = name ?? o.profile.name
    if (stored.some((p) => p.name === chosen && p.builtin)) throw new Error(builtinClash(chosen))
    if (stored.some((p) => p.name === chosen)) throw new Error(clash(chosen))
    stored = [...stored, summary(chosen, { groups: {}, token_size: 1 })]
    offers = offers.filter((x) => x.id !== id)
    return { ...o.profile, name: chosen }
  })
  api.profile_offer_dismiss.mockImplementation(async (id: string) => {
    offers = offers.filter((x) => x.id !== id)
    return null
  })
  api.profile_put.mockResolvedValue({})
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

async function settings() {
  mounted = await render(createElement(Profiles))
  await flush()
  return mounted.host
}
const cards = (host: ParentNode) => [...host.querySelectorAll('article')]
const cardOf = (host: ParentNode, name: string) => cards(host).find((c) => c.querySelector('h4')?.textContent === name)!
const rows = (host: ParentNode) => [...host.querySelectorAll('aside li button')].map((b) => b.textContent)
const list = (card: Element, label: string) => [...card.querySelectorAll(`ul[aria-label="${label}"] li`)].map((li) => li.textContent!.replace(/\s/g, ' '))
const alertsOf = (card: Element) => [...card.querySelectorAll('[role=alert]')].map((a) => a.textContent)
const suggested = (host: ParentNode) => [...host.querySelectorAll('section')].find((s) => s.querySelector(':scope > div > h3')?.textContent === 'Suggested profiles') ?? null
const nameField = (card: Element) => card.querySelector<HTMLInputElement>('input')!

describe('the card', () => {
  test('shows who suggests it, its groups with their state, skills and servers; says nothing about size when the engine measured none', async () => {
    const host = await settings()
    const [first, second] = cards(host)
    // Newest first.
    expect(second!.querySelector('h4')!.textContent).toBe('demo-reader')
    expect(first!.querySelector('h4')!.textContent).toBe('github-triage')
    const card = cardOf(host, 'demo-reader')
    expect(card.textContent).toContain('Plugin')
    expect(card.querySelector('header p')!.textContent).toContain('demo')
    expect(card.textContent).toContain('Read the docs')
    // The engine's catalog order (files, shell, web), not the offer's key order.
    expect(list(card, 'Groups')).toEqual(['Files tools· Included', 'Shell tools· Off', 'Web tools· On request'])
    expect(card.querySelector('[data-group="files"]')!.getAttribute('data-state')).toBe('included')
    expect(list(card, 'Skills')).toEqual(['rust', 'writing'])
    expect(list(card, 'MCP servers')).toEqual(['plugin.demo'])
    expect(card.textContent).not.toMatch(/tok/)
    const mcp = cardOf(host, 'github-triage')
    expect(mcp.querySelector('header p')!.textContent).toContain('MCP server')
    expect(mcp.querySelector('header p')!.textContent).toContain('github')
    expect(list(mcp, 'Single tools')).toEqual(['grep'])
    expect(mcp.querySelector('ul[aria-label="Skills"]')).toBeNull()
    expect(mcp.textContent).not.toMatch(/tok/)
  })

  test('shows the token size only when the engine measured one', async () => {
    mounted = await render(createElement(Fragment, null, createElement(OfferCard, { offer: fromPlugin(), existing: [], measure: { token_size: 3_400, measured_bytes: 13_600, token_model: 'claude-sonnet-4' } }), createElement(OfferCard, { offer: fromMcp(), existing: [] })))
    await flush()
    const [measured, unmeasured] = cards(mounted.host)
    expect(measured!.textContent).toContain('3.4k tok')
    expect(measured!.querySelector('[title*="measured for claude-sonnet-4"]')).not.toBeNull()
    expect(unmeasured!.textContent).not.toMatch(/tok/)
  })

  test('nothing is called or changed before a click', async () => {
    const host = await settings()
    const before = rows(host)
    expect(before).toHaveLength(3)
    expect(api.profile_offer_accept).not.toHaveBeenCalled()
    expect(api.profile_offer_dismiss).not.toHaveBeenCalled()
    expect(api.profile_put).not.toHaveBeenCalled()
    expect(api.profiles_list).toHaveBeenCalledTimes(1)
    expect(rows(host)).toEqual(before)
    expect(cards(host)).toHaveLength(2)
  })

  test('a name already in use is flagged quietly; the engine still decides', async () => {
    offers = [offer('o1', 'plugin:demo', { name: 'research', groups: { files: 'included' } })]
    const host = await settings()
    expect(cardOf(host, 'research').textContent).toContain('Name already in use — Accept as… to rename')
    expect(buttonByText(cardOf(host, 'research'), 'Accept')!.disabled).toBe(false)
    expect(alertsOf(cardOf(host, 'research'))).toEqual([])
  })
})

describe('Settings › Profiles', () => {
  test('Accept sends the id and no name, removes the card and refetches both lists; the new profile appears', async () => {
    const host = await settings()
    await click(buttonByText(cardOf(host, 'demo-reader'), 'Accept')!)
    await flush()
    expect(api.profile_offer_accept).toHaveBeenCalledTimes(1)
    expect(api.profile_offer_accept).toHaveBeenCalledWith('plugin:demo:1', undefined)
    expect(api.profile_put).not.toHaveBeenCalled()
    expect(cards(host).map((c) => c.querySelector('h4')!.textContent)).toEqual(['github-triage'])
    expect(api.profiles_list).toHaveBeenCalledTimes(2)
    expect(api.profile_offers_list.mock.calls.length).toBeGreaterThanOrEqual(2)
    expect(rows(host).some((r) => r!.includes('demo-reader'))).toBe(true)
  })

  test('Accept as… opens a labelled field with the offer name, and sends what was typed', async () => {
    const host = await settings()
    const card = cardOf(host, 'demo-reader')
    expect(card.querySelector('input')).toBeNull()
    await click(buttonByText(card, 'Accept as…')!)
    const field = nameField(card)
    expect(card.querySelector(`label[for="${field.id}"]`)!.textContent).toBe('Profile name')
    expect(field.value).toBe('demo-reader')
    expect(document.activeElement).toBe(field)
    await typeInto(field, 'my-reader')
    await click(buttonByText(card, 'Accept with this name')!)
    await flush()
    expect(api.profile_offer_accept).toHaveBeenCalledWith('plugin:demo:1', 'my-reader')
    expect(rows(host).some((r) => r!.includes('my-reader'))).toBe(true)
    expect(rows(host).some((r) => r!.includes('demo-reader'))).toBe(false)
  })

  test('Enter in the field submits, Escape cancels and returns focus to Accept as…', async () => {
    const host = await settings()
    const card = cardOf(host, 'demo-reader')
    await click(buttonByText(card, 'Accept as…')!)
    await key(nameField(card), 'Escape')
    expect(card.querySelector('input')).toBeNull()
    expect(document.activeElement).toBe(buttonByText(card, 'Accept as…'))
    expect(api.profile_offer_accept).not.toHaveBeenCalled()
    await click(buttonByText(card, 'Accept as…')!)
    await typeInto(nameField(card), 'via-enter')
    await key(nameField(card), 'Enter')
    await flush()
    expect(api.profile_offer_accept).toHaveBeenCalledWith('plugin:demo:1', 'via-enter')
  })

  test('a name the list already has cannot be sent from the field', async () => {
    const host = await settings()
    const card = cardOf(host, 'demo-reader')
    await click(buttonByText(card, 'Accept as…')!)
    await typeInto(nameField(card), 'research')
    expect(alertsOf(card)).toEqual(['A profile named “research” already exists.'])
    expect(buttonByText(card, 'Accept with this name')!.disabled).toBe(true)
    await key(nameField(card), 'Enter')
    expect(api.profile_offer_accept).not.toHaveBeenCalled()
  })

  test('Dismiss sends the id, removes the card, and leaves the profiles alone', async () => {
    const host = await settings()
    const before = rows(host)
    await click(buttonByText(cardOf(host, 'github-triage'), 'Dismiss')!)
    await flush()
    expect(api.profile_offer_dismiss).toHaveBeenCalledTimes(1)
    expect(api.profile_offer_dismiss).toHaveBeenCalledWith('mcp:github:1')
    expect(cards(host).map((c) => c.querySelector('h4')!.textContent)).toEqual(['demo-reader'])
    expect(api.profile_offer_accept).not.toHaveBeenCalled()
    expect(api.profile_put).not.toHaveBeenCalled()
    expect(api.profiles_list).toHaveBeenCalledTimes(1)
    expect(rows(host)).toEqual(before)
  })

  test('the buttons are disabled while a call is in flight', async () => {
    let release!: () => void
    api.profile_offer_dismiss.mockImplementation(() => new Promise((resolve) => (release = () => resolve(null))))
    const host = await settings()
    const card = cardOf(host, 'demo-reader')
    await click(buttonByText(card, 'Dismiss')!)
    expect([...card.querySelectorAll('button')].map((b) => b.disabled)).toEqual([true, true, true])
    await act(async () => release())
    await flush()
  })

  test('a refused name shows the engine message inline, opens the rename field with a free name, and renaming to it succeeds', async () => {
    offers = [offer('plugin:demo:1', 'plugin:demo', { name: 'research', groups: { files: 'included' } })]
    stored.push(summary('research-2'))
    const host = await settings()
    const card = cardOf(host, 'research')
    await click(buttonByText(card, 'Accept')!)
    await flush()
    expect(alertsOf(card)).toEqual([clash('research')])
    expect(notify.error).not.toHaveBeenCalled()
    expect(cards(host)).toHaveLength(1) // still pending
    // research-2 is taken too: the suggestion is checked against the loaded list.
    expect(nameField(card).value).toBe('research-3')
    expect(document.activeElement).toBe(nameField(card))
    await click(buttonByText(card, 'Accept with this name')!)
    await flush()
    expect(api.profile_offer_accept).toHaveBeenLastCalledWith('plugin:demo:1', 'research-3')
    expect(cards(host)).toHaveLength(0)
    expect(rows(host).some((r) => r!.includes('research-3'))).toBe(true)
  })

  test('a built-in clash is refused with the engine message and offers a rename', async () => {
    offers = [offer('plugin:demo:1', 'plugin:demo', { name: 'coding', groups: { files: 'included' } })]
    const host = await settings()
    const card = cardOf(host, 'coding')
    expect(card.textContent).toContain('Name already in use')
    await click(buttonByText(card, 'Accept')!)
    await flush()
    expect(alertsOf(card)).toEqual([builtinClash('coding')])
    expect(nameField(card).value).toBe('coding-2')
  })

  test('another failure shows its message inline and does not open the rename field', async () => {
    api.profile_offer_accept.mockRejectedValueOnce(new Error('write profile `demo-reader`: disk full'))
    const host = await settings()
    const card = cardOf(host, 'demo-reader')
    await click(buttonByText(card, 'Accept')!)
    await flush()
    expect(alertsOf(card)).toEqual(['write profile `demo-reader`: disk full'])
    expect(card.querySelector('input')).toBeNull()
    expect(buttonByText(card, 'Accept')!.disabled).toBe(false)
  })

  test('with no pending offer there is no Suggested profiles header and nothing above the intro', async () => {
    offers = []
    const host = await settings()
    expect(host.textContent).not.toContain('Suggested profiles')
    expect(cards(host)).toHaveLength(0)
    expect(suggested(host)).toBeNull()
    expect(host.firstElementChild!.firstElementChild!.tagName).toBe('P')
  })

  test('the section reads Suggested profiles and sits above everything else when there are offers', async () => {
    const host = await settings()
    const section = suggested(host)!
    expect(section.querySelector('h3')!.textContent).toBe('Suggested profiles')
    expect(host.firstElementChild!.firstElementChild).toBe(section)
  })

  test('built-in profiles carry a Built-in badge, the others do not; opening one says editing saves a copy', async () => {
    offers = []
    const host = await settings()
    const row = (name: string) => [...host.querySelectorAll('aside li button')].find((b) => b.querySelector('span span span')?.textContent === name)!
    expect(row('coding').textContent).toContain('Built-in')
    expect(row('minimal').textContent).toContain('Built-in')
    expect(row('research').textContent).not.toContain('Built-in')
    await click(row('coding'))
    expect(host.querySelector('section[aria-label="Profile editor"] header')!.textContent).toContain('Editing a built-in saves a copy named “coding”')
    await click(row('research'))
    expect(host.querySelector('section[aria-label="Profile editor"] header')!.textContent).not.toContain('Built-in profile')
  })
})

describe('Attention', () => {
  test('lists a compact card per offer, and acting there updates Settings, and the other way round', async () => {
    mounted = await render(createElement(Fragment, null, createElement(Offers), createElement(Profiles)))
    await flush()
    const inbox = mounted.host.querySelector('ul[aria-label="Suggested profiles"]')!
    expect(inbox.textContent).toContain('Suggested profile from')
    expect(inbox.querySelectorAll('article')).toHaveLength(2)
    expect(suggested(mounted.host)!.querySelectorAll('article')).toHaveLength(2)

    // Accept in the Inbox: gone from both, and the profile is listed in Settings.
    await click(buttonByText(cardOf(inbox, 'demo-reader'), 'Accept')!)
    await flush()
    expect(inbox.querySelectorAll('article')).toHaveLength(1)
    expect(suggested(mounted.host)!.querySelectorAll('article')).toHaveLength(1)
    expect(rows(mounted.host).some((r) => r!.includes('demo-reader'))).toBe(true)

    // Dismiss in Settings: gone from the Inbox too, which then renders nothing.
    const section = suggested(mounted.host)!
    await click(buttonByText(cardOf(section, 'github-triage'), 'Dismiss')!)
    await flush()
    expect(mounted.host.querySelector('ul[aria-label="Suggested profiles"]')).toBeNull()
    expect(suggested(mounted.host)).toBeNull()
    expect(api.profile_offer_accept).toHaveBeenCalledTimes(1)
    expect(api.profile_offer_dismiss).toHaveBeenCalledTimes(1)
  })

  test('refetches every 30 s while mounted', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] })
    try {
      mounted = await render(createElement(Offers))
      await flush()
      expect(api.profile_offers_list).toHaveBeenCalledTimes(1)
      offers = [...offers, offer('mcp:late:1', 'mcp:late', { name: 'late-arrival', groups: { web: 'included' } }, 9_000)]
      await act(async () => vi.advanceTimersByTime(30_000))
      await flush()
      expect(api.profile_offers_list).toHaveBeenCalledTimes(2)
      expect(cards(mounted.host).map((c) => c.querySelector('h4')!.textContent)).toEqual(['late-arrival', 'github-triage', 'demo-reader'])
    } finally {
      vi.useRealTimers()
    }
  })
})
