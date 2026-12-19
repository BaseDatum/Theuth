// Design 251 §7 lane 3: the guest bundle must not reach the owner RPC client, its bindings or any app store. This walks
// the runtime import graph from the bundle entry through the same shim map `vite.chat-guest.config.ts` applies
// (type-only imports are erased and skipped; bare package imports are outside `src/` and cannot reach it).

import { existsSync, readFileSync } from 'node:fs'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from 'vitest'
import { FORBIDDEN, GUEST_SHIMS } from './shims/map'

const SRC = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const ENTRY = join(SRC, 'chat-guest/main.tsx')
const ASSET = resolve(SRC, '../../../chatshare/assets/guest.html')

const IMPORT = /(?:^|[\n;])\s*(import|export)\s+(type\s+)?(?:[^'"`;]*?\s+from\s+)?['"]([^'"]+)['"]|import\(\s*['"]([^'"]+)['"]\s*\)/g

function resolveSpec(spec: string, from: string): string | null {
  let base: string
  if (spec.startsWith('@/')) base = join(SRC, spec.slice(2))
  else if (spec.startsWith('.')) base = resolve(dirname(from), spec)
  else return null
  for (const c of [base, `${base}.ts`, `${base}.tsx`, join(base, 'index.ts'), join(base, 'index.tsx')]) {
    if (/\.(tsx?|mjs|js)$/.test(c) && existsSync(c)) {
      const rel = relative(SRC, c)
      const shim = GUEST_SHIMS[rel]
      return shim && join(SRC, shim) !== from ? join(SRC, shim) : c
    }
  }
  return null
}

/** Every `src/` module reachable from the entry, with the importer chain that first reached it. */
function graph(): Map<string, string[]> {
  const seen = new Map<string, string[]>([[ENTRY, [relative(SRC, ENTRY)]]])
  const queue = [ENTRY]
  while (queue.length) {
    const file = queue.shift()!
    const text = readFileSync(file, 'utf8')
    for (const m of text.matchAll(IMPORT)) {
      if (m[2]) continue
      const spec = m[3] ?? m[4]
      if (!spec) continue
      const target = resolveSpec(spec, file)
      if (!target || seen.has(target)) continue
      seen.set(target, [...seen.get(file)!, relative(SRC, target)])
      queue.push(target)
    }
  }
  return seen
}

test('the guest bundle reaches no owner RPC module, binding or app store', () => {
  const g = graph()
  expect(g.size).toBeGreaterThan(20)
  const bad = [...g.entries()].filter(([f]) => FORBIDDEN.test(relative(SRC, f))).map(([, chain]) => chain.join(' → '))
  expect(bad).toEqual([])
})

test('no reachable guest module calls useApi', () => {
  const users = [...graph().keys()].filter((f) => /\buseApi\s*\(/.test(readFileSync(f, 'utf8'))).map((f) => relative(SRC, f))
  expect(users).toEqual([])
})

test.runIf(existsSync(ASSET))('the committed guest.html carries no JSON-RPC client and no owner method names', () => {
  const html = readFileSync(ASSET, 'utf8')
  for (const marker of ['jsonrpc:"2.0"', 'rpc.discover', 'load_session', 'publish_app']) {
    expect(html.includes(marker), marker).toBe(false)
  }
})

// The chat host pins the page's inline script by the hash of its bytes, but the browser hashes the script as the HTML
// parser leaves it: a NUL becomes U+FFFD and CR/CRLF become LF. Either in the page means the CSP blocks its one script
// and the guest sees a blank page.
test.runIf(existsSync(ASSET))('the committed guest.html has no byte the HTML parser rewrites (NUL, CR)', () => {
  const html = readFileSync(ASSET, 'utf8')
  expect(html.indexOf('\0'), 'U+0000').toBe(-1)
  expect(html.indexOf('\r'), 'CR').toBe(-1)
})
