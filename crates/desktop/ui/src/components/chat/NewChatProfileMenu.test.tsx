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
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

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
  useConnection.setState({ discovery: engineWith('profiles_list') })
  api.profiles_list.mockResolvedValue([
    summary('coding', { description: 'Files, shell, and code index.', token_size: 4_200 }),
    summary('research', { description: 'Web search and documents.', token_size: 6_800 }),
    summary('everything', { description: 'Unrestricted access.', token_size: 42_000 }),
  ])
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
  test('renders Everything by default, lets the owner pick and stack profiles, and resets to Everything', async () => {
    // Mobile bottom sheet uses standard buttons (Radix DropdownMenu pointer events need full browser),
    // which exercises the exact same PickerItem / toggle / Everything logic in jsdom.
    stubMedia(true)
    const history: (string[] | undefined)[] = []
    mounted = await render(createElement(StatefulMenu, { onRecorded: (v) => history.push(v) }))
    await flush()

    const trigger = mounted.host.querySelector<HTMLButtonElement>('button[aria-label="Profile: Everything"]')!
    expect(trigger).not.toBeNull()
    await click(trigger)
    await flush()

    const sheet = document.querySelector<HTMLElement>('[role=dialog]')!
    expect(sheet.textContent).toContain('Everything')
    expect(sheet.textContent).toContain('Coding')
    expect(sheet.textContent).toContain('4.2k tok')
    expect(sheet.textContent).toContain('Research')
    expect(sheet.textContent).toContain('6.8k tok')
    // Built-in `everything` is represented once as the top default item, not duplicated below.
    expect([...sheet.querySelectorAll('button')].filter((b) => b.textContent?.includes('Everything'))).toHaveLength(1)

    const itemByText = (name: string) =>
      [...sheet.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes(name))!

    await click(itemByText('Coding'))
    await flush()
    expect(history.at(-1)).toEqual(['coding'])
    expect(mounted.host.querySelector('button')?.getAttribute('aria-label')).toBe('Profile: Coding')

    await click(itemByText('Research'))
    await flush()
    expect(history.at(-1)).toEqual(['coding', 'research'])
    expect(mounted.host.querySelector('button')?.getAttribute('aria-label')).toBe('Profile: Coding + Research')

    await click(itemByText('Everything'))
    await flush()
    expect(history.at(-1)).toBeUndefined()
    expect(mounted.host.querySelector('button')?.getAttribute('aria-label')).toBe('Profile: Everything')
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
