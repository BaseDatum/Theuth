// Design 251 §6/§7: the guest bundle carries no owner capability. `bundle-graph.test.ts` checks the shim map's own
// FORBIDDEN pattern (rpc/, lib/rpc, store/, lib/owner, lib/engine-call); this widens the forbidden set to every owner
// surface named by the threat model — the generated bindings, the real `useApi`/`useSessions` modules, the owner's
// approval and MCP-app cards, and the desktop link layer (`src/link/**`) — and is stricter about what counts as an
// import: `import { type X } from 'm'` is NOT erased under `verbatimModuleSyntax` (it stays a side-effect import of
// `m`), so only `import type …` / `export type …` are skipped.

import { existsSync, readFileSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { describe, expect, test } from 'vitest'
import { GUEST_SHIMS } from '../shims/map'

const SRC = resolve(dirname(fileURLToPath(import.meta.url)), '../..')
const ENTRY = join(SRC, 'chat-guest/main.tsx')

/** Static imports, re-exports, bare side-effect imports and literal dynamic imports. Group 2 marks a whole-statement
 * `type` import/export (erased by TypeScript); everything else reaches the module at runtime. */
const IMPORT = /(?:^|[\n;])\s*(import|export)\s+(type\s+)?(?:[^'"`;]*?\s+from\s+)?['"]([^'"]+)['"]|\bimport\(\s*['"`]([^'"`]+)['"`]\s*\)/g

const EXT = ['', '.ts', '.tsx', '.js', '.mjs', '/index.ts', '/index.tsx']

/** Path under `src/` a specifier lands on before shimming (`null` for bare packages and anything outside `src/`). */
function land(spec: string, from: string): string | null {
  let base: string
  if (spec.startsWith('@/')) base = join(SRC, spec.slice(2))
  else if (spec.startsWith('.')) base = resolve(dirname(from), spec)
  else return null
  base = base.split('?')[0]!
  for (const e of EXT) {
    const c = base + e
    if (/\.(tsx?|mjs|js)$/.test(c) && existsSync(c)) return c
  }
  return null
}

/** What the Vite build loads for `spec` from `from`: the shim when one replaces the landed module (a shim importing
 * the module it replaces gets the real one, as `vite.chat-guest.config.ts` does). */
function resolveSpec(spec: string, from: string): string | null {
  const hit = land(spec, from)
  if (!hit) return null
  const shim = GUEST_SHIMS[relative(SRC, hit)]
  return shim && join(SRC, shim) !== from ? join(SRC, shim) : hit
}

type Edge = { from: string; spec: string; to: string }

/** Every `src/` module the bundle loads, the chain that first reached it, and every runtime edge. */
function graph(): { seen: Map<string, string[]>; edges: Edge[] } {
  const seen = new Map<string, string[]>([[ENTRY, [relative(SRC, ENTRY)]]])
  const edges: Edge[] = []
  const queue = [ENTRY]
  while (queue.length) {
    const file = queue.shift()!
    // Comments can hold example imports; drop them so they neither hide nor fake an edge.
    const text = readFileSync(file, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:'"`])\/\/.*$/gm, '$1')
    for (const m of text.matchAll(IMPORT)) {
      if (m[2]) continue
      const spec = m[3] ?? m[4]
      if (!spec) continue
      const target = resolveSpec(spec, file)
      if (!target) continue
      edges.push({ from: relative(SRC, file), spec, to: relative(SRC, target) })
      if (seen.has(target)) continue
      seen.set(target, [...seen.get(file)!, relative(SRC, target)])
      queue.push(target)
    }
  }
  return { seen, edges }
}

/** The owner surfaces design 251 keeps out of the guest page, as paths under `src/`. */
const FORBIDDEN_MODULES: [string, RegExp][] = [
  ['owner RPC client and generated bindings', /^rpc\//],
  ['owner RPC hook module (useApi)', /^lib\/rpc(\.|\/)/],
  ['owner stores (useSessions and friends)', /^store\//],
  ['desktop link layer', /^link\//],
  ['owner approval controls', /^components\/chat\/(Batch)?ApprovalCard\.tsx$/],
  ['owner MCP app frame', /^components\/chat\/McpAppFrame\.tsx$/],
]

describe('guest_bundle_never_imports_rpc_bindings', () => {
  const { seen, edges } = graph()
  const reached = [...seen.keys()].map((f) => relative(SRC, f))

  test('the walk covers the real app (entry, socket, renderer, markdown pipeline)', () => {
    expect(reached.length).toBeGreaterThan(20)
    for (const f of ['chat-guest/GuestChatApp.tsx', 'chat-guest/socket.ts', 'chat-guest/http.ts', 'chat-guest/render/Cards.tsx', 'chat-guest/render/Markdown.tsx'])
      expect(reached).toContain(f)
  })

  test.each(FORBIDDEN_MODULES)('no %s is reached', (_what, pattern) => {
    const bad = [...seen.entries()].filter(([f]) => pattern.test(relative(SRC, f))).map(([, chain]) => chain.join(' → '))
    expect(bad).toEqual([])
  })

  test('no runtime import specifier names the bindings, the link layer or the owner stores, however spelled', () => {
    const bad = edges.filter((e) => /(^|\/)(rpc\/bindings|bindings\/client)(\/|$)|(^|\/|@\/)link\/|(^|\/|@\/)store\/sessions/.test(e.spec))
    expect(bad).toEqual([])
  })

  test('no reachable module defines or calls useApi / useSessions / makeApi', () => {
    const users = [...seen.keys()]
      .filter((f) => /\b(useApi|useSessions|makeApi)\b/.test(readFileSync(f, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/.*$/gm, '')))
      .map((f) => relative(SRC, f))
    expect(users).toEqual([])
  })

  test('every shimmed owner module is replaced, never loaded itself, except by its own shim', () => {
    const bad = edges.filter((e) => GUEST_SHIMS[e.to] && join(SRC, GUEST_SHIMS[e.to]!) !== join(SRC, e.from)).map((e) => `${e.from} → ${e.to}`)
    expect(bad).toEqual([])
  })
})
