import '@/components/settings/test-dom'
import { createElement, useState } from 'react'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { click, render, summary, type Rendered } from '@/components/profiles/test-kit'
import { flush } from '@/components/settings/link-test-kit'
import type * as Rpc from '@/lib/rpc'
import { disconnected, type Discovery } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'
import { NewChatProfileMenu } from './NewChatPane'

const api = vi.hoisted(() => ({
  profiles_list: vi.fn(),
  profile_measure: vi.fn(),
}))
const navigate = vi.hoisted(() => vi.fn())
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useRouter: () => ({ navigate }),
}))

const engineWith = (...methods: string[]): Discovery => ({
  ...disconnected(),
  phase: 'ready',
  document: { methods: methods.map((name) => ({ name })), 'x-theuth': { subscriptions: [], events: [] } } as never,
})

let mounted: Rendered | undefined
let stubbed: (() => void) | undefined

function stubMedia(matches: boolean) {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches,
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  stubbed = () => {
    window.matchMedia = prev
  }
}

function StatefulMenu({ onRecorded }: { onRecorded: (v: string[] | undefined) => void }) {
  const [value, setValue] = useState<string[] | undefined>(undefined)
  return createElement(
    TooltipProvider,
    null,
    createElement(NewChatProfileMenu, {
      value: value ?? [],
      onChange: (next) => {
        setValue(next)
        onRecorded(next)
      },
    }),
  )
}

beforeEach(() => {
  useConnection.setState({ discovery: engineWith('profiles_list', 'profile_measure') })
  api.profiles_list.mockResolvedValue([
    summary('coding', { description: 'Files, shell, and code index.', token_size: 34_000, states: { files: 'included', shell: 'included' } }),
    summary('research', { description: 'Web search and documents.', token_size: 29_000, states: { web: 'included', browser: 'included' } }),
    summary('writing', { description: 'Documents and visual previews.', token_size: 24_000, states: { knowledge: 'included' } }),
    summary('everything', { description: 'Unrestricted access.', token_size: 88_000, states: { files: 'included', shell: 'included', web: 'included', browser: 'included', knowledge: 'included', subagents: 'included' } }),
  ])
  api.profile_measure.mockResolvedValue({
    token_size: 41_000,
    everything_size: 88_000,
    measured_bytes: 164_000,
    everything_measured_bytes: 352_000,
    token_model: 'claude-sonnet-4',
  })
})

afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
  stubbed?.()
  stubbed = undefined
  document.body.innerHTML = ''
  vi.clearAllMocks()
})

