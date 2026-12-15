// Headless Chromium CDP benchmark for `src/dev/whiteboard-stress-fixture.html`.
// Measures mount-to-interactive plus all 6 scripted scenarios with live agent updates (200 ms) ON:
//   pan, zoom, drag-card, drag-frame-30, type-note, draw-ink
// Usage:
//   cd crates/desktop/ui && bun scripts/wb-perf-bench.ts [--port 1479] [--json out.json]
import { existsSync } from 'node:fs'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { homedir, tmpdir } from 'node:os'
import { join, resolve } from 'node:path'

const flag = (name: string) => {
  const i = process.argv.indexOf(name)
  return i > 0 ? process.argv[i + 1] : undefined
}

const PORT = Number(flag('--port') ?? '1479')
const UI = `http://127.0.0.1:${PORT}`
const JSON_OUT = flag('--json')

function findChromium(): { bin: string; extraArgs: string[] } {
  const custom = flag('--chrome')
  if (custom && existsSync(custom)) return { bin: custom, extraArgs: [] }
  const chromeApp = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
  if (existsSync(chromeApp)) return { bin: chromeApp, extraArgs: [] }
  const pwCandidates = [
    join(homedir(), 'Library/Caches/ms-playwright/chromium-1254/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'),
    join(homedir(), 'Library/Caches/ms-playwright/chromium-1254/chrome-mac/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing'),
  ]
  for (const p of pwCandidates) if (existsSync(p)) return { bin: p, extraArgs: ['--disable-gpu'] }
  throw new Error('No Chromium/Chrome binary found')
}

async function up(url: string): Promise<boolean> {
  try {
    return (await fetch(url, { signal: AbortSignal.timeout(1500) })).ok
  } catch {
    return false
  }
}

async function ensureVite(): Promise<(() => void) | null> {
  const probe = `${UI}/src/dev/whiteboard-stress-fixture.html`
  if (await up(probe)) return null
  const vite = Bun.spawn(['bunx', 'vite', '--port', String(PORT), '--strictPort', '--host', '127.0.0.1'], {
    cwd: resolve(import.meta.dir, '..'),
    stdout: 'ignore',
    stderr: 'inherit',
  })
  for (let i = 0; i < 60; i++) {
    if (await up(probe)) return () => vite.kill()
    await Bun.sleep(500)
  }
  vite.kill()
  throw new Error(`vite did not start on ${UI}`)
}

type CdpClient = {
  send<T = unknown>(method: string, params?: Record<string, unknown>): Promise<T>
  on(cb: (m: { method: string; params: unknown }) => void): void
  close(): void
}

async function cdp(wsUrl: string): Promise<CdpClient> {
  const ws = new WebSocket(wsUrl)
  const opened = Promise.withResolvers<void>()
  ws.onopen = () => opened.resolve()
  ws.onerror = (e) => opened.reject(e)
  await opened.promise
  let id = 0
  const waiting = new Map<number, { ok: (v: unknown) => void; fail: (e: Error) => void }>()
  const events: ((m: { method: string; params: unknown }) => void)[] = []
  ws.onmessage = (m) => {
    const f = JSON.parse(String(m.data)) as { id?: number; result?: unknown; error?: { message: string }; method?: string; params?: unknown }
    if (f.id !== undefined) {
      const w = waiting.get(f.id)
      waiting.delete(f.id)
      f.error ? w?.fail(new Error(f.error.message)) : w?.ok(f.result)
    } else if (f.method) {
      for (const cb of events) cb({ method: f.method, params: f.params })
    }
  }
  return {
    send: <T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> => {
      const n = ++id
      const reply = Promise.withResolvers<T>()
      const timeoutMs = method === 'Page.navigate' ? 45_000 : 15_000
      const timer = setTimeout(() => {
        if (waiting.delete(n)) reply.reject(new Error(`CDP timeout on ${method}`))
      }, timeoutMs)
      waiting.set(n, {
        ok: (v) => {
          clearTimeout(timer)
          reply.resolve(v as T)
        },
        fail: (e) => {
          clearTimeout(timer)
          reply.reject(e)
        },
      })
      ws.send(JSON.stringify({ id: n, method, params }))
      return reply.promise
    },
    on: (cb) => events.push(cb),
    close: () => ws.close(),
  }
}

