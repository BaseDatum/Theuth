// Dev only (design 251 §7 lane 3): a local stand-in for the engine's chat host that speaks the §3 HTTP and WebSocket
// protocol from `../types.ts`, so every guest screen can be exercised and screenshotted without an engine. Never
// imported by the bundle.
//
//   bun run build:chat-guest
//   bun src/chat-guest/dev/mock-server.ts [port] [path/to/guest.html]
//
// Links (each token is a 22-char base64url string):
//   observe + key ABCD-EFGH   http://localhost:4790/c/#observeKeyAAAAAAAAAAAA
//   interact, no key          http://localhost:4790/c/#interactNoKeyAAAAAAAAA
//   unknown token             http://localhost:4790/c/#unknownTokenAAAAAAAAAA
// Controls: POST /mock/revoke (every socket gets `closed{revoked}` + 4001), POST /mock/turn (stream a live turn).

import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import type { ClientFrame, GuestEntry, GuestEvent, OpenOk, ServerFrame } from '../types'

declare const Bun: {
  serve(o: {
    port: number
    fetch(req: Request, server: { upgrade(req: Request, o: { data: unknown }): boolean }): Promise<Response | undefined>
    websocket: { open(ws: Ws): void; message(ws: Ws, msg: string | Uint8Array): void; close(ws: Ws): void }
  }): { port: number }
}
type Ws = { data: { grant?: string; guest?: string; name?: string; share?: string }; send(s: string): void; close(code?: number, reason?: string): void }

const port = Number(process.argv[2] ?? 4790)
const page = process.argv[3] ?? new URL('../../../dist-chat-guest/chat-guest.html', import.meta.url).pathname

// §6 T4: the chat host's CSP, with the page's one inline module script pinned by hash, so the mock proves the bundle
// runs under the real policy (no eval, no external fetch, no inline handlers).
const html = readFileSync(page, 'utf8')
const OPEN = '<script type="module" crossorigin>'
const body = html.slice(html.indexOf(OPEN) + OPEN.length, html.indexOf('</script>'))
const CSP = [
  `default-src 'none'`,
  `script-src 'sha256-${createHash('sha256').update(body).digest('base64')}'`,
  `style-src 'self' 'unsafe-inline'`,
  `img-src 'self' data: blob:`,
  `font-src 'self' data:`,
  `connect-src 'self'`,
  `worker-src 'self' blob:`,
  `frame-src 'none'`,
  `base-uri 'none'`,
  `form-action 'self'`,
  `frame-ancestors 'none'`,
].join('; ')

type Share = { id: string; mode: 'observe' | 'interact'; key: string | null; title: string; live: boolean }
const SHARES: Record<string, Share> = {
  observeKeyAAAAAAAAAAAA: { id: 's_obs', mode: 'observe', key: 'ABCDEFGH', title: 'Rollout review: payments-api', live: true },
  interactNoKeyAAAAAAAAA: { id: 's_int', mode: 'interact', key: null, title: 'Trip planning: Lisbon', live: true },
}
const grants = new Map<string, { share: Share; guest: string; name: string }>()
const badTries = new Map<string, number>()
const sockets = new Set<Ws>()
let seq = 100
const HOUR = 3_600_000
const expires = Date.now() + 23 * HOUR

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json', 'referrer-policy': 'no-referrer' } })
const send = (ws: Ws, f: ServerFrame) => ws.send(JSON.stringify(f))
const rand = () => crypto.randomUUID().replace(/-/g, '')

const METRICS = JSON.stringify({
  root: 'row',
  elements: {
    row: { type: 'Stack', props: { direction: 'horizontal', gap: 'lg' }, children: ['m1', 'm2', 'm3'] },
    m1: { type: 'Metric', props: { label: 'Requests / s', value: '1 240', trend: 'up', delta: '+12%' } },
    m2: { type: 'Metric', props: { label: 'Error rate', value: '0.4%', trend: 'down', delta: '-0.2 pt' } },
    m3: { type: 'Metric', props: { label: 'p99', value: '180 ms', trend: 'flat' } },
  },
})

const REPLY = [
  '## Rollout status',
  '',
  'The canary finished and **all 12 hosts** run `v2.14.0`. Highlights:',
  '',
  '- p99 dropped from 240 ms to **180 ms**',
  '- error rate is down to 0.4% after the retry fix',
  '- no rollback needed',
  '',
  '```json-render',
  METRICS,
  '```',
  '',
  'Traffic path after the change:',
  '',
  '```mermaid',
  'graph LR',
  '  client[Client] --> edge[Edge]',
  '  edge --> api[payments-api]',
  '  api --> db[(Postgres)]',
  '  api --> queue[Queue]',
  '```',
  '',
  '| region | hosts | p99 |',
  '|---|---|---|',
  '| eu-west | 6 | 172 ms |',
  '| us-east | 6 | 188 ms |',
].join('\n')

