// A clicked link has ONE router (`lib/open-link.ts`): it asks "Open links in theuth's browser" and ends at the system
// opener. `bun run check` is `tsc -b --noEmit` only, so this scan lives in vitest. It fails on a raw `openUrl` import
// from the opener plugin, `shell.open`, or `window.open(` anywhere but the entries below (each WITH a reason), and on a
// call to the system opener (`openSystem`, `openSystemStrict`) outside the router and the one button that must bypass it.
// A site whose purpose is not "a clicked link" (a sign-in, an OS settings pane) calls `openLink(url, { forceSystem })`;
// it is not listed here.
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { dirname, join, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from 'vitest'

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..')

export const RAW_OPENERS = [
  /import\s*\{[^}]*\bopenUrl\b[^}]*\}\s*from\s*['"]@tauri-apps\/plugin-opener['"]/,
  /\bshell\.open\b|@tauri-apps\/plugin-shell/,
  /\b(?:window|globalThis|self)\.open\s*\(/,
]
const SYSTEM_CALL = /\b(?:openSystem|openSystemStrict|openExternal)\s*\(/

/** Files allowed a raw opener, each with why it is not "a clicked link". */
export const RAW_ALLOWLIST: Record<string, string> = {
  'lib/platform.ts': 'the one home of the raw opener: `openSystem` / `openSystemStrict`, what the router and the Open in browser buttons end at',
  'lib/popout.ts': 'opens this app\'s own pop-out windows (`popoutUrl`), not an address the user clicked',
  'components/chat/AttachChip.tsx': 'opens an attachment (a PDF or image the engine resolved) in its own window: a file, not a link',
}

/** Files allowed to call the system opener directly. */
export const SYSTEM_ALLOWLIST: Record<string, string> = {
  'lib/platform.ts': 'defines them',
  'lib/open-link.ts': 'the router: the system branch of `openLink`',
  'main.tsx': 'the `window.open` polyfill of the Tauri webview: the last-resort opener for code that calls `window.open` itself, not a click',
  'lib/web-views.ts': "`openInBrowser`, the tile's own Open in browser button: sending it back through the router would reopen the tile",
}

function walk(dir: string, out: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name)
    if (statSync(p).isDirectory()) {
      if (name !== 'bindings') walk(p, out)
    } else if (/\.tsx?$/.test(name) && !/\.test\.tsx?$/.test(name)) out.push(p)
  }
  return out
}

/** Code without comments, so a doc comment that names `window.open(` is not a call. */
export function code(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|[^:'"`\\])\/\/.*$/gm, '$1')
}

const files = walk(SRC).map((f) => ({ rel: relative(SRC, f), code: code(readFileSync(f, 'utf8')) }))

test('no raw opener outside the allow-list: every clicked link goes through openLink', () => {
  const bad = files.filter((f) => !(f.rel in RAW_ALLOWLIST) && RAW_OPENERS.some((r) => r.test(f.code))).map((f) => f.rel)
  expect(bad).toEqual([])
})

test('the system opener is called only by the router, its platform home and the tile Open in browser button', () => {
  const bad = files.filter((f) => !(f.rel in SYSTEM_ALLOWLIST) && SYSTEM_CALL.test(f.code)).map((f) => f.rel)
  expect(bad).toEqual([])
})

test('every allow-list entry names an existing file that still needs it, with a reason', () => {
  const bad: string[] = []
  for (const [list, hit] of [
    [RAW_ALLOWLIST, (c: string) => RAW_OPENERS.some((r) => r.test(c))],
    [SYSTEM_ALLOWLIST, (c: string) => SYSTEM_CALL.test(c) || /export (?:const|function) openSystem/.test(c)],
  ] as const)
    for (const [file, reason] of Object.entries(list)) {
      const f = files.find((x) => x.rel === file)
      if (reason.trim().length < 12) bad.push(`${file}: needs a reason`)
      else if (!f) bad.push(`${file}: does not exist`)
      else if (!hit(f.code)) bad.push(`${file}: no longer needs its entry`)
    }
  expect(bad).toEqual([])
})

test('the scan sees what it is meant to catch', () => {
  expect(RAW_OPENERS.some((r) => r.test(code("import { openUrl } from '@tauri-apps/plugin-opener'")))).toBe(true)
  expect(RAW_OPENERS.some((r) => r.test(code("window.open('https://example.com', '_blank')")))).toBe(true)
  expect(RAW_OPENERS.some((r) => r.test(code('await shell.open(url)')))).toBe(true)
  expect(RAW_OPENERS.some((r) => r.test(code("import { openPath, revealItemInDir } from '@tauri-apps/plugin-opener'")))).toBe(false)
  expect(RAW_OPENERS.some((r) => r.test(code('// window.open(url)\n/* window.open(url) */')))).toBe(false)
})
