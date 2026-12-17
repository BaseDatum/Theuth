// 251 owner UI screenshots of `fixture.html`: every state at desktop 1280×800 and phone 390×844 (mobile emulation),
// light and dark, @2x, into /tmp/chatshare-owner-<state>-<desktop|phone>-<theme>.png. Headless Chrome over the
// DevTools protocol with Bun's own WebSocket (the `scripts/cloud-fixture-shots.ts` approach: headless windows cannot
// go narrower than ~500 px, so the viewport is emulated). Targets a running vite, or starts one for the run.
//
//   bun src/components/chatshare/dev/shots.mjs [--ui http://127.0.0.1:1461] [--only form,result] [--chrome <binary>]

import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

const flag = (name) => {
  const i = process.argv.indexOf(name)
  return i > 0 ? process.argv[i + 1] : undefined
}
const UI = flag('--ui') ?? 'http://127.0.0.1:1461'
const CHROME = flag('--chrome') ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
const STATES = flag('--only')?.split(',') ?? ['form', 'interact', 'result', 'refused', 'chat', 'settings']
const PAGE = '/src/components/chatshare/dev/fixture.html'

async function up(url) {
  try {
    return (await fetch(url, { signal: AbortSignal.timeout(1500) })).ok
  } catch {
    return false
  }
}

async function ensureVite() {
  if (await up(`${UI}${PAGE}`)) return null
  const port = new URL(UI).port
  const vite = Bun.spawn(['bunx', 'vite', '--port', port, '--strictPort', '--host', '127.0.0.1'], { cwd: resolve(import.meta.dir, '../../../..'), stdout: 'ignore', stderr: 'inherit' })
  for (let i = 0; i < 120; i++) {
    if (await up(`${UI}${PAGE}`)) return () => vite.kill()
    await Bun.sleep(500)
  }
  vite.kill()
  throw new Error(`vite did not come up on ${UI}`)
}

async function cdp(wsUrl) {
  const ws = new WebSocket(wsUrl)
  const opened = Promise.withResolvers()
  ws.onopen = () => opened.resolve()
  ws.onerror = (e) => opened.reject(e)
  await opened.promise
  let id = 0
  const waiting = new Map()
  const events = []
  ws.onmessage = (m) => {
    const f = JSON.parse(String(m.data))
    if (f.id !== undefined) {
      const w = waiting.get(f.id)
      waiting.delete(f.id)
      f.error ? w?.fail(new Error(f.error.message)) : w?.ok(f.result)
    } else if (f.method) for (const cb of events) cb(f)
  }
  return {
    send(method, params = {}) {
      const n = ++id
      const reply = Promise.withResolvers()
      waiting.set(n, { ok: reply.resolve, fail: reply.reject })
      ws.send(JSON.stringify({ id: n, method, params }))
      return reply.promise
    },
    on: (cb) => events.push(cb),
    close: () => ws.close(),
  }
}

async function launch() {
  const profile = await mkdtemp(join(tmpdir(), 'chatshare-shot-'))
  const proc = Bun.spawn([CHROME, '--headless=new', '--disable-gpu', '--hide-scrollbars', '--no-first-run', '--no-default-browser-check', `--user-data-dir=${profile}`, '--remote-debugging-port=0', 'about:blank'], { stdout: 'ignore', stderr: 'ignore' })
  for (let i = 0; i < 100; i++) {
    const port = await readFile(join(profile, 'DevToolsActivePort'), 'utf8').then((s) => Number(s.split('\n')[0]), () => 0)
    if (port) return { port, stop: async () => (proc.kill(), await proc.exited, await rm(profile, { recursive: true, force: true })) }
    await Bun.sleep(100)
  }
  proc.kill()
  throw new Error('chrome did not open its DevTools port')
}

async function shot(port, state, phone, dark) {
  const [width, height] = phone ? [390, 844] : [1280, 800]
  const target = await (await fetch(`http://127.0.0.1:${port}/json/new?about:blank`, { method: 'PUT' })).json()
  const page = await cdp(target.webSocketDebuggerUrl)
  const errors = []
  page.on(({ method, params }) => {
    if (method === 'Runtime.exceptionThrown') errors.push(JSON.stringify(params).slice(0, 400))
  })
  await page.send('Runtime.enable')
  await page.send('Page.enable')
  await page.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 2, mobile: phone })
  if (phone) await page.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 })
  await page.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: dark ? 'dark' : 'light' }, { name: 'prefers-reduced-motion', value: 'reduce' }] })
  await page.send('Page.navigate', { url: `${UI}${PAGE}?state=${state}${dark ? '&theme=dark' : ''}` })
  for (let i = 0; i < 100; i++) {
    const r = await page.send('Runtime.evaluate', { expression: "document.querySelector('#root')?.childElementCount > 0 && document.fonts.status === 'loaded'", returnByValue: true })
    if (r.result.value) break
    await Bun.sleep(100)
  }
  await Bun.sleep(1500)
  const { data } = await page.send('Page.captureScreenshot', { format: 'png' })
  const file = `/tmp/chatshare-owner-${state}-${phone ? 'phone' : 'desktop'}-${dark ? 'dark' : 'light'}.png`
  await writeFile(file, Buffer.from(data, 'base64'))
  page.close()
  await fetch(`http://127.0.0.1:${port}/json/close/${target.id}`)
  if (errors.length) console.error(`${state}: ${errors.join('\n')}`)
  return file
}

const stopVite = await ensureVite()
const chrome = await launch()
try {
  // One at a time: a background tab does not paint, so its screenshot never resolves.
  for (const s of STATES) for (const phone of [false, true]) for (const dark of [false, true]) console.log(await shot(chrome.port, s, phone, dark))
} finally {
  await chrome.stop()
  stopVite?.()
}