const HISTORY_OLDER: GuestEntry[] = [
  { kind: 'user', id: 'u1', at: Date.now() - 2 * HOUR, text: 'Start the payments-api rollout to the canary.', author: { kind: 'owner' }, files: [] },
  { kind: 'assistant', id: 'a1', at: Date.now() - 2 * HOUR, text: 'Canary is live on 1 host. I will watch it for 30 minutes before going wide.' },
  { kind: 'compacted', at: Date.now() - HOUR },
]

const HISTORY_NEWEST: GuestEntry[] = [
  { kind: 'user', id: 'u2', at: Date.now() - 20 * 60_000, text: 'How did the rollout go? Show me the numbers and the topology.', author: { kind: 'owner' }, files: [] },
  {
    kind: 'tool',
    call_id: 'c1',
    name: 'shell',
    title: 'kubectl rollout status deploy/payments-api',
    status: 'ok',
    args: { command: 'kubectl rollout status deploy/payments-api -n prod' },
    result: 'deployment "payments-api" successfully rolled out',
    files: [],
  },
  { kind: 'redacted', call_id: 'c2', label: 'Secret shown to the owner' },
  { kind: 'assistant', id: 'a2', at: Date.now() - 19 * 60_000, text: REPLY },
  {
    kind: 'user',
    id: 'u3',
    at: Date.now() - 5 * 60_000,
    text: 'Can we also bump the replica count in us-east?',
    author: { kind: 'guest', guest: 'g_ana00001', name: 'Ana' },
    files: [],
  },
  { kind: 'assistant', id: 'a3', at: Date.now() - 4 * 60_000, text: 'That changes production, so the owner has to approve it. I asked:' },
  { kind: 'placeholder', what: 'app', call_id: 'c4' },
]

const HISTORY_TRIP: GuestEntry[] = [
  { kind: 'user', id: 't1', at: Date.now() - 30 * 60_000, text: 'Ana and Bo will join this chat to plan our Lisbon weekend. Keep it to public transport.', author: { kind: 'owner' }, files: [] },
  { kind: 'assistant', id: 't2', at: Date.now() - 29 * 60_000, text: 'Sounds good. I will keep suggestions walkable or on the metro and tram 28.' },
]

function presence(share: Share) {
  const viewers = [...sockets]
    .filter((w) => w.data.share === share.id)
    .map((w) => ({ guest: w.data.guest!, name: w.data.name!, me: false }))
  const uniq = [...new Map(viewers.map((v) => [v.guest, v])).values()]
  for (const w of sockets) {
    if (w.data.share !== share.id) continue
    send(w, { t: 'presence', count: uniq.length + 1, viewers: [...uniq.map((v) => ({ ...v, me: v.guest === w.data.guest })), { guest: 'g_bo000002', name: 'Bo', me: false }] })
  }
}

function broadcast(share: Share, ev: GuestEvent) {
  seq += 1
  for (const w of sockets) if (w.data.share === share.id) send(w, { t: 'event', seq, ev })
}

function sleep(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>()
  setTimeout(resolve, ms)
  return promise
}

async function liveTurn(share: Share, question?: { id: string; text: string; guest: string; name: string }) {
  if (question) {
    broadcast(share, { kind: 'user', id: `u_${question.id}`, at: Date.now(), text: question.text, author: { kind: 'guest', guest: question.guest, name: question.name }, files: [] })
  }
  broadcast(share, { kind: 'turn_started', author: question ? { kind: 'guest', guest: question.guest, name: question.name } : { kind: 'owner' } })
  broadcast(share, { kind: 'status', status: 'thinking' })
  await sleep(600)
  const text = question
    ? `Good question, ${question.name}. Here is a quick plan:\n\n1. **Day 1** – Alfama and the castle\n2. **Day 2** – Belém, then sunset at the miradouro\n3. **Day 3** – a day trip to Sintra\n\nWant me to price trains to Sintra?`
    : 'Rechecked the metrics: still green. I will stop watching now.'
  const id = `a_${rand().slice(0, 6)}`
  for (let i = 12; i < text.length + 12; i += 12) {
    broadcast(share, { kind: 'assistant_text', id, text: text.slice(0, i) })
    await sleep(100)
  }
  broadcast(share, { kind: 'turn_finished' })
}