async function launchChrome(bin: string, extraArgs: string[]): Promise<{ port: number; stop: () => Promise<void> }> {
  const profile = await mkdtemp(join(tmpdir(), 'wb-perf-'))
  const proc = Bun.spawn(
    [
      bin,
      '--headless=new',
      ...extraArgs,
      '--hide-scrollbars',
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-background-timer-throttling',
      '--disable-renderer-backgrounding',
      '--disable-backgrounding-occluded-windows',
      `--user-data-dir=${profile}`,
      '--remote-debugging-port=0',
      'about:blank',
    ],
    { stdout: 'ignore', stderr: 'ignore' },
  )
  for (let i = 0; i < 100; i++) {
    const port = await readFile(join(profile, 'DevToolsActivePort'), 'utf8').then((s) => Number(s.split('\n')[0]), () => 0)
    if (port) {
      return {
        port,
        stop: async () => {
          proc.kill()
          await proc.exited
          await rm(profile, { recursive: true, force: true })
        },
      }
    }
    await Bun.sleep(100)
  }
  proc.kill()
  throw new Error('Chromium did not open its DevTools port')
}

async function evalJs<T>(page: CdpClient, expression: string): Promise<T> {
  const r = await page.send<{ result: { value: T }; exceptionDetails?: { text: string; exception?: { description?: string } } }>('Runtime.evaluate', {
    expression,
    returnByValue: true,
    awaitPromise: true,
  })
  if (r.exceptionDetails) {
    throw new Error(`JS error: ${r.exceptionDetails.exception?.description ?? r.exceptionDetails.text}`)
  }
  return r.result.value
}

type PerfMetrics = Record<string, number>
async function getPerfMetrics(page: CdpClient): Promise<PerfMetrics> {
  const { metrics } = await page.send<{ metrics: { name: string; value: number }[] }>('Performance.getMetrics')
  return Object.fromEntries(metrics.map((m) => [m.name, m.value]))
}

type ScenarioResult = {
  name: string
  frames: number
  medianFrameMs: number
  medianFps: number
  p95FrameMs: number
  maxFrameMs: number
  longestTaskMs: number
  longTaskCount: number
  reactCommits: number
  commitsPerFrame: number
  reactTotalMs: number
  scriptMs: number
  layoutMs: number
  recalcStyleMs: number
  layoutCount: number
  recalcStyleCount: number
  typingMedianMs?: number
  typingP95Ms?: number
  typingMaxMs?: number
  verified?: string
}

const percentile = (sorted: number[], p: number): number => {
  if (sorted.length === 0) return 0
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1))
  return sorted[idx]!
}

async function installProbes(page: CdpClient) {
  await evalJs(
    page,
    `(() => {
      window.__wbProbe = {
        running: false,
        rafTimes: [],
        longTasks: [],
        observer: null,
        rafId: 0,
        start() {
          this.rafTimes = [];
          this.longTasks = [];
          this.running = true;
          if (this.observer) try { this.observer.disconnect(); } catch {}
          this.observer = new PerformanceObserver((list) => {
            if (!this.running) return;
            for (const e of list.getEntries()) this.longTasks.push(e.duration);
          });
          this.observer.observe({ type: 'longtask', buffered: false });
          window.__wbStress.resetProfiler();
          const tick = (t) => {
            if (!this.running) return;
            this.rafTimes.push(t);
            this.rafId = requestAnimationFrame(tick);
          };
          this.rafId = requestAnimationFrame(tick);
        },
        stop() {
          this.running = false;
          cancelAnimationFrame(this.rafId);
          if (this.observer) try { this.observer.disconnect(); } catch {}
          const deltas = [];
          for (let i = 1; i < this.rafTimes.length; i++) deltas.push(this.rafTimes[i] - this.rafTimes[i - 1]);
          return {
            deltas,
            longTasks: [...this.longTasks],
            profiler: window.__wbStress.getProfiler(),
          };
        },
      };
    })()`,
  )
}

