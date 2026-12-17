// Design 251 §3/§6 T5, T7: the page flow with a mocked engine — the link token (and the access key) travel only in the
// JSON bodies of POST /c/api/open and /c/api/join, the grant only in the WebSocket hello, the grant lives in
// sessionStorage, and the fragment leaves the address bar once a grant exists. Also: observe mode renders no composer.
import { ORIGIN, window } from './dom'
import { setTimeout as sleep } from 'node:timers/promises'
import { act, createElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { GuestChatApp } from '../GuestChatApp'
import type { ServerFrame } from '../types'

const TOKEN = 'TkN_0123456789abcdefXY' // 22 chars, base64url: what `tokenFromHash` accepts
const GRANT = 'GRANT-zq8x7w6v5u4t3s2r1'
const KEY = 'ABCDEFGH'
const KEY_SHOWN = 'ABCD-EFGH'

type Call = { url: string; init: RequestInit }
let calls: Call[] = []
let openBody: Record<string, unknown> = {}

class FakeWS {
  static all: FakeWS[] = []
  readyState = 0
  sent: string[] = []
  onopen: (() => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: { code: number }) => void) | null = null
  onerror: (() => void) | null = null
  constructor(readonly url: string, readonly protocols?: unknown) {
    FakeWS.all.push(this)
    queueMicrotask(() => {
      this.readyState = 1
      this.onopen?.()
    })
  }
  send(data: string) {
    this.sent.push(data)
  }
  close() {
    this.readyState = 3
  }
  server(f: ServerFrame) {
    this.onmessage?.({ data: JSON.stringify(f) })
  }
}

const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } })

function mockEngine(over: { key?: boolean; mode?: 'observe' | 'interact' } = {}) {
  openBody = { share: 'sh_1', mode: over.mode ?? 'interact', key: over.key ?? false, title: 'Plan', expires_ms: Date.now() + 3_600_000 }
  globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init: RequestInit = {}) => {
    const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url
    calls.push({ url, init })
    const path = new URL(url, `${ORIGIN}/c/`).pathname
    if (path === '/c/api/open') return json(200, openBody)
    if (path === '/c/api/join') return json(200, { grant: GRANT, guest: 'g_me', expires_ms: Date.now() + 3_600_000 })
    return json(404, { error: 'gone' })
  }) as typeof fetch
  globalThis.WebSocket = FakeWS as unknown as typeof WebSocket
  window.WebSocket = FakeWS as unknown as typeof WebSocket
}

let root: Root | null = null
let host: HTMLElement

async function flush(n = 6) {
  for (let i = 0; i < n; i++)
    await act(async () => {
      await sleep(0)
    })
}

async function mount() {
  host = document.getElementById('root')!
  root = createRoot(host)
  await act(async () => root!.render(createElement(GuestChatApp)))
  await flush()
}

const button = (label: RegExp) => [...host.querySelectorAll('button')].find((b) => label.test(b.textContent ?? '')) as HTMLButtonElement | undefined

async function click(label: RegExp) {
  const b = button(label)
  expect(b, `button ${label}`).toBeTruthy()
  expect(b!.disabled, `button ${label} disabled`).toBe(false)
  await act(async () => b!.click())
  await flush()
}

async function type(selector: string, value: string) {
  const el = host.querySelector(selector) as HTMLInputElement
  expect(el, selector).toBeTruthy()
  const set = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!
  await act(async () => {
    set.call(el, value)
    el.dispatchEvent(new window.Event('input', { bubbles: true }))
  })
}

/** Welcome the page's socket and let it ask for history. */
async function welcome(mode: 'observe' | 'interact') {
  const ws = FakeWS.all.at(-1)!
  expect(ws, 'a WebSocket was opened').toBeTruthy()
  await act(async () => ws.server({ t: 'welcome', guest: 'g_me', mode, title: 'Plan', expires_ms: Date.now() + 3_600_000, running: false, seq: 3, viewers: 1 }))
  await act(async () => ws.server({ t: 'history', entries: [], before: null }))
  await flush()
}

const storageDump = (s: Storage) => {
  const out: string[] = []
  for (let i = 0; i < s.length; i++) {
    const k = s.key(i)!
    out.push(k, s.getItem(k) ?? '')
  }
  return out.join('\n')
}