Bun.serve({
  port,
  async fetch(req, server) {
    const url = new URL(req.url)
    if (url.pathname === '/c/' && req.method === 'GET')
      return new Response(html, {
        headers: { 'content-type': 'text/html; charset=utf-8', 'content-security-policy': CSP, 'referrer-policy': 'no-referrer', 'cache-control': 'no-store' },
      })
    if (url.pathname === '/c/ws') return server.upgrade(req, { data: {} }) ? undefined : new Response('upgrade required', { status: 426 })
    if (url.pathname === '/c/api/open' && req.method === 'POST') {
      const { token } = (await req.json()) as { token: string }
      const s = SHARES[token]
      if (!s?.live) return json({ error: 'gone' }, 404)
      // As the chat host: a share with a key says nothing about the chat before the key (T1).
      const open: OpenOk = s.key ? { key: true, mode: s.mode } : { share: s.id, mode: s.mode, key: false, title: s.title, expires_ms: expires }
      return json(open)
    }
    if (url.pathname === '/c/api/join' && req.method === 'POST') {
      const { token, key, name } = (await req.json()) as { token: string; key: string | null; name: string }
      const s = SHARES[token]
      if (!s?.live) return json({ error: 'gone' }, 404)
      if (s.key) {
        const tries = badTries.get(s.id) ?? 0
        if (tries >= 5) return json({ error: 'locked', retry_ms: HOUR }, 429)
        if ((key ?? '').toUpperCase().replace(/[^A-Z0-9]/g, '') !== s.key) {
          badTries.set(s.id, tries + 1)
          return tries + 1 >= 5 ? json({ error: 'locked', retry_ms: HOUR }, 429) : json({ error: 'bad_key', left: 5 - tries - 1 }, 401)
        }
      }
      const grant = rand() + rand().slice(0, 11)
      const guest = `g_${rand().slice(0, 8)}`
      grants.set(grant, { share: s, guest, name })
      return json({ grant, guest, expires_ms: expires })
    }
    if (url.pathname === '/mock/revoke' && req.method === 'POST') {
      for (const s of Object.values(SHARES)) s.live = false
      for (const w of sockets) {
        send(w, { t: 'closed', reason: 'revoked' })
        w.close(4001, 'revoked')
      }
      return json({ ok: true })
    }
    if (url.pathname === '/mock/turn' && req.method === 'POST') {
      for (const s of Object.values(SHARES)) void liveTurn(s)
      return json({ ok: true })
    }
    return new Response('not found', { status: 404 })
  },
  websocket: {
    open() {},
    message(ws, msg) {
      if (typeof msg !== 'string') return ws.close(1003)
      const f = JSON.parse(msg) as ClientFrame
      if (!ws.data.grant) {
        if (f.t !== 'hello') return ws.close(4401, 'hello')
        const g = grants.get(f.grant)
        if (!g || !g.share.live) return ws.close(4401, 'hello')
        Object.assign(ws.data, { grant: f.grant, guest: g.guest, name: g.name, share: g.share.id })
        sockets.add(ws)
        send(ws, { t: 'welcome', guest: g.guest, mode: g.share.mode, title: g.share.title, expires_ms: expires, running: false, seq, viewers: 2 })
        presence(g.share)
        if (g.share.mode === 'observe') {
          // A live approval wait, as a guest sees one: the owner decides, the guest waits.
          setTimeout(() => broadcast(g.share, { kind: 'approval_wait', call_id: 'c5', tool: 'k8s_scale' }), 300)
        }
        return
      }
      const g = grants.get(ws.data.grant)!
      switch (f.t) {
        case 'ping':
          return send(ws, { t: 'pong' })
        case 'history':
          return f.before === null
            ? send(ws, { t: 'history', entries: g.share.mode === 'observe' ? HISTORY_NEWEST : HISTORY_TRIP, before: g.share.mode === 'observe' ? 'p1' : null })
            : send(ws, { t: 'history', entries: HISTORY_OLDER, before: null })
        case 'send':
          if (g.share.mode !== 'interact') return send(ws, { t: 'error', code: 'not_allowed', msg: 'view only' })
          send(ws, { t: 'sent', id: f.id, state: 'queued', reason: null })
          setTimeout(() => send(ws, { t: 'sent', id: f.id, state: 'started', reason: null }), 200)
          void liveTurn(g.share, { id: f.id, text: f.text, guest: g.guest, name: g.name })
          return
        case 'name':
          g.name = f.name
          ws.data.name = f.name
          return presence(g.share)
        default:
          return send(ws, { t: 'error', code: 'bad_frame', msg: 'unknown frame' })
      }
    },
    close(ws) {
      sockets.delete(ws)
    },
  },
})

console.log(`chat-guest mock on http://localhost:${port}/c/ serving ${page}`)