describe('NewChatProfileMenu', () => {
  test('renders Everything by default, stacks checkboxes, shows measured totals + Edit profiles link, and clears back to Everything', async () => {
    stubMedia(true)
    const history: (string[] | undefined)[] = []
    mounted = await render(createElement(StatefulMenu, { onRecorded: (v) => history.push(v) }))
    await flush()

    const trigger = () => mounted!.host.querySelector<HTMLButtonElement>('button')!
    expect(trigger().getAttribute('aria-label')).toBe('Profile: Everything')
    expect(trigger().querySelector('svg.lucide-layers')).not.toBeNull()
    expect(trigger().textContent).toBe('')
    await click(trigger())
    await flush()

    const sheet = document.querySelector<HTMLElement>('[role=dialog]')!
    expect(sheet.textContent).toContain('Tool profile for this chat')
    expect(sheet.textContent).toContain('fixed once the chat starts')
    expect(sheet.textContent).toContain('Everything')
    expect(sheet.textContent).toContain('88k tok')
    expect(sheet.textContent).toContain('Coding')
    expect(sheet.textContent).toContain('34k tok')
    expect(sheet.textContent).toContain('Research')
    expect(sheet.textContent).toContain('29k tok')
    expect(sheet.textContent).toContain('Writing')
    expect(sheet.textContent).toContain('24k tok')

    const checkboxByName = (name: string) =>
      [...sheet.querySelectorAll<HTMLElement>('[role=checkbox], [role=menuitemcheckbox]')].find((el) =>
        el.textContent?.includes(name),
      )!

    // Built-in `everything` appears once as the top default checkbox and starts checked.
    const everythingBoxes = [...sheet.querySelectorAll<HTMLElement>('[role=checkbox], [role=menuitemcheckbox]')].filter((el) =>
      el.textContent?.includes('Everything'),
    )
    expect(everythingBoxes).toHaveLength(1)
    expect(checkboxByName('Everything').getAttribute('aria-checked')).toBe('true')
    expect(checkboxByName('Coding').getAttribute('aria-checked')).toBe('false')

    // Ticking Coding unticks Everything and highlights the Layers icon in foreground colour.
    await click(checkboxByName('Coding'))
    await flush()
    expect(history.at(-1)).toEqual(['coding'])
    expect(checkboxByName('Everything').getAttribute('aria-checked')).toBe('false')
    expect(checkboxByName('Coding').getAttribute('aria-checked')).toBe('true')
    expect(trigger().getAttribute('aria-label')).toBe('Profile: Coding')
    expect(trigger().className).toContain('text-foreground')
    expect(sheet.textContent).toContain('34k tok')
    expect(sheet.textContent).toContain('vs 88k tok')

    // Ticking Research stacks Coding + Research and shows engine-measured stacked total in the footer.
    await click(checkboxByName('Research'))
    await flush()
    expect(history.at(-1)).toEqual(['coding', 'research'])
    expect(checkboxByName('Coding').getAttribute('aria-checked')).toBe('true')
    expect(checkboxByName('Research').getAttribute('aria-checked')).toBe('true')
    expect(trigger().getAttribute('aria-label')).toBe('Profile: Coding + Research')
    expect(api.profile_measure).toHaveBeenCalledTimes(1)
    expect(sheet.textContent).toContain('41k tok')
    expect(sheet.textContent).toContain('vs 88k tok')

    // Ticking a 3rd profile lists all names in aria-label and collapses mobile active value to "3 profiles".
    await click(checkboxByName('Writing'))
    await flush()
    expect(history.at(-1)).toEqual(['coding', 'research', 'writing'])
    expect(trigger().getAttribute('aria-label')).toBe('Profile: Coding + Research + Writing')
    expect(trigger().querySelector('[data-active-value]')?.textContent).toBe('3 profiles')

    // Unticking all 3 returns to Everything (undefined) and mutes the icon again.
    await click(checkboxByName('Coding'))
    await click(checkboxByName('Research'))
    await click(checkboxByName('Writing'))
    await flush()
    expect(history.at(-1)).toBeUndefined()
    expect(checkboxByName('Everything').getAttribute('aria-checked')).toBe('true')
    expect(trigger().getAttribute('aria-label')).toBe('Profile: Everything')
    expect(trigger().querySelector('[data-active-value]')).toBeNull()

    // Footer includes an 'Edit profiles…' link to /settings/profiles.
    const editLink = sheet.querySelector<HTMLAnchorElement>('a[href="/settings/profiles"]')!
    expect(editLink).not.toBeNull()
    expect(editLink.textContent).toContain('Edit profiles')
    await click(editLink)
    await flush()
    expect(navigate).toHaveBeenCalledWith({ to: '/settings/$tab', params: { tab: 'profiles' } })
  })

  test('stays hidden and skips profiles_list when the engine does not advertise profiles_list', async () => {
    useConnection.setState({ discovery: engineWith('list_sessions') })
    mounted = await render(
      createElement(
        TooltipProvider,
        null,
        createElement(NewChatProfileMenu, { value: [], onChange: () => {} }),
      ),
    )
    await flush()
    expect(mounted.host.querySelector('button')).toBeNull()
    expect(api.profiles_list).not.toHaveBeenCalled()
  })
})
