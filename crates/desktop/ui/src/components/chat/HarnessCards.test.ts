import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import type * as Files from '@/lib/files'
import { classify, type Injected } from '@/lib/injected'
import type * as Rpc from '@/lib/rpc'
import { useToolRuns } from '@/lib/tool-runs'
import type { ContextEntry } from '@/rpc/bindings/method.agent.output'
import { DisclosureScope } from './disclosure'
import { BroadcastCard, ContactInboxCard, ContactMessageCard, EngineRestartCard, MovedCard, restartLine, WakeCard } from './HarnessCards'

// As `disclosure.test.ts`: the cards' module graph (MessageAssistant) reaches the router and the theme listener.
vi.mock('@tanstack/react-router', () => ({
  Link: ({ children, to, params, className, title }: { children: unknown; to: string; params: Record<string, string>; className?: string; title?: string }) =>
    createElement('a', { href: to.replace(/\$(\w+)/g, (_, k: string) => params[k] ?? ''), className, title }, children as never),
  useNavigate: () => () => {},
}))
vi.mock('@/lib/theme', () => ({ subscribeDark: () => () => {} }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/lib/files', async (original) => ({ ...(await original<typeof Files>()), resolveFile: (_api: unknown, path: string) => `asset://${path}` }))

const moved = (attrs: string) => classify(`<session_moved ${attrs}/>`)![0] as Extract<Injected, { kind: 'moved' }>
const render = (el: ReactElement) => renderToStaticMarkup(createElement(DisclosureScope, { value: 's' }, el))

test('183 mock panel 4: MovedCard says where, from where and what changed; the agent\'s note folds, never as XML', () => {
  const m = moved(`to="xeus" from="Sky's MacBook" os="Arch Linux" arch="x86_64" host="xeus" cwd="/home/sky/Develop/theuth" at="11:42:07" reason="moved" jobs_left="1" runtime="reset" approvals="ask"`)
  const html = render(createElement(MovedCard, { id: 'e1', ...m }))
  expect(html).toContain('Session moved to xeus · Arch Linux')
  expect(html).toContain('>~/Develop/theuth</code>')
  expect(html).toContain('from Sky&#x27;s MacBook · 11:42 · Python runtime reset · 1 job left on Sky&#x27;s MacBook · approvals kept: Ask')
  expect(html).toContain('What the agent was told')
  expect(html).not.toContain('&lt;session_moved')
  // Opened, the note shows as its fields.
  useToolRuns.setState({ disclosed: { 's|moved': true } })
  const open = render(createElement(MovedCard, { id: 'e1', ...m }))
  expect(open).toMatch(/<dt[^>]*>jobs_left<\/dt><dd[^>]*>1<\/dd>/)
  expect(open).not.toContain('session_moved')
  // W-9: a cwd missing on the taker says so; nothing ran in Python, no jobs stayed, messaging off.
  const missing = render(createElement(MovedCard, { id: 'e2', ...moved('to="xeus" from="mac" cwd="/home/sky" cwd_missing="true" cwd_was="/Users/sky/Develop/theuth" at="09:01:00" jobs_left="0" runtime="none" approvals="off" messaging="off"') }))
  expect(missing).toContain('~/Develop/theuth does not exist on xeus — working in ~')
  expect(missing).toContain('from mac · 09:01 · approvals kept: Off · agent messaging off')
  expect(missing).not.toContain('Python runtime reset')
})

test('183 §12.4: EngineRestartCard reads the resume, never the tag', () => {
  const r = classify(`<engine_restart at="11:42:07" after="4s" kind="transfer" from="Sky's MacBook" to="xeus" os="Arch Linux" cwd="/x" replayed="0" interrupted="1"/>`)![0] as Extract<Injected, { kind: 'engine_restart' }>
  const html = render(createElement(EngineRestartCard, r))
  expect(html).toContain('Resumed on xeus after 4 s · moved from Sky&#x27;s MacBook · 1 call interrupted')
  expect(html).not.toContain('engine_restart')
  // Opened (the reader's state in the store), the card shows the note as its fields; closed, only the summary.
  expect(html).not.toMatch(/<dt/)
  useToolRuns.setState({ disclosed: { 's|restart': true } })
  const open = render(createElement(EngineRestartCard, r))
  expect(open).toMatch(/<dt[^>]*>replayed<\/dt><dd[^>]*>0<\/dd>/)
  expect(open).not.toContain('engine_restart')
  useToolRuns.setState({ disclosed: {} })
  expect(restartLine({ ...r, cause: 'takeover', replayed: 2, interrupted: 0 })).toBe("Resumed on xeus after 4 s · taken over from Sky's MacBook · 2 calls replayed")
  expect(restartLine({ clock: '', after: 75, cause: 'crash', replayed: 0, interrupted: 2 })).toBe('Resumed after 1 min · the engine crashed · 2 calls interrupted')
})

test('183 §12.4: ContactMessageCard names the sender, machine and cap; says it is untrusted and that the contact sees only this answer', () => {
  const m = classify('<contact_message contact="bob" machine="Bob&apos;s MacBook" export="ops-chat" cap="read_only">\nThis message comes from bob, a contact outside your mesh.\nIs the build green?\n</contact_message>')![0] as Extract<Injected, { kind: 'contact_message' }>
  const html = render(createElement(ContactMessageCard, { id: 'e1', ...m }))
  expect(html).toContain('bob')
  expect(html).toContain('· read only')
  expect(html).toContain('Is the build green?')
  expect(html).toContain('from a contact · untrusted input')
  expect(html).toContain('will see only this turn&#x27;s answer')
  expect(html).not.toContain('&lt;contact_message')
  const mutating = render(createElement(ContactMessageCard, { id: 'e2', ...m, cap: 'mutating' }))
  expect(mutating).toContain('· can change things')
  // The contact's words are text: a remote image and a link stay inert.
  const hostile = render(createElement(ContactMessageCard, { id: 'e3', ...m, text: '![x](http://attacker/x.png) [go](http://attacker/go)' }))
  expect(hostile).toContain('![x](http://attacker/x.png) [go](http://attacker/go)')
  expect(hostile).not.toContain('<img')
  expect(hostile).not.toContain('href=')
})

test('183 §12.4: ContactInboxCard says whose inbox it is and the cap every turn runs under', () => {
  const c = classify('<contact_inbox contact="bob" machine="Bob\'s MacBook" export="research" cap="read_only"/>\nMessages in this session come from bob, a contact outside your mesh.')![0] as Extract<Injected, { kind: 'contact_inbox' }>
  const html = render(createElement(ContactInboxCard, { id: 'e1', ...c }))
  expect(html).toContain('Inbox for bob')
  expect(html).toContain('Bob&#x27;s MacBook')
  expect(html).toContain('read only')
  expect(html).toContain('research')
  expect(html).toContain('read only: tools that change things are refused.')
  expect(render(createElement(ContactInboxCard, { id: 'e2', ...c, cap: 'mutating' }))).toContain('can change things: destructive tools are refused.')
  expect(html).not.toContain('&lt;contact_inbox')
})

test('BroadcastCard renders attachments from stored context or optimistic files, strips binary tokens, and handles file-only broadcasts', () => {
  const wrap = (el: ReactElement) =>
    renderToStaticMarkup(
      createElement(QueryClientProvider, { client: new QueryClient() }, createElement(TooltipProvider, null, createElement(DisclosureScope, { value: 's' }, el))),
    )
  const shot = '/data/attachments/ab12.png'
  const context = {
    target: { kind: 'message', seq: 3 },
    active: true,
    removed: false,
    remove_with: [],
    attachments: [{ mime: 'image/png', name: 'ab12.png', path: shot, removed: false, target: { kind: 'binary', seq: 3, part: 1 } }],
  } as unknown as ContextEntry

  const stored = wrap(createElement(BroadcastCard, { id: '01a0', count: 2, text: 'check this[image: ab12.png]', context, session: 's1' }))
  expect(stored).toContain(`src="asset://${shot}"`)
  expect(stored).toContain('check this')
  expect(stored).not.toContain('[image: ab12.png]')

  const fileOnly = wrap(createElement(BroadcastCard, { id: '01a0', count: 3, text: '', files: ['/data/attachments/report.pdf'], session: 's1' }))
  expect(fileOnly).toContain('report.pdf')
  expect(fileOnly).toContain('3 sessions')
})

test('WakeCard shows the comments of a comment wake as a Comments section, markdown rendered', () => {
  const w = classify(`Wake: task 12 — Rotate the relay certificate. Reason: comment. Do not switch to another task until this wake is handled.\n\n<task id="12" state="todo" owner="agent:ops">\nRenew and reload.\n</task>\n\n<comments>\n**agent:cto** (2023-11-14 22:14): Agreed, ok to proceed.\n</comments>`)![0] as Extract<Injected, { kind: 'wake' }>
  const closed = render(createElement(WakeCard, { id: 'w1', ...w }))
  expect(closed).toContain('Comments')
  useToolRuns.setState({ disclosed: { 's|section|Comments': true } })
  const open = render(createElement(WakeCard, { id: 'w1', ...w }))
  expect(open).toContain('Agreed, ok to proceed.')
  expect(open).toMatch(/data-streamdown="strong">agent:cto<\/span>/)
  expect(open).not.toContain('&lt;comments')
  useToolRuns.setState({ disclosed: {} })
  // No comments, no section.
  expect(render(createElement(WakeCard, { id: 'w2', kind: 'wake', reason: 'manual' }))).not.toContain('Comments')
})

const wakeOf = (text: string) => classify(text)![0] as Extract<Injected, { kind: 'wake' }>
const ANOMALY = (body: string) => `Wake: no task. Reason: anomaly. Do not switch to another task until this wake is handled.\n\n<anomaly>\n${body}\n</anomaly>`
const LOOPER = 'Team health anomaly for agent `looper`:\n- rule: spawns\n- value: 12 (threshold: 10)\n- window_ms: 3600000\n- sessions: 01a2475c-0d35-761e-99eb-528199b3fa37, 01a2576f-aaaa-7bbb-8ccc-000000000001'

test('WakeCard shows an anomaly wake as a card: agent, rule, value against threshold, window and linked sessions, never the markup', () => {
  const html = render(createElement(WakeCard, { id: 'w1', ...wakeOf(ANOMALY(LOOPER)) }))
  expect(html).toContain('Anomaly')
  expect(html).toContain('looper is over its spawns limit')
  expect(html).toContain('Subagent spawns')
  expect(html).toContain('(spawns)')
  expect(html).toMatch(/<b>12<\/b> against a threshold of <b>10<\/b>/)
  expect(html).toContain('last 1 h')
  expect(html).toMatch(/<a href="\/c\/01a2475c-0d35-761e-99eb-528199b3fa37"[^>]*title="01a2475c-0d35-761e-99eb-528199b3fa37"[^>]*>01a2475c<\/a>/)
  expect(html).toMatch(/<a href="\/c\/01a2576f-aaaa-7bbb-8ccc-000000000001"[^>]*title="01a2576f-aaaa-7bbb-8ccc-000000000001"[^>]*>01a2576f<\/a>/)
  expect(html).not.toContain('×')
  expect(html).not.toContain('&lt;anomaly')
  expect(html).not.toContain('<anomaly')
  expect(html).not.toContain('Team health anomaly for agent')
})

test('WakeCard anomaly: none for no sessions, linked stale_doing tasks, a 30 min window', () => {
  const html = render(createElement(WakeCard, { id: 'w2', ...wakeOf(ANOMALY('Team health anomaly for agent `coder`:\n- rule: stale_doing\n- value: 2 (threshold: 1)\n- window_ms: 1800000\n- sessions: (none)\n- stale_doing: 01a25643-aaaa, 01a25652-bbbb'))}))
  expect(html).toContain('coder has stale doing tasks')
  expect(html).toContain('Tasks doing with no progress')
  expect(html).toContain('last 30 min')
  expect(html).toContain('none')
  expect(html).not.toContain('href="/c/')
  expect(html).toMatch(/<a href="\/tasks\/01a25643-aaaa"[^>]*title="01a25643-aaaa"[^>]*>01a25643-aaaa<\/a>/)
  expect(html).toMatch(/<a href="\/tasks\/01a25652-bbbb"[^>]*title="01a25652-bbbb"[^>]*>01a25652-bbbb<\/a>/)
  // No stale_doing line, no Tasks row.
  expect(render(createElement(WakeCard, { id: 'w3', ...wakeOf(ANOMALY(LOOPER)) }))).not.toContain('>Tasks<')
})

test('WakeCard anomaly links task-scoped wakes, shows raised count > 1, and keeps the threshold tick inside the bar when value <= threshold', () => {
  const raised = `Wake: task 01a25782-0306 — Keep health clean. Reason: anomaly. (Raised 3 times.) Do not switch to another task until this wake is handled.\n\n<anomaly>\nTeam health anomaly for agent \`looper\`:\n- rule: spawns\n- value: 10 (threshold: 10)\n- window_ms: 3600000\n- sessions: (none)\n</anomaly>`
  const html = render(createElement(WakeCard, { id: 'w6', ...wakeOf(raised) }))
  expect(html).toContain('×3')
  expect(html).toMatch(/<a href="\/tasks\/01a25782-0306"[^>]*title="01a25782-0306"[^>]*>2-0306<\/a>/)
  // Threshold tick must stay inside the bar (never left:100% which overhangs by its 2px width).
  expect(html).toContain('style="left:min(100%, calc(100% - 2px))"')
  expect(html).not.toContain('style="left:100%"')

  const under = ANOMALY('Team health anomaly for agent `looper`:\n- rule: spawns\n- value: 5 (threshold: 10)\n- window_ms: 3600000\n- sessions: (none)')
  const underHtml = render(createElement(WakeCard, { id: 'w7', ...wakeOf(under) }))
  expect(underHtml).toContain('style="left:min(100%, calc(100% - 2px))"')
  expect(underHtml).not.toContain('style="left:100%"')
})

test('WakeCard anomaly whose body does not parse shows the text as written inside the card', () => {
  const html = render(createElement(WakeCard, { id: 'w4', ...wakeOf(ANOMALY('the engine said something new')) }))
  expect(html).toContain('Anomaly')
  expect(html).toContain('the engine said something new')
  expect(html).not.toContain('&lt;anomaly')
})

test('WakeCard of a task wake is unchanged by the anomaly card: wake label, reason chip, task link', () => {
  const html = render(createElement(WakeCard, { id: 'w5', ...wakeOf('Wake: task 12 — Rotate the cert. Reason: comment. Do not switch to another task until this wake is handled.\n\n<task id="12" state="todo" owner="agent:ops">\nRenew.\n</task>') }))
  expect(html).toContain('>wake<')
  expect(html).toContain('href="/tasks/12"')
  expect(html).not.toContain('Anomaly')
})
