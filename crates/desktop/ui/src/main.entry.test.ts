// 254 P4: the entry chunk stays small. `main.tsx` and what it imports statically run before anything can paint, so the
// engine scope (stores, RPC client) and the generated RPC bindings (1.5 MB of source) must load with the App chunk, never
// in the entry. A static import that pulls either back in fails here, with the chain that did it.
import { existsSync, readFileSync, statSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from 'vitest'

const src = dirname(fileURLToPath(import.meta.url))
const EXTS = ['.ts', '.tsx', '/index.ts', '/index.tsx']

function resolveSpec(from: string, spec: string): string | null {
  const base = spec.startsWith('@/') ? join(src, spec.slice(2)) : spec.startsWith('.') ? resolve(dirname(from), spec) : null
  if (!base) return null
  if (existsSync(base) && statSync(base).isFile()) return base
  for (const e of EXTS) if (existsSync(base + e)) return base + e
  return null
}

/** Every source file `main.tsx` reaches through static, non-type imports, with the file that imported it. */
function entryGraph(): Map<string, string | null> {
  const parent = new Map<string, string | null>([[join(src, 'main.tsx'), null]])
  const stack = [join(src, 'main.tsx')]
  const re = /(?:^|\n)\s*(?:import|export)\s+(?!type\b)(?:[^'"]*?from\s*)?['"]([^'"]+)['"]/g
  while (stack.length) {
    const f = stack.pop() as string
    if (/\.(css|json)$/.test(f)) continue
    for (const m of readFileSync(f, 'utf8').matchAll(re)) {
      const spec = m[1]
      if (!spec) continue
      const r = resolveSpec(f, spec)
      if (r && !parent.has(r)) {
        parent.set(r, f)
        stack.push(r)
      }
    }
  }
  return parent
}

const chain = (graph: Map<string, string | null>, file: string): string => {
  const out: string[] = []
  let p: string | null | undefined = file
  while (p) {
    out.push(p.replace(`${src}/`, ''))
    p = graph.get(p)
  }
  return out.reverse().join(' → ')
}

test('the entry does not reach the engine scope or the generated RPC bindings', () => {
  const graph = entryGraph()
  for (const forbidden of ['store/engine-scope', 'rpc/bindings/', 'rpc/discovery', 'routeTree.gen']) {
    const hit = [...graph.keys()].find((f) => f.includes(forbidden))
    expect(hit ? chain(graph, hit) : null, `the entry reaches ${forbidden}`).toBeNull()
  }
  // A budget for what runs before the first frame (source bytes, CSS included): today about 210 kB.
  const bytes = [...graph.keys()].reduce((n, f) => n + statSync(f).size, 0)
  expect(bytes).toBeLessThan(400_000)
})
