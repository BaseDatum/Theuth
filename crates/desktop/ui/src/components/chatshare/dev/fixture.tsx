// 251 owner UI visual check, dev only: `bunx vite` then open `/src/components/chatshare/dev/fixture.html?state=<s>`
// (`&theme=dark`). No engine: the `chat_share_*` calls answer from the mirror's shapes below. States: `form` (the
// dialog), `interact` (interact + the destructive warning), `result` (the link and the key), `refused` (sharing off),
// `chat` (banner, presence chip, a guest's bubble, an approval a guest turn raised), `settings` (Settings › Sharing).
import '@/styles.css'
import { QueryClientProvider } from '@tanstack/react-query'
import { RouterProvider, createMemoryHistory, createRootRoute, createRouter } from '@tanstack/react-router'
import { MoreHorizontal } from 'lucide-react'
import { StrictMode, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { SharingOverviewTab } from '@/components/settings/SharingHub'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useIsMobile } from '@/hooks/use-mobile'
import type { Api } from '@/rpc/bindings/client'
import { RpcError, type RpcClient } from '@/rpc/client'
import { active } from '@/store/engine-scope'
import { GuestAskedLine, GuestMessage } from '../GuestMessage'
import { PhonePresence, PresenceChip } from '../PresenceChip'
import { ShareChatDialog } from '../ShareChatDialog'
import { SharedBanner } from '../SharedBanner'
import type { ChatShare, ChatShareCreated, ChatSharePresence } from '../chatshare-wire'

const query = new URLSearchParams(location.search)
const state = query.get('state') ?? 'form'
document.documentElement.classList.toggle('dark', query.get('theme') === 'dark')

const NOW = Date.now()
const share = (over: Partial<ChatShare>): ChatShare => ({
  id: 'cs1',
  session: 's1',
  mode: 'interact',
  ceiling: 'read_only',
  key_required: true,
  label: 'For Ana',
  host: 'chat.sky.tun.zip',
  created_ms: NOW - 40 * 60_000,
  expires_ms: NOW + 23 * 3_600_000,
  ended_ms: null,
  ended_by: null,
  created_by: 'ui',
  state: 'live',
  viewers: 2,
  ...over,
})
const SHARES: ChatShare[] = [
  share({}),
  share({ id: 'cs2', mode: 'observe', ceiling: null, key_required: false, label: 'Team standup', expires_ms: NOW + 6 * 86_400_000, viewers: 1 }),
]
const PRESENCE: ChatSharePresence[] = [
  { type: 'ChatSharePresence', share: 'cs1', session: 's1', count: 2, viewers: [
    { guest: 'g_1a2b3c4d', name: 'Ana', since_ms: NOW - 12 * 60_000, sockets: 1 },
    { guest: 'g_5e6f7a8b', name: 'Bob', since_ms: NOW - 3 * 60_000, sockets: 2 },
  ] },
]
const CREATED: ChatShareCreated = { share: share({ id: 'cs3', label: null }), url: 'https://chat.sky.tun.zip/c/#Q2hhdFNoYXJlVG9rZW4x', key: 'K7QM-X4RZ' }

const answers: Record<string, (p: unknown[]) => unknown> = {
  chat_share_list: ([session]) => (state === 'form' || state === 'interact' || state === 'refused' ? SHARES.slice(0, 1) : SHARES.filter((s) => session === null || s.session === session)),
  chat_share_presence: () => PRESENCE,
  chat_share_create: () => {
    if (state === 'refused') throw new RpcError(-32000, 'Public sharing is off in Settings › Sharing')
    return CREATED
  },
  chat_share_link: () => ({ url: CREATED.url }),
  chat_share_rotate_key: () => ({ ...CREATED, key: 'WXYZ-2345' }),
  chat_share_revoke: () => [],
}
const client = { call: async (m: string, p: unknown[]) => answers[m]?.(p) ?? Promise.reject(new Error(`fixture: ${m}`)) }
const base: Record<string, (...a: never[]) => Promise<unknown>> = {
  list_sessions: async () => [{ id: 's1', title: 'Release notes for 0.42', created_at: new Date(NOW).toISOString() }],
  sharing_list: async () => ({
    partial: [],
    rows: [
      { kind: 'chat_share', id: 'cs1', title: 'Release notes for 0.42', audience: 'link · key', state: 'live', created_ms: NOW - 40 * 60_000, last_access_ms: NOW - 3 * 60_000, parent: null, revocable: true, permission: 'interact', count: 2, expires_ms: SHARES[0]!.expires_ms },
      { kind: 'public_share', id: 'p1', title: 'docs/site', audience: 'public', state: 'live', created_ms: NOW - 86_400_000, last_access_ms: null, parent: null, revocable: true, permission: null, count: null, expires_ms: null },
    ],
  }),
}
const api = new Proxy(base as unknown as Api, {
  get: (t, name: string) => (t as unknown as typeof base)[name] ?? (async () => Promise.reject(new Error(`fixture: ${name} not answered`))),
})
const conn = active().connection
conn.setState({ api, client: client as unknown as RpcClient, state: 'open', discovery: { ...conn.getState().discovery, phase: 'legacy' } } as never)