async function measureScenario(page: CdpClient, name: string, run: () => Promise<{ verified?: string; typingLatencies?: number[] }>): Promise<ScenarioResult> {
  log(`running: ${name}`)
  await Bun.sleep(150)
  const m0 = await getPerfMetrics(page)
  await evalJs(page, `window.__wbProbe.start()`)
  const extra = await run()
  // Let final frame settle
  await Bun.sleep(60)
  const raw = await evalJs<{ deltas: number[]; longTasks: number[]; profiler: { count: number; totalActualMs: number; maxActualMs: number } }>(
    page,
    `window.__wbProbe.stop()`,
  )
  const m1 = await getPerfMetrics(page)

  const sorted = [...raw.deltas].sort((a, b) => a - b)
  const medianFrameMs = percentile(sorted, 50)
  const p95FrameMs = percentile(sorted, 95)
  const maxFrameMs = sorted.at(-1) ?? 0
  const medianFps = medianFrameMs > 0 ? Math.min(120, 1000 / medianFrameMs) : 0
  const longOver50 = raw.longTasks.filter((d) => d > 50)
  const longestTaskMs = raw.longTasks.reduce((m, d) => Math.max(m, d), 0)
  const frames = raw.deltas.length

  const res: ScenarioResult = {
    name,
    frames,
    medianFrameMs: Number(medianFrameMs.toFixed(2)),
    medianFps: Number(medianFps.toFixed(1)),
    p95FrameMs: Number(p95FrameMs.toFixed(2)),
    maxFrameMs: Number(maxFrameMs.toFixed(2)),
    longestTaskMs: Number(longestTaskMs.toFixed(1)),
    longTaskCount: longOver50.length,
    reactCommits: raw.profiler.count,
    commitsPerFrame: frames > 0 ? Number((raw.profiler.count / frames).toFixed(2)) : 0,
    reactTotalMs: Number(raw.profiler.totalActualMs.toFixed(1)),
    scriptMs: Number((((m1.ScriptDuration ?? 0) - (m0.ScriptDuration ?? 0)) * 1000).toFixed(1)),
    layoutMs: Number((((m1.LayoutDuration ?? 0) - (m0.LayoutDuration ?? 0)) * 1000).toFixed(1)),
    recalcStyleMs: Number((((m1.RecalcStyleDuration ?? 0) - (m0.RecalcStyleDuration ?? 0)) * 1000).toFixed(1)),
    layoutCount: Math.round((m1.LayoutCount ?? 0) - (m0.LayoutCount ?? 0)),
    recalcStyleCount: Math.round((m1.RecalcStyleCount ?? 0) - (m0.RecalcStyleCount ?? 0)),
    verified: extra.verified,
  }
  if (extra.typingLatencies && extra.typingLatencies.length > 0) {
    const ts = [...extra.typingLatencies].sort((a, b) => a - b)
    res.typingMedianMs = Number(percentile(ts, 50).toFixed(2))
    res.typingP95Ms = Number(percentile(ts, 95).toFixed(2))
    res.typingMaxMs = Number((ts.at(-1) ?? 0).toFixed(2))
  }
  return res
}

async function mouseMoveSteps(page: CdpClient, x0: number, y0: number, x1: number, y1: number, steps: number, buttons: number, stepMs = 16) {
  for (let i = 1; i <= steps; i++) {
    const t = i / steps
    const x = x0 + (x1 - x0) * t
    const y = y0 + (y1 - y0) * t
    await page.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y, buttons, button: buttons ? 'left' : 'none' })
    await Bun.sleep(stepMs)
  }
}

async function focusAndWait(page: CdpClient, id: string, clearSel = false) {
  // Blur any focused input/textarea so the 'o' keyboard shortcut reaches WhiteboardShell.
  await evalJs(page, `document.activeElement instanceof HTMLElement && document.activeElement.blur()`)
  await page.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'o', code: 'KeyO' })
  await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'o', code: 'KeyO' })
  let clicked = false
  for (let i = 0; i < 20; i++) {
    clicked = await evalJs<boolean>(
      page,
      `(() => {
        const btn = document.querySelector('[data-outline-id="${id}"]');
        if (!btn) return false;
        btn.click();
        return true;
      })()`,
    )
    if (clicked) break
    await Bun.sleep(50)
  }
  if (!clicked) throw new Error(`Outline row not found for ${id}`)
  // Let the 450 ms focus animation finish BEFORE closing the outline so outlineInset adjustment doesn't cancel it.
  await Bun.sleep(550)
  const stillOpen = await evalJs<boolean>(page, `Boolean(document.querySelector('[data-outline-panel]'))`)
  if (stillOpen) {
    await evalJs(
      page,
      `(() => {
        const close = [...document.querySelectorAll('[data-outline-panel] button')].find((b) => b.textContent?.includes('Close outline'));
        close?.click();
      })()`,
    )
  }
  await Bun.sleep(200)
  if (clearSel) {
    await evalJs(page, `document.activeElement instanceof HTMLElement && document.activeElement.blur()`)
    await page.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' })
    await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape' })
    await Bun.sleep(100)
  }
}

