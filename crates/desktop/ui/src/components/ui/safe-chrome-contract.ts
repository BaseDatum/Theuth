// Test-only: the safe-area contract of a rendered surface, readable without layout (jsdom has none).
// A phone is simulated the way the shell does it: `--safe-*` custom properties on the root element (`styles.css`).
// `insetPx` answers "how much padding does this element carry from the insets", resolving `var()` against those
// properties and evaluating the `calc()` / `max()` / `min()` the primitive and the classes use.
export type Edge = 'top' | 'right' | 'bottom' | 'left'
export const EDGES: Edge[] = ['top', 'right', 'bottom', 'left']

export const PHONE_PORTRAIT: Record<Edge, number> = { top: 47, right: 0, bottom: 34, left: 0 }
export const PHONE_LANDSCAPE: Record<Edge, number> = { top: 20, right: 47, bottom: 20, left: 47 }
export const DESKTOP: Record<Edge, number> = { top: 0, right: 0, bottom: 0, left: 0 }

export function setInsets(insets: Record<Edge, number>): () => void {
  const root = document.documentElement
  for (const e of EDGES) root.style.setProperty(`--safe-${e}`, `${insets[e]}px`)
  return () => {
    for (const e of EDGES) root.style.removeProperty(`--safe-${e}`)
  }
}

function rootVar(name: string): string | null {
  return document.documentElement.style.getPropertyValue(name) || null
}

/** Evaluates a CSS length expression to px (1rem = 16px). Unknown tokens throw: a test must not pass on a value it could not read. */
export function evalLength(input: string): number {
  let s = input.trim()
  let i = 0
  const ws = () => {
    while (s[i] === ' ') i++
  }
  const fn = (name: string): number => {
    i += name.length + 1
    const args: number[] = []
    if (name === 'var') {
      const start = i
      let depth = 1
      while (depth > 0) {
        if (s[i] === '(') depth++
        else if (s[i] === ')') depth--
        i++
      }
      const body = s.slice(start, i - 1)
      const comma = body.indexOf(',')
      const prop = (comma < 0 ? body : body.slice(0, comma)).trim()
      const v = rootVar(prop)
      if (v != null) return evalLength(v)
      if (comma < 0) return 0
      return evalLength(body.slice(comma + 1))
    }
    do {
      if (s[i] === ',') i++
      args.push(sum())
      ws()
    } while (s[i] === ',')
    i++ // )
    if (name === 'calc') return args[0]!
    if (name === 'max') return Math.max(...args)
    if (name === 'min') return Math.min(...args)
    throw new Error(`evalLength: unknown function ${name} in ${input}`)
  }
  const atom = (): number => {
    ws()
    if (s[i] === '(') {
      i++
      const v = sum()
      ws()
      i++
      return v
    }
    const f = /^[a-z]+(?=\()/.exec(s.slice(i))
    if (f) return fn(f[0])
    const n = /^-?\d*\.?\d+(px|rem)?/.exec(s.slice(i))
    if (!n) throw new Error(`evalLength: cannot read "${s.slice(i)}" in ${input}`)
    i += n[0].length
    const v = Number.parseFloat(n[0])
    return n[1] === 'rem' ? v * 16 : v
  }
  const product = (): number => {
    let v = atom()
    for (;;) {
      ws()
      if (s[i] === '*') {
        i++
        v *= atom()
      } else if (s[i] === '/') {
        i++
        v /= atom()
      } else return v
    }
  }
  const sum = (): number => {
    let v = product()
    for (;;) {
      ws()
      if (s[i] === '+') {
        i++
        v += product()
      } else if (s[i] === '-' && s[i + 1] === ' ') {
        i++
        v -= product()
      } else return v
    }
  }
  s = s.replace(/\s+/g, ' ')
  return sum()
}

/** The inline `padding-<edge>` (raw attribute text: jsdom drops declarations it cannot parse from `el.style`). */
function inlinePadding(el: Element, edge: Edge): string | null {
  const attr = el.getAttribute('style') ?? ''
  const m = new RegExp(`(?:^|;)\\s*padding-${edge}\\s*:\\s*([^;]+)`).exec(attr)
  if (m) return m[1]!.trim()
  const all = /(?:^|;)\s*padding\s*:\s*([^;]+)/.exec(attr)
  return all ? all[1]!.trim() : null
}

const AXIS: Record<Edge, string> = { top: 'y', bottom: 'y', left: 'x', right: 'x' }

/** The last class token that sets this edge's padding: `p-*`, `px/py-*`, `pt/pr/pb/pl-*`, base variant only. */
function classPadding(el: Element, edge: Edge): string | null {
  const re = new RegExp(`^p(?:${AXIS[edge]}|${edge[0]})?-(.+)$`)
  let found: string | null = null
  for (const token of (el.getAttribute('class') ?? '').split(/\s+/)) {
    if (token.includes(':') && !token.startsWith('[')) continue
    const m = re.exec(token)
    if (!m) continue
    const v = m[1]!
    const arb = /^\[(.*)\]$/.exec(v)
    if (arb) found = arb[1]!.replace(/_/g, ' ')
    else if (/^\d+(\.\d+)?$/.test(v)) found = `${Number(v) * 4}px`
    else if (v === 'px') found = '1px'
  }
  return found
}

/** Padding in px this element carries on `edge`, the inline style over the classes. 0 when it has none. */
export function paddingPx(el: Element, edge: Edge): number {
  const raw = inlinePadding(el, edge) ?? classPadding(el, edge)
  return raw == null ? 0 : evalLength(normalizeCalc(raw))
}

/** Whether the padding on `edge` is built from the root's `--safe-<edge>` (the contract, independent of the simulated value). */
export function padsFromInset(el: Element, edge: Edge): boolean {
  const raw = inlinePadding(el, edge) ?? classPadding(el, edge)
  return raw != null && raw.includes(`--safe-${edge}`)
}

/** `calc(1rem+2px)` -> `calc(1rem + 2px)`: Tailwind inserts the spaces CSS needs; the class text keeps them out. */
function normalizeCalc(v: string): string {
  return v.replace(/([^\s(,])([+*/])/g, '$1 $2').replace(/([+*/])([^\s)])/g, '$1 $2')
}

/** The nearest ancestor-or-self of `from` that pads `edge` from the inset, or null. */
export function insetAncestor(from: Element, edge: Edge): Element | null {
  for (let el: Element | null = from; el && el !== document.documentElement; el = el.parentElement) {
    if (padsFromInset(el, edge)) return el
  }
  return null
}

/** Total inset-derived clearance above `from` on `edge`, in px: the sum of padding on `from` and every ancestor up to the root that is built from the inset. */
export function clearancePx(from: Element, edge: Edge): number {
  let total = 0
  for (let el: Element | null = from; el && el !== document.documentElement; el = el.parentElement) {
    if (padsFromInset(el, edge)) total += paddingPx(el, edge)
  }
  return total
}
