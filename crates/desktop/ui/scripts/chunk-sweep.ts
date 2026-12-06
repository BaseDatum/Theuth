// Release gate for chunk-order crashes (BaseDatum/Theuth#22: "w is not a function", React #130).
//   bun scripts/chunk-sweep.ts [--dist <dir>] [--build] [--chrome <path>] [--json <file>] [--jobs N] [--all]
// Builds the UI (or sweeps an existing --dist), serves it on 127.0.0.1, then opens a FRESH Chrome page per lazy chunk
// and `import()`s that one chunk alone. One shared page would mask the bug: the first import initialises the vendor
// cycle for every later one. Only index-*.js ending in "#root missing" is expected (the sweep page has no #root).
// Every chunk of TINY_CHUNK_BYTES or more is imported (same import list does not mean same module-level code); only tiny
// leaf chunks (Lucide icons, small data/language chunks) sharing an ordered static import list collapse to one (--all: every chunk).
// Drives headless Chrome over the DevTools protocol (WebSocket); no npm dependency.
// Exit 0 all chunks import, 1 chunk failures, 2 infrastructure (no Chrome, build failed, zero chunks).

import { type ChildProcess, spawn, spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { type Server, createServer } from 'node:http'
import type { AddressInfo } from 'node:net'
import { tmpdir } from 'node:os'
import { dirname, extname, join, normalize, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  CHUNK_TIMEOUT_MS,
  type ChunkResult,
  EXIT_INFRA,
  type SweepOutcome,
  TINY_CHUNK_BYTES,
  discoverChunks,
  isTinyChunk,
  selectRepresentatives,
  exitCodeFor,
  failures,
  formatReport,
  groupFailures,
} from './chunk-sweep-lib'

const UI_DIR = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const SWEEP_PAGE = '/__sweep.html'

class InfraError extends Error {}

const args = process.argv.slice(2)
const flag = (name: string) => {
  const i = args.indexOf(name)
  return i < 0 ? undefined : args[i + 1]
}
const has = (name: string) => args.includes(name)

// ── static server ───────────────────────────────────────────────────────────────────────────────

const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.wasm': 'application/wasm',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.map': 'application/json; charset=utf-8',
}

function serve(dist: string): Promise<{ server: Server; origin: string }> {
  const root = resolve(dist)
  const server = createServer((req, res) => {
    const path = decodeURIComponent((req.url ?? '/').split('?')[0] ?? '/')
    if (path === SWEEP_PAGE) {
      res.writeHead(200, { 'content-type': MIME['.html'] })
      res.end('<!doctype html><title>chunk-sweep</title>')
      return
    }
    const file = normalize(join(root, path))
    const inside = file === root || file.startsWith(root + sep)
    const isFile = inside && existsSync(file) && statSync(file).isFile()
    // SPA fallback for routes only; a missing asset is a 404, not an HTML body under a JS URL.
    const target = isFile ? file : inside && extname(path) === '' ? join(root, 'index.html') : null
    if (!target || !existsSync(target)) {
      res.writeHead(404).end('not found')
      return
    }
    res.writeHead(200, { 'content-type': MIME[extname(target)] ?? 'application/octet-stream', 'cache-control': 'no-store' })
    res.end(readFileSync(target))
  })
  return new Promise((ok, fail) => {
    server.once('error', fail)
    server.listen(0, '127.0.0.1', () => ok({ server, origin: `http://127.0.0.1:${(server.address() as AddressInfo).port}` }))
  })
}

// ── Chrome ──────────────────────────────────────────────────────────────────────────────────────

function findChrome(): string {
  const which = (name: string): string | null => {
    const r = spawnSync('which', [name], { encoding: 'utf8' })
    return r.status === 0 ? r.stdout.trim() || null : null
  }
  const explicit = flag('--chrome') ?? process.env.CHROME_BIN
  if (explicit) {
    if (!existsSync(explicit)) throw new InfraError(`Chrome not found at ${explicit} (--chrome / $CHROME_BIN)`)
    return explicit
  }
  const fixed = ['/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', '/Applications/Chromium.app/Contents/MacOS/Chromium']
  for (const p of fixed) if (existsSync(p)) return p
  for (const n of ['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser']) {
    const p = which(n)
    if (p) return p
  }
  throw new InfraError('no Chrome/Chromium found: pass --chrome <path>, set $CHROME_BIN, or install google-chrome')
}

type Pending = { resolve: (v: Record<string, unknown>) => void; reject: (e: Error) => void }

/** Minimal DevTools-protocol client over the browser websocket (flat sessions). */
class Cdp {
  private id = 0
  private pending = new Map<number, Pending>()
  private waiters: { method: string; sessionId: string | undefined; resolve: () => void }[] = []