/** Press a button by its text once it is on the page (the dialog portals in after mount). */
function press(label: string, then?: () => void) {
  const id = window.setInterval(() => {
    const b = [...document.querySelectorAll('button')].find((x) => x.textContent?.trim() === label || x.textContent?.includes(label))
    if (!b) return
    window.clearInterval(id)
    b.click()
    then?.()
  }, 50)
}

function Chat() {
  const mobile = useIsMobile()
  return (
    <div className="flex h-dvh flex-col bg-background">
      <header className="flex h-[52px] shrink-0 items-center gap-2 border-b border-border-subtle px-3">
        <span className="min-w-0 flex-1 truncate text-sm font-medium">Release notes for 0.42</span>
        <PresenceChip session="s1" mode={mobile ? 'bar' : 'full'} />
        <span className="grid size-9 place-items-center text-fg-secondary">
          <MoreHorizontal className="size-5" />
        </span>
      </header>
      <SharedBanner session="s1" />
      <div className="mx-auto flex w-full min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-4 py-4 md:max-w-[768px]">
        <div className="flex justify-end">
          <div className="max-w-[85%] rounded-[22px] bg-layer-3 px-4 py-2.5 md:max-w-[70%]">Draft the release notes for 0.42 from the merged PRs.</div>
        </div>
        <p className="text-[15px] leading-7">Here is a first draft: three features, two fixes, one breaking change in the config format.</p>
        <GuestMessage guest={{ share: 'cs1', guest: 'g_1a2b3c4d', name: 'Ana' }} text="Can you add the migration steps for the config change?" at={NOW - 2 * 60_000} />
        <div className="rounded-xl border border-warning-border bg-warning-bg/40 px-4 py-3 text-sm">
          <div className="font-medium text-warning">approval: write_file (changes files)</div>
          <GuestAskedLine approval={{ requested_by: { share: 'cs1', guest: 'g_1a2b3c4d', name: 'Ana' } }} />
          <pre className="mt-1 font-mono text-xs text-fg-secondary">docs/release/0.42.md</pre>
        </div>
      </div>
      <div className="shrink-0 px-4 pb-2">
        <div className="mx-auto h-12 rounded-2xl border border-border-subtle bg-layer-1 md:max-w-[768px]" />
      </div>
      {mobile && (
        <div className="flex h-4 items-center justify-center gap-1.5 text-[10px] text-fg-tertiary">
          <span>12 ev/s</span>
          <PhonePresence />
        </div>
      )}
    </div>
  )
}

function Fixture() {
  useEffect(() => {
    if (state === 'interact') press('Interact', () => press('Can delete'))
    if (state === 'result' || state === 'refused') press('Create link')
  }, [])
  if (state === 'chat') return <Chat />
  if (state === 'settings')
    return (
      <div className="h-dvh overflow-y-auto">
        <div className="mx-auto flex max-w-[768px] flex-col px-4 py-8">
          <SharingOverviewTab />
        </div>
      </div>
    )
  return (
    <div className="h-dvh p-4 text-sm text-fg-tertiary">
      chat share fixture · {state}
      <ShareChatDialog session="s1" title="Release notes for 0.42" open onOpenChange={() => undefined} />
    </div>
  )
}

const router = createRouter({ routeTree: createRootRoute({ component: Fixture }), history: createMemoryHistory() })

createRoot(document.getElementById('root') as HTMLElement).render(
  <StrictMode>
    <QueryClientProvider client={active().qc}>
      <TooltipProvider>
        <RouterProvider router={router} />
      </TooltipProvider>
    </QueryClientProvider>
  </StrictMode>,
)