const log = (msg: string) => process.stderr.write(`[wb-perf] ${msg}\n`)

const { bin: chromeBin, extraArgs } = findChromium()
log(`using chromium: ${chromeBin} ${extraArgs.join(' ')}`)
const stopVite = await ensureVite()
log(`vite ready at ${UI}`)
const chrome = await launchChrome(chromeBin, extraArgs)
log(`chrome ready on CDP port ${chrome.port}`)

try {
  // Warm up Vite dep pre-bundling on a throwaway tab so cold Vite compilation doesn't skew mount-to-interactive.
  log('warming up Vite module cache...')
  const warmTarget = (await (await fetch(`http://127.0.0.1:${chrome.port}/json/new?about:blank`, { method: 'PUT' })).json()) as {
    id: string
    webSocketDebuggerUrl: string
  }
  const warmPage = await cdp(warmTarget.webSocketDebuggerUrl)
  await warmPage.send('Page.enable')
  await warmPage.send('Runtime.enable')
  await warmPage.send('Page.navigate', { url: `${UI}/src/dev/whiteboard-stress-fixture.html?live=0` })
  for (let i = 0; i < 400; i++) {
    const ok = await evalJs<boolean>(warmPage, `Boolean(window.__wbStress && window.__wbStress.mountToInteractiveMs > 0)`).catch(() => false)
    if (ok) break
    await Bun.sleep(100)
  }
  warmPage.close()
  await fetch(`http://127.0.0.1:${chrome.port}/json/close/${warmTarget.id}`)
  log('Vite cache warm, starting timed run...')

  const target = (await (await fetch(`http://127.0.0.1:${chrome.port}/json/new?about:blank`, { method: 'PUT' })).json()) as {
    id: string
    webSocketDebuggerUrl: string
  }
  const page = await cdp(target.webSocketDebuggerUrl)
  const consoleErrors: string[] = []
  page.on(({ method, params }) => {
    if (method === 'Runtime.exceptionThrown') {
      const msg = JSON.stringify(params).slice(0, 300)
      consoleErrors.push(msg)
      log(`EXCEPTION: ${msg}`)
    }
  })
  await page.send('Runtime.enable')
  await page.send('Page.enable')
  await page.send('Performance.enable')
  await page.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false })

  // ── 0. Mount to interactive (with live updates ON) ──
  log('navigating to stress fixture...')
  const navStart = performance.now()
  await page.send('Page.navigate', { url: `${UI}/src/dev/whiteboard-stress-fixture.html?live=1` })
  let mountToInteractiveMs = -1
  let counts = { cards: 0, frames: 0, links: 0, inkMarks: 0 }
  for (let i = 0; i < 400; i++) {
    const st = await evalJs<{ t: number; counts?: typeof counts } | null>(
      page,
      `window.__wbStress ? { t: window.__wbStress.mountToInteractiveMs, counts: window.__wbStress.counts } : null`,
    )
    if (st && st.t > 0) {
      mountToInteractiveMs = st.t
      if (st.counts) counts = st.counts
      break
    }
    await Bun.sleep(50)
  }
  const wallInteractiveMs = performance.now() - navStart
  log(`interactive: mount=${mountToInteractiveMs.toFixed(1)}ms wall=${wallInteractiveMs.toFixed(1)}ms`)
  if (mountToInteractiveMs < 0) throw new Error('Stress fixture did not become interactive within 20 s')

  // Wait briefly for initial fitView & lazy chunks, then install rAF / LongTask probes
  await Bun.sleep(600)
  await installProbes(page)
  const ids = await evalJs<{ frame0: string; stickyCard: string; noteCard: string; dragCard: string }>(page, `window.__wbStress.ids`)

  // Zoom onto Frame 0's first card so we start at zoom ~1.0 with ~15-20 cards on screen
  await focusAndWait(page, ids.dragCard, true)
  log('focused dragCard, starting scenarios...')

  const results: ScenarioResult[] = []

  // ── 1. Pan (drag across) ──
  // Zoom out slightly first so ~30-50 cards + links + ink are visible while panning, and click corner to clear selection.
  for (let i = 0; i < 5; i++) {
    await page.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 720, y: 450, deltaX: 0, deltaY: 120 })
    await Bun.sleep(20)
  }
  await Bun.sleep(250)
  await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', pointerType: 'mouse', x: 100, y: 120, button: 'left', buttons: 1, clickCount: 1 })
  await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', pointerType: 'mouse', x: 100, y: 120, button: 'left', buttons: 0, clickCount: 1 })
  await Bun.sleep(100)
  results.push(
    await measureScenario(page, 'Pan (drag across)', async () => {
      const before = await evalJs<string>(page, `document.querySelector('.react-flow__viewport')?.style.transform ?? ''`)
      await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', pointerType: 'mouse', x: 100, y: 120, button: 'left', buttons: 1, clickCount: 1 })
      await Bun.sleep(20)
      await mouseMoveSteps(page, 100, 120, 960, 580, 45, 1, 16)
      await mouseMoveSteps(page, 960, 580, 220, 260, 45, 1, 16)
      await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', pointerType: 'mouse', x: 220, y: 260, button: 'left', buttons: 0, clickCount: 1 })
      await Bun.sleep(40)
      const after = await evalJs<string>(page, `document.querySelector('.react-flow__viewport')?.style.transform ?? ''`)
      return { verified: before !== after ? 'viewport moved' : 'NO MOVE' }
    }),
  )

  // Re-center on Frame 0 drag card
  await focusAndWait(page, ids.dragCard, true)

  // ── 2. Zoom (wheel in/out) ──
  results.push(
    await measureScenario(page, 'Zoom (wheel in/out)', async () => {
      const before = await evalJs<string>(page, `document.querySelector('.react-flow__viewport')?.style.transform ?? ''`)
      for (let i = 0; i < 30; i++) {
        await page.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 720, y: 450, deltaX: 0, deltaY: 90 })
        await Bun.sleep(16)
      }
      const mid = await evalJs<string>(page, `document.querySelector('.react-flow__viewport')?.style.transform ?? ''`)
      for (let i = 0; i < 30; i++) {
        await page.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: 720, y: 450, deltaX: 0, deltaY: -90 })
        await Bun.sleep(16)
      }
      return { verified: before !== mid ? 'zoomed in/out' : 'NO ZOOM' }
    }),
  )

  // ── 3. Drag a card ──
  await focusAndWait(page, ids.stickyCard, true)
  results.push(
    await measureScenario(page, 'Drag a card', async () => {
      const rect = await evalJs<{ x: number; y: number } | null>(
        page,
        `(() => {
          const el = document.querySelector('[data-card="${ids.stickyCard}"] .wb-head');
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        })()`,
      )
      if (!rect) throw new Error('Could not find stickyCard .wb-head')
      const beforePos = await evalJs<string>(page, `document.querySelector('[data-id="${ids.stickyCard}"]')?.style.transform ?? ''`)
      await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', pointerType: 'mouse', x: rect.x, y: rect.y, button: 'left', buttons: 1, clickCount: 1 })
      await Bun.sleep(20)
      await mouseMoveSteps(page, rect.x, rect.y, rect.x + 260, rect.y + 140, 55, 1, 16)
      await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', pointerType: 'mouse', x: rect.x + 260, y: rect.y + 140, button: 'left', buttons: 0, clickCount: 1 })
      await Bun.sleep(50)
      const afterPos = await evalJs<string>(page, `document.querySelector('[data-id="${ids.stickyCard}"]')?.style.transform ?? ''`)
      return { verified: beforePos !== afterPos ? 'card moved' : 'NO MOVE' }
    }),
  )

  // ── 4. Drag a frame with 30 members ──
  await focusAndWait(page, ids.frame0, true)
  results.push(
    await measureScenario(page, 'Drag frame (30 members)', async () => {
      const rect = await evalJs<{ x: number; y: number } | null>(
        page,
        `(() => {
          const el = document.querySelector('[data-id="${ids.frame0}"] .wb-frame-title');
          if (!el) return null;
          const r = el.getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
        })()`,
      )
      if (!rect) throw new Error('Could not find frame0 .wb-frame-title')
      const beforePos = await evalJs<string>(page, `document.querySelector('[data-id="${ids.frame0}"]')?.style.transform ?? ''`)
      await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', pointerType: 'mouse', x: rect.x, y: rect.y, button: 'left', buttons: 1, clickCount: 1 })
      await Bun.sleep(20)
      await mouseMoveSteps(page, rect.x, rect.y, rect.x + 220, rect.y + 130, 55, 1, 16)
      await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', pointerType: 'mouse', x: rect.x + 220, y: rect.y + 130, button: 'left', buttons: 0, clickCount: 1 })
      await Bun.sleep(50)
      const afterPos = await evalJs<string>(page, `document.querySelector('[data-id="${ids.frame0}"]')?.style.transform ?? ''`)
      return { verified: beforePos !== afterPos ? 'frame moved' : 'NO MOVE' }
    }),
  )

  // ── 5. Type into a note ──
  await focusAndWait(page, ids.noteCard)
  // Double-click the note card body to enter it, then wait for BlockNote/ProseMirror to mount
  const noteRect = await evalJs<{ x: number; y: number } | null>(
    page,
    `(() => {
      const el = document.querySelector('[data-card="${ids.noteCard}"] [data-body]');
      if (!el) return null;
      const r = el.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    })()`,
  )
  if (!noteRect) throw new Error('Could not find noteCard body')
  await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: noteRect.x, y: noteRect.y, button: 'left', buttons: 1, clickCount: 1 })
  await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: noteRect.x, y: noteRect.y, button: 'left', buttons: 0, clickCount: 1 })
  await Bun.sleep(40)
  await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: noteRect.x, y: noteRect.y, button: 'left', buttons: 1, clickCount: 2 })
  await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: noteRect.x, y: noteRect.y, button: 'left', buttons: 0, clickCount: 2 })
  // Wait for ProseMirror editor inside the note card
  let editorReady = false
  for (let i = 0; i < 60; i++) {
    editorReady = await evalJs<boolean>(
      page,
      `Boolean(document.querySelector('[data-card="${ids.noteCard}"] .ProseMirror, [data-card="${ids.noteCard}"] [contenteditable="true"]'))`,
    )
    if (editorReady) break
    await Bun.sleep(100)
  }
  // Click inside the ProseMirror paragraph to place caret
  if (editorReady) {
    const edRect = await evalJs<{ x: number; y: number } | null>(
      page,
      `(() => {
        const el = document.querySelector('[data-card="${ids.noteCard}"] .ProseMirror p, [data-card="${ids.noteCard}"] [contenteditable="true"]');
        if (!el) return null;
        const r = el.getBoundingClientRect();
        return { x: r.left + Math.min(80, r.width / 2), y: r.top + Math.min(12, r.height / 2) };
      })()`,
    )
    if (edRect) {
      await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: edRect.x, y: edRect.y, button: 'left', buttons: 1, clickCount: 1 })
      await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: edRect.x, y: edRect.y, button: 'left', buttons: 0, clickCount: 1 })
    }
    await Bun.sleep(150)
  }

  results.push(
    await measureScenario(page, 'Type into a note', async () => {
      const text = 'Fast whiteboard typing under 520 cards!'
      const beforeLen = await evalJs<number>(
        page,
        `(document.querySelector('[data-card="${ids.noteCard}"] .ProseMirror, [data-card="${ids.noteCard}"] [contenteditable="true"]')?.textContent ?? '').length`,
      )
      // Measure true in-page keydown -> paint latency (Event Timing / rAF after keydown) without CDP IPC overhead
      await evalJs(
        page,
        `(() => {
          window.__wbKeyLat = [];
          window.__wbKeyHandler = (e) => {
            const t0 = e.timeStamp;
            requestAnimationFrame(() => {
              window.__wbKeyLat.push(Math.max(0, performance.now() - t0));
            });
          };
          window.addEventListener('keydown', window.__wbKeyHandler, true);
        })()`,
      )
      for (const ch of text) {
        await page.send('Input.dispatchKeyEvent', { type: 'keyDown', text: ch, key: ch, unmodifiedText: ch })
        await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ch })
        await Bun.sleep(28)
      }
      await Bun.sleep(50)
      const latencies = await evalJs<number[]>(
        page,
        `(() => {
          window.removeEventListener('keydown', window.__wbKeyHandler, true);
          return window.__wbKeyLat;
        })()`,
      )
      const afterLen = await evalJs<number>(
        page,
        `(document.querySelector('[data-card="${ids.noteCard}"] .ProseMirror, [data-card="${ids.noteCard}"] [contenteditable="true"]')?.textContent ?? '').length`,
      )
      return {
        typingLatencies: latencies,
        verified: editorReady && afterLen > beforeLen ? `+${afterLen - beforeLen} chars` : `editorReady=${editorReady} delta=${afterLen - beforeLen}`,
      }
    }),
  )

  // Exit note editing (Escape twice: first leaves entered card, second clears selection)
  await evalJs(page, `document.activeElement instanceof HTMLElement && document.activeElement.blur()`)
  await page.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' })
  await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape' })
  await Bun.sleep(100)
  await page.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' })
  await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape' })
  await Bun.sleep(100)

  // ── 6. Draw an ink stroke ──
  // Press 'p' to switch to draw mode
  await page.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'p', code: 'KeyP' })
  await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'p', code: 'KeyP' })
  await Bun.sleep(120)

  results.push(
    await measureScenario(page, 'Draw an ink stroke', async () => {
      const beforeInk = await evalJs<number>(page, `window.__wbStress.getInkCount()`)
      const mode = await evalJs<string>(page, `document.querySelector('.wb-canvas')?.getAttribute('data-mode') ?? ''`)
      await page.send('Input.dispatchMouseEvent', { type: 'mousePressed', pointerType: 'mouse', x: 260, y: 260, button: 'left', buttons: 1, clickCount: 1 })
      for (let i = 1; i <= 75; i++) {
        const t = i / 75
        const x = 260 + t * 680
        const y = 260 + Math.sin(t * Math.PI * 4) * 110 + t * 140
        await page.send('Input.dispatchMouseEvent', { type: 'mouseMoved', pointerType: 'mouse', x, y, buttons: 1, button: 'left' })
        await Bun.sleep(16)
      }
      await page.send('Input.dispatchMouseEvent', { type: 'mouseReleased', pointerType: 'mouse', x: 940, y: 400, button: 'left', buttons: 0, clickCount: 1 })
      await Bun.sleep(120)
      const afterInk = await evalJs<number>(page, `window.__wbStress.getInkCount()`)
      const targetTag = await evalJs<string>(page, `document.elementFromPoint(260, 260)?.className ?? ''`)
      return { verified: `mode=${mode} ink=${beforeInk}->${afterInk} hit=${String(targetTag).slice(0, 30)}` }
    }),
  )

  const liveTicks = await evalJs<number>(page, `window.__wbStress.getLiveTicks()`)

  const summary = {
    timestamp: new Date().toISOString(),
    counts,
    mountToInteractiveMs: Number(mountToInteractiveMs.toFixed(1)),
    wallInteractiveMs: Number(wallInteractiveMs.toFixed(1)),
    liveTicks,
    consoleErrors,
    scenarios: results,
  }

  console.log(`\n=== Whiteboard Stress Benchmark (${counts.cards} cards, ${counts.links} links, ${counts.frames} frames, ${counts.inkMarks} ink marks, liveTicks=${liveTicks}) ===`)
  console.log(`Mount to interactive: ${summary.mountToInteractiveMs} ms (wall: ${summary.wallInteractiveMs} ms)\n`)
  console.log('| Scenario | Median FPS | Median ms | p95 ms | Max ms | Longest Task (ms) | Long Tasks (>50ms) | React Commits | Commits/Frame | Script ms | Layout ms | Style ms | Verified |')
  console.log('|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|')
  for (const s of results) {
    const extra = s.typingMedianMs !== undefined ? ` (key med ${s.typingMedianMs}ms, p95 ${s.typingP95Ms}ms)` : ''
    console.log(
      `| ${s.name}${extra} | ${s.medianFps} | ${s.medianFrameMs} | ${s.p95FrameMs} | ${s.maxFrameMs} | ${s.longestTaskMs} | ${s.longTaskCount} | ${s.reactCommits} | ${s.commitsPerFrame} | ${s.scriptMs} | ${s.layoutMs} | ${s.recalcStyleMs} | ${s.verified ?? ''} |`,
    )
  }
  if (consoleErrors.length) console.error('\nConsole/Runtime errors:', consoleErrors)
  if (JSON_OUT) await writeFile(JSON_OUT, JSON.stringify(summary, null, 2))

  page.close()
  await fetch(`http://127.0.0.1:${chrome.port}/json/close/${target.id}`)
} finally {
  await chrome.stop()
  stopVite?.()
}