  private constructor(private ws: WebSocket) {
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as { id?: number; result?: Record<string, unknown>; error?: { message: string }; method?: string; sessionId?: string }
      if (msg.id !== undefined) {
        const p = this.pending.get(msg.id)
        this.pending.delete(msg.id)
        if (msg.error) p?.reject(new Error(msg.error.message))
        else p?.resolve(msg.result ?? {})
      } else if (msg.method) {
        this.waiters = this.waiters.filter((w) => {
          const hit = w.method === msg.method && w.sessionId === msg.sessionId
          if (hit) w.resolve()
          return !hit
        })
      }
    })
    ws.addEventListener('close', () => {
      for (const p of this.pending.values()) p.reject(new Error('DevTools connection closed'))
      this.pending.clear()
    })
  }

  static connect(url: string): Promise<Cdp> {
    return new Promise((ok, fail) => {
      const ws = new WebSocket(url)
      ws.addEventListener('open', () => ok(new Cdp(ws)), { once: true })
      ws.addEventListener('error', () => fail(new Error(`cannot connect to ${url}`)), { once: true })
    })
  }

  send(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<Record<string, unknown>> {
    const id = ++this.id
    return new Promise((resolveFn, reject) => {
      this.pending.set(id, { resolve: resolveFn, reject })
      this.ws.send(JSON.stringify({ id, method, params, sessionId }))
    })
  }

  /** Resolves on the next `method` event of this session. Register BEFORE the action that triggers it. */
  once(method: string, sessionId: string): Promise<void> {
    const { promise, resolve } = Promise.withResolvers<void>()
    this.waiters.push({ method, sessionId, resolve })
    return promise
  }

  close(): void {
    this.ws.close()
  }
}

type Chrome = { proc: ChildProcess; cdp: Cdp; version: string }

async function launchChrome(chrome: string, profile: string): Promise<Chrome> {
  const proc = spawn(
    chrome,
    ['--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`, '--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-extensions', 'about:blank'],
    { stdio: 'ignore' },
  )
  let exited = false
  proc.once('exit', () => {
    exited = true
  })
  proc.once('error', () => {
    exited = true
  })
  // Chrome writes "<port>\n<browser ws path>" here once the debugger listens.
  const portFile = join(profile, 'DevToolsActivePort')
  const deadline = Date.now() + 30_000
  while (!existsSync(portFile) || readFileSync(portFile, 'utf8').split('\n').length < 2) {
    if (exited) throw new InfraError(`Chrome exited before the debugger came up (${chrome})`)
    if (Date.now() > deadline) {
      proc.kill()
      throw new InfraError('timed out waiting for Chrome DevTools endpoint')
    }
    await new Promise((r) => setTimeout(r, 100))
  }
  const [port, path] = readFileSync(portFile, 'utf8').trim().split('\n')
  const cdp = await Cdp.connect(`ws://127.0.0.1:${port}${path}`).catch((e: Error) => {
    proc.kill()
    throw new InfraError(e.message)
  })
  const v = await cdp.send('Browser.getVersion')
  return { proc, cdp, version: String(v.product ?? 'unknown') }
}

// ── sweep ───────────────────────────────────────────────────────────────────────────────────────

type PageOutcome = { ok: boolean; message?: string; stack?: string }

/** One chunk in a brand-new page: nothing else has run in its module graph. */
async function importInFreshPage(cdp: Cdp, origin: string, chunk: string): Promise<ChunkResult> {
  const { targetId } = (await cdp.send('Target.createTarget', { url: 'about:blank' })) as { targetId: string }
  try {
    const { sessionId } = (await cdp.send('Target.attachToTarget', { targetId, flatten: true })) as { sessionId: string }
    await cdp.send('Page.enable', {}, sessionId)
    const loaded = cdp.once('Page.loadEventFired', sessionId)
    const nav = await cdp.send('Page.navigate', { url: origin + SWEEP_PAGE }, sessionId)
    if (nav.errorText) throw new InfraError(`sweep page navigation failed: ${String(nav.errorText)}`)
    await loaded
    const expression = `import(${JSON.stringify(`${origin}/${chunk}`)}).then(
      () => ({ ok: true }),
      (e) => ({ ok: false, message: String((e && e.message) || e), stack: String((e && e.stack) || '') }),
    )`
    const { promise: timeout, resolve: onTimeout } = Promise.withResolvers<'timeout'>()
    const timer = setTimeout(() => onTimeout('timeout'), CHUNK_TIMEOUT_MS)
    const evaluated = cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, sessionId)
    const res = await Promise.race([evaluated, timeout]).finally(() => clearTimeout(timer))
    if (res === 'timeout') return { chunk, ok: false, message: `timeout: import() did not settle within ${CHUNK_TIMEOUT_MS / 1000}s` }
    const details = res.exceptionDetails as { text?: string; exception?: { description?: string } } | undefined
    if (details) return { chunk, ok: false, message: details.exception?.description ?? details.text ?? 'evaluate failed' }
    const value = (res.result as { value?: PageOutcome }).value
    if (!value) return { chunk, ok: false, message: 'evaluate returned no value' }
    const strip = (s: string | undefined) => s?.replaceAll(origin, '')
    return { chunk, ok: value.ok, message: value.message, stack: strip(value.stack) }
  } finally {
    await cdp.send('Target.closeTarget', { targetId }).catch(() => {})
  }
}