/** Every place a secret could escape the JSON bodies: request URLs and headers, socket URLs and frames, the address
 * bar, both storages, the referrer and the rendered page. */
function leaks(secret: string): string[] {
  const out: string[] = []
  for (const c of calls) {
    if (c.url.includes(secret)) out.push(`fetch url ${c.url}`)
    for (const [k, v] of new Headers(c.init.headers ?? {})) if (k.includes(secret) || v.includes(secret)) out.push(`fetch header ${k}`)
  }
  for (const ws of FakeWS.all) {
    if (ws.url.includes(secret)) out.push(`ws url ${ws.url}`)
    if (JSON.stringify(ws.protocols ?? '').includes(secret)) out.push('ws protocols')
    for (const f of ws.sent) if (f.includes(secret)) out.push(`ws frame ${f}`)
  }
  if (location.href.includes(secret)) out.push(`location ${location.href}`)
  if (storageDump(localStorage).includes(secret)) out.push('localStorage')
  if (storageDump(sessionStorage).includes(secret)) out.push('sessionStorage')
  if (document.referrer.includes(secret)) out.push('referrer')
  if (document.documentElement.outerHTML.includes(secret)) out.push('DOM')
  return out
}

beforeEach(() => {
  calls = []
  FakeWS.all = []
  localStorage.clear()
  sessionStorage.clear()
  history.replaceState(null, '', '/c/')
  document.title = ''
})

afterEach(async () => {
  await act(async () => root?.unmount())
  root = null
  vi.restoreAllMocks()
})

