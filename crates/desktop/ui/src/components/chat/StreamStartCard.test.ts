import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement as h } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import { fromHistory } from '@/store/reduce'
import type { Entry } from '@/store/sessions'
import { Message } from './Message'

vi.mock('@tanstack/react-router', () => ({ Link: ({ children }: { children: unknown }) => children, useNavigate: () => () => {} }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/lib/theme', () => ({ subscribeDark: () => () => {} }))
vi.mock('@/components/ui/tooltip', () => ({ Tooltip: ({ children }: { children: unknown }) => children, TooltipTrigger: ({ children }: { children: unknown }) => children, TooltipContent: () => null }))

const U = (n: number) => `01a257a5-aa8c-7477-a2c3-6388051783${String(n).padStart(2, '0')}`
const NOTICE = `<stream>\nYou are parallel stream \`s1\` of agent \`frontend\`'s desk (stream 0 is \`s0\`, \`session:${U(0)}\`). Live sibling streams: s0 (session:${U(0)}), s37 (session:${U(37)}). You share this desk's log (\`log_search(scope="desk")\`), desk-level ledger, and knowledge bundle; reach siblings directly with \`send_message\` / \`discover_peers\` when coordinating. Never write the desk journal (only \`s0\` writes the journal) — finish your assigned request and stop.\n</stream>`
const WAKE = 'Wake: task 01a257a5-aa8c-7477-a2c3-638051783f8e — ⌘Z freeze on undo. Reason: review. Do not switch to another task until this wake is handled.\n\n<task id="01a257a5-aa8c-7477-a2c3-638051783f8e" state="review" owner="agent:frontend" project="Theuth" thread="x">\nUndo freezes the editor.\n</task>'

const html = (text: string) =>
  (fromHistory({ context: null, peer: null, role: 'user', text, turn: 1 }) as Entry[])
    .map((entry) => renderToStaticMarkup(h(QueryClientProvider, { client: new QueryClient() }, h(Message, { entry, prompts: null, session: 's' }))))
    .join('')

test('a desk stream\'s first input renders a Parallel stream card above the wake card, never the raw notice', () => {
  const out = html(`${NOTICE}\n\n${WAKE}`)
  expect(out).toContain('aria-label="Parallel stream s1"')
  expect(out).toContain('Parallel stream')
  expect(out).toContain('>s1</span>')
  expect(out).toContain('of frontend&#x27;s desk')
  expect(out).toMatch(/Live siblings<\/dt><dd[^>]*><span[^>]*>s0<\/span><span[^>]*>s37<\/span><\/dd>/)
  expect(out).toContain('Never writes the journal')
  expect(out).not.toContain('You are parallel stream')
  expect(out).not.toContain('&lt;stream')
  expect(out.indexOf('Parallel stream')).toBeLessThan(out.indexOf('⌘Z freeze on undo'))
  expect(out).not.toContain('<button')
})

test('human words after the notice show under the stream card', () => {
  const out = html(`${NOTICE}\n\nplease look at the undo freeze`)
  expect(out).toContain('please look at the undo freeze')
  expect(out).not.toContain('You are parallel stream')
})

test('a non-desk chat stream renders "of this chat" and shows the user prompt', () => {
  const chatNotice = `<stream>\nYou are parallel stream \`s1\` of this session (stream 0 is \`s0\`, \`session:${U(0)}\`). Live sibling streams: s0 (session:${U(0)}). You share this session's log (\`log_search(scope="desk")\`), shared ledger, and knowledge bundle; reach siblings directly with \`send_message\` / \`discover_peers\` when coordinating — finish your assigned request and stop.\n</stream>`
  const out = html(`${chatNotice}\n\ncheck staging deploy`)
  expect(out).toContain('aria-label="Parallel stream s1"')
  expect(out).toContain('of this chat')
  expect(out).toContain('check staging deploy')
  expect(out).not.toContain('Never writes the journal')
  expect(out).not.toContain('You are parallel stream')
})