async function sweep(cdp: Cdp, origin: string, chunks: string[], jobs: number): Promise<ChunkResult[]> {
  const results: ChunkResult[] = new Array(chunks.length)
  let next = 0
  const worker = async (): Promise<void> => {
    for (let i = next++; i < chunks.length; i = next++) {
      const chunk = chunks[i] as string
      // A timeout can be a stalled page on a loaded machine; only a chunk that never settles in 3 fresh pages fails.
      let r = await importInFreshPage(cdp, origin, chunk)
      for (let attempt = 1; attempt < 3 && r.message?.startsWith('timeout'); attempt++) r = await importInFreshPage(cdp, origin, chunk)
      results[i] = r
      if (!results[i]?.ok) process.stderr.write(`  ${chunk}: ${results[i]?.message?.slice(0, 100)}\n`)
    }
  }
  await Promise.all(Array.from({ length: Math.max(1, Math.min(jobs, chunks.length)) }, worker))
  return results
}

function build(outDir: string): void {
  console.log(`chunk-sweep: building UI -> ${outDir}`)
  const r = spawnSync('bunx', ['vite', 'build', '--outDir', outDir, '--emptyOutDir'], { cwd: UI_DIR, stdio: 'inherit' })
  if (r.error || r.status !== 0) throw new InfraError(`vite build failed (${r.error?.message ?? `exit ${r.status}`})`)
}

async function main(): Promise<number> {
  const scratch = mkdtempSync(join(tmpdir(), 'chunk-sweep-'))
  let server: Server | undefined
  let chrome: Chrome | undefined
  let outcome: SweepOutcome = { total: 0, results: [] }
  let chromeVersion = ''
  let dist = flag('--dist')
  const t0 = Date.now()
  try {
    if (!dist || has('--build')) {
      dist = resolve(dist ?? join(scratch, 'dist'))
      build(dist)
    }
    dist = resolve(dist)
    const discovered = discoverChunks(dist)
    if (discovered.length === 0) throw new InfraError(`no assets/**/*.js chunks found in ${dist}`)
    const all = has('--all')
    const chunks = all ? discovered : selectRepresentatives(dist, discovered)
    const root = dist
    const tiny = { total: discovered.filter((c) => isTinyChunk(root, c)).length, kept: chunks.filter((c) => isTinyChunk(root, c)).length }
    console.log(
      `chunk-sweep: ${discovered.length} chunks in ${dist}, importing ${chunks.length}${all ? ' (--all)' : ` (every chunk >= ${TINY_CHUNK_BYTES} B; ${tiny.total} tiny leaf chunks collapsed to ${tiny.kept})`}`,
    )
    outcome = { total: chunks.length, discovered: discovered.length, ...(all ? {} : { tiny }), results: [] }

    const exe = findChrome()
    const profile = join(scratch, 'profile')
    mkdirSync(profile, { recursive: true })
    chrome = await launchChrome(exe, profile)
    chromeVersion = chrome.version
    console.log(`chunk-sweep: ${chromeVersion} (${exe})`)
    const served = await serve(dist)
    server = served.server
    const jobs = Number(flag('--jobs') ?? 4)
    outcome.results = await sweep(chrome.cdp, served.origin, chunks, Number.isFinite(jobs) && jobs > 0 ? jobs : 4)
  } catch (e) {
    outcome = { ...outcome, infraError: e instanceof Error ? e.message : String(e) }
  } finally {
    chrome?.cdp.close()
    chrome?.proc.kill()
    server?.close()
    rmSync(scratch, { recursive: true, force: true })
  }

  const code = exitCodeFor(outcome)
  console.log(`\n${formatReport(outcome)}`)
  console.log(`chunk-sweep: ${((Date.now() - t0) / 1000).toFixed(1)}s, exit ${code}`)
  const json = flag('--json')
  if (json) {
    writeFileSync(
      json,
      `${JSON.stringify({ exit: code, chrome: chromeVersion, dist, total: outcome.total, discovered: outcome.discovered ?? null, failed: failures(outcome.results).length, infraError: outcome.infraError ?? null, groups: groupFailures(outcome.results), results: outcome.results }, null, 2)}\n`,
    )
  }
  return code
}

main().then(
  (code) => process.exit(code),
  (e) => {
    console.error(`chunk-sweep: ${e instanceof Error ? e.stack : String(e)}`)
    process.exit(EXIT_INFRA)
  },
)