describe('token_never_leaves_the_fragment', () => {
  test('open → name → join → live: the token rides only in the open/join JSON bodies', async () => {
    localStorage.setItem('theuth.chat-guest.name', 'Ana')
    location.hash = TOKEN
    expect(location.hash).toBe(`#${TOKEN}`)
    const replace = vi.spyOn(window.history, 'replaceState')
    mockEngine()
    await mount()

    expect(calls.map((c) => new URL(c.url, ORIGIN).pathname)).toEqual(['/c/api/open'])
    await click(/join chat/i)
    await welcome('interact')

    const paths = calls.map((c) => new URL(c.url, ORIGIN).pathname)
    expect(paths).toEqual(['/c/api/open', '/c/api/join'])
    // Bodies: exactly where the token belongs.
    const bodies = calls.map((c) => JSON.parse(String(c.init.body)) as Record<string, unknown>)
    expect(bodies[0]).toEqual({ token: TOKEN })
    expect(bodies[1]).toMatchObject({ token: TOKEN, key: null, name: 'Ana' })
    for (const c of calls) {
      expect(c.init.method).toBe('POST')
      expect(c.init.credentials).toBe('omit')
      expect(c.init.referrerPolicy).toBe('no-referrer')
      expect(new URL(c.url, ORIGIN).search).toBe('')
    }

    // The socket: same origin, no token or grant in the URL; the hello carries the grant, not the token.
    expect(FakeWS.all).toHaveLength(1)
    const ws = FakeWS.all[0]!
    expect(ws.url).toBe('wss://chat.sky.example/c/ws')
    expect(ws.url).not.toContain(GRANT)
    const frames = ws.sent.map((f) => JSON.parse(f) as Record<string, unknown>)
    expect(frames[0]).toEqual({ t: 'hello', grant: GRANT, after: null })
    expect(frames.slice(1).every((f) => !JSON.stringify(f).includes(GRANT))).toBe(true)

    // Storage: grant per tab in sessionStorage; nothing secret in localStorage.
    expect(storageDump(sessionStorage)).toContain(GRANT)
    expect(storageDump(localStorage)).not.toContain(GRANT)

    // The fragment left the address bar through replaceState (no new history entry that still holds it).
    expect(replace).toHaveBeenCalled()
    expect(location.hash).toBe('')
    expect(location.pathname).toBe('/c/')

    expect(leaks(TOKEN)).toEqual([])
    // Sanity: the page reached the live chat (interact mode → composer).
    expect(host.querySelector('textarea')).toBeTruthy()
  })

  test('a key-protected share: the key rides only in the join body and is never stored', async () => {
    localStorage.setItem('theuth.chat-guest.name', 'Ana')
    location.hash = TOKEN
    mockEngine({ key: true })
    await mount()

    await type('input#key', KEY_SHOWN)
    await click(/continue/i)
    await click(/join chat/i)
    await welcome('interact')

    const bodies = calls.map((c) => JSON.parse(String(c.init.body)) as Record<string, unknown>)
    expect(bodies[0]).toEqual({ token: TOKEN })
    expect(bodies[1]).toMatchObject({ token: TOKEN, key: KEY_SHOWN })
    expect(leaks(TOKEN)).toEqual([])
    expect(leaks(KEY_SHOWN)).toEqual([])
    expect(leaks(KEY)).toEqual([])
    expect(location.hash).toBe('')
  })

  test('before a grant exists nothing is stored and no socket opens', async () => {
    location.hash = TOKEN
    mockEngine({ key: true })
    await mount()
    expect(FakeWS.all).toHaveLength(0)
    expect(storageDump(sessionStorage)).toBe('')
    expect(storageDump(localStorage)).not.toContain(TOKEN)
  })

  test('reopening the link in a tab that holds a grant reuses it and still drops the fragment', async () => {
    sessionStorage.setItem(
      'theuth.chat-guest.grant',
      JSON.stringify({ share: 'sh_1', grant: GRANT, guest: 'g_me', name: 'Ana', mode: 'interact', title: 'Plan', key: false }),
    )
    location.hash = TOKEN
    mockEngine()
    await mount()
    await welcome('interact')

    expect(calls.map((c) => new URL(c.url, ORIGIN).pathname)).toEqual(['/c/api/open'])
    expect(location.hash).toBe('')
    expect(JSON.parse(FakeWS.all[0]!.sent[0]!)).toEqual({ t: 'hello', grant: GRANT, after: null })
    expect(leaks(TOKEN)).toEqual([])
  })

  test('a share whose grant is lost re-joins from the in-memory token, not from storage or the URL', async () => {
    localStorage.setItem('theuth.chat-guest.name', 'Ana')
    location.hash = TOKEN
    mockEngine()
    await mount()
    await click(/join chat/i)
    expect(location.hash).toBe('')

    // Engine restart: the hello is refused before any welcome (4401) → the page joins again.
    const ws = FakeWS.all.at(-1)!
    expect(JSON.parse(ws.sent[0]!)).toEqual({ t: 'hello', grant: GRANT, after: null })
    await act(async () => ws.onclose?.({ code: 4401 }))
    await flush()
    expect(new URL(calls.at(-1)!.url, ORIGIN).pathname).toBe('/c/api/open')
    expect(JSON.parse(String(calls.at(-1)!.init.body))).toEqual({ token: TOKEN })
    expect(leaks(TOKEN)).toEqual([])
  })
})

describe('observe mode', () => {
  const stored = (mode: 'observe' | 'interact') =>
    sessionStorage.setItem('theuth.chat-guest.grant', JSON.stringify({ share: 'sh_1', grant: GRANT, guest: 'g_me', name: 'Ana', mode, title: 'Plan', key: false }))

  test('welcome.mode observe renders no composer, no textarea and no send control', async () => {
    stored('observe')
    mockEngine({ mode: 'observe' })
    await mount()
    await welcome('observe')
    expect(host.querySelector('textarea')).toBeNull()
    expect(host.querySelector('[aria-label="Message"], [aria-label="Send"], [contenteditable="true"]')).toBeNull()
    expect(host.textContent).toMatch(/view only/i)
  })

  test('the engine’s welcome wins over a stale interact grant in storage', async () => {
    stored('interact')
    mockEngine({ mode: 'observe' })
    await mount()
    await welcome('observe')
    expect(host.querySelector('textarea')).toBeNull()
    expect(host.querySelector('[aria-label="Send"]')).toBeNull()
  })

  test('control: interact mode does render the composer', async () => {
    stored('interact')
    mockEngine()
    await mount()
    await welcome('interact')
    expect(host.querySelector('textarea')).toBeTruthy()
  })
})
