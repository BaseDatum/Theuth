// The eighth-instance guard (87b3): a screen-covering, top-anchored surface on a phone must carry the safe-area insets.
// `bun run check` is `tsc -b --noEmit` only, so this scan lives in vitest. A surface passes by being built on
// `ui/safe-chrome` (SafeChrome / MobileScreen / safeChromeClass / safeChromeStyle), or by being one of the shared
// overlay components that already compose it (ui/sheet, dialog, alert-dialog, command). Everything else is listed
// below WITH a reason; an entry without one fails the test, and so does an entry that no longer matches a file.
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { dirname, join, relative } from 'node:path'
import { fileURLToPath } from 'node:url'
import { expect, test } from 'vitest'

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..', '..')

/** `fixed` together with a screen-covering anchor in one class string: `fixed inset-0`, `fixed inset-x-0 top-0 h-band`, `fixed top-0`, ... */
const ANCHOR = /(^|[\s'"`])(inset-0|inset-x-0|top-0|h-screen|h-dvh|h-band|h-\[100d?vh\]|h-\[var\(--visible-band[^)]*\)\])($|[\s'"`])/
const FIXED = /(^|[\s'"`])fixed($|[\s'"`])/
const INLINE_FIXED = /position:\s*['"]fixed['"]/
const PRIMITIVE_IMPORT = /from\s+['"](?:@\/components\/ui\/safe-chrome|(?:\.\.?\/)+(?:ui\/)?safe-chrome|\.\/safe-chrome)['"]/

/** Shared overlays that compose the primitive themselves: they must import it, whatever their consumers pass. */
const DEFAULT_COVERED = ['components/ui/sheet.tsx', 'components/ui/dialog.tsx', 'components/ui/alert-dialog.tsx']

/** Every entry: why a file with a fixed, top-anchored surface does not need the primitive. */
export const ALLOWLIST: Record<string, string> = {
  'components/chat/StopButton.tsx': 'non-interactive backdrop: aria-hidden, pointer-events-none label that follows the finger during a Stop hold',
  'components/chat/VoiceHold.tsx': 'non-interactive backdrop: aria-hidden, pointer-events-none halo and lock pill that follow the finger during a voice hold',
  'routes/overlay.tsx': 'non-interactive backdrop: the desktop trail overlay window is one pointer-events-none canvas',
  'components/launch/QuitOverlay.tsx': 'desktop-only: the quit drain screen (Tauri desktop quit); a centred, non-interactive progress card',
  'components/ui/sidebar.tsx': 'desktop-only: the fixed rail is `hidden md:flex`; the phone sidebar is a Sheet (covered by default)',
  'components/whiteboard/WhiteboardView.tsx': 'edge-to-edge canvas by design (media may run under the status bar); each top control is offset by var(--safe-top|right|left) itself (WhiteboardView.tsx close and tool buttons, canvas/Overlays.tsx menu)',
  'dev/glass-fixture.tsx': 'dev fixture page, never shipped',
}

/** Surfaces that need the primitive but live on a branch that is not in this base. Each is ported when its branch lands; then the entry goes. */
export const PENDING_PORTS: Record<string, string> = {
  'components/chat/BackgroundArea.tsx': 'port after a95c lands: the composer tray drawer (th/01a24f8a-a95c-tray-handle) is not in this base and its files must not be touched here',
}

function walk(dir: string, ext: string, out: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    const p = join(dir, name)
    if (statSync(p).isDirectory()) walk(p, ext, out)
    else if (name.endsWith(ext) && !/\.test\.tsx$/.test(name)) out.push(p)
  }
  return out
}

/** The quoted strings of a source file (single, double, backtick), the unit a Tailwind class list lives in. */
function literals(src: string): string[] {
  return src.match(/'(?:[^'\\\n]|\\.)*'|"(?:[^"\\\n]|\\.)*"|`(?:[^`\\]|\\.)*`/g) ?? []
}

function coversScreen(src: string): boolean {
  if (INLINE_FIXED.test(src) && /(top|inset):\s*0\b/.test(src)) return true
  return literals(src).some((l) => FIXED.test(l) && ANCHOR.test(l))
}

// The primitive itself documents and builds `fixed inset-0` screens; it is what the rule asks for.
const files = walk(SRC, '.tsx')
  .filter((f) => !f.endsWith('components/ui/safe-chrome.tsx'))
  .map((f) => ({ rel: relative(SRC, f), src: readFileSync(f, 'utf8') }))

test('every pending port names an existing file and a reason', () => {
  const bad = Object.entries(PENDING_PORTS)
    .filter(([file, reason]) => !reason.includes('port after') || !files.some((f) => f.rel === file))
    .map(([file]) => `${file}: pending port needs a 'port after <branch> lands' reason and an existing file`)
  expect(bad).toEqual([])
})

test('every allowlist entry carries a reason and names an existing file that still has a fixed top-anchored surface', () => {
  const bad: string[] = []
  for (const [file, reason] of Object.entries(ALLOWLIST)) {
    const f = files.find((x) => x.rel === file)
    if (!reason || reason.trim().length < 12) bad.push(`${file}: allowlist entry needs a reason`)
    else if (!f) bad.push(`${file}: allowlisted file does not exist`)
    else if (!coversScreen(f.src)) bad.push(`${file}: no longer has a fixed top-anchored surface; drop it from ALLOWLIST`)
  }
  expect(bad).toEqual([])
})

test('the shared overlays (Sheet, Dialog, AlertDialog) compose ui/safe-chrome for every consumer', () => {
  const missing = DEFAULT_COVERED.filter((rel) => !PRIMITIVE_IMPORT.test(files.find((f) => f.rel === rel)?.src ?? ''))
  expect(missing.map((f) => `${f}: must build its content on ui/safe-chrome (SafeChrome/safeChromeStyle) so every consumer clears the status bar`)).toEqual([])
})

test('a default close control in a shared overlay that can cover the screen is offset by --safe-top', () => {
  const offenders = DEFAULT_COVERED.filter((rel) => {
    const src = files.find((f) => f.rel === rel)?.src ?? ''
    return /Primitive\.Close[^>]*className/.test(src.replace(/\n/g, ' ')) && !/top-\[calc\(1rem\+var\(--safe-top/.test(src)
  })
  expect(offenders.map((f) => `${f}: its default Close sits at a fixed top-* under the status bar when the content is stretched; offset it by var(--safe-top)`)).toEqual([])
})

test('every file that mounts the gallery lightbox (YARL) builds its chrome on the safe-area helper', () => {
  const offenders = files
    .filter((f) => /from\s+['"]yet-another-react-lightbox['"]/.test(f.src) && !/lightboxSafeArea|ui\/safe-chrome/.test(f.src))
    .map((f) => `${f.rel}: the YARL portal is a fixed full-viewport box; pass lightboxSafeAreaStyles() (built on ui/safe-chrome) as its styles`)
  expect(offenders).toEqual([])
})

test('no screen-covering, top-anchored surface renders without SafeChrome/MobileScreen', () => {
  const offenders = files
    .filter((f) => coversScreen(f.src) && !PRIMITIVE_IMPORT.test(f.src) && !ALLOWLIST[f.rel] && !PENDING_PORTS[f.rel])
    .map((f) => `${f.rel}: renders a fixed, top-anchored surface; build it on SafeChrome/MobileScreen from '@/components/ui/safe-chrome' (controls must sit below the status bar), or list it in ALLOWLIST with a reason`)
  expect(offenders).toEqual([])
})

/** A stylesheet rule that pins an element to the viewport (`position: fixed` with `inset: 0` / `top: 0`): its classes. */
function fixedCssClasses(css: string): string[] {
  const out: string[] = []
  for (const m of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const body = m[2]!
    if (/position:\s*fixed/.test(body) && /(inset|top):\s*0\b/.test(body)) out.push(...(m[1]!.match(/\.[a-zA-Z_][\w-]*/g) ?? []).map((c) => c.slice(1)))
  }
  return out
}

test('a fixed, top-anchored surface defined in a stylesheet is rendered through SafeChrome/MobileScreen', () => {
  const offenders: string[] = []
  for (const css of walk(SRC, '.css')) {
    for (const cls of new Set(fixedCssClasses(readFileSync(css, 'utf8')))) {
      const users = files.filter((f) => new RegExp(`['"\\s\`]${cls}['"\\s\`]`).test(f.src))
      for (const u of users) {
        if (!PRIMITIVE_IMPORT.test(u.src) && !ALLOWLIST[u.rel] && !PENDING_PORTS[u.rel]) {
          offenders.push(`${u.rel}: renders .${cls} (position: fixed in ${relative(SRC, css)}); build it on SafeChrome/MobileScreen from '@/components/ui/safe-chrome', or list it in ALLOWLIST with a reason`)
        }
      }
    }
  }
  expect(offenders).toEqual([])
})

test('MainShell pads SidebarInset once with safeChromeClass and no in-flow routed surface wraps itself in SafeChrome again', () => {
  const mainShell = files.find((f) => f.rel === 'routes/-MainShell.tsx')
  expect(mainShell?.src).toMatch(/<SidebarInset[^>]*safeChromeClass\(/)

  const fixedClasses = new Set<string>()
  for (const css of walk(SRC, '.css')) {
    for (const cls of fixedCssClasses(readFileSync(css, 'utf8'))) fixedClasses.add(cls)
  }

  const offenders: string[] = []
  for (const f of files) {
    for (const m of f.src.matchAll(/<SafeChrome\b[\s\S]*?>/g)) {
      const tag = m[0]
      const isFixedInline = FIXED.test(tag) || INLINE_FIXED.test(tag)
      const isFixedCss = [...fixedClasses].some((cls) => new RegExp(`['"\\s\`]${cls}['"\\s\`]`).test(tag))
      if (!isFixedInline && !isFixedCss) {
        offenders.push(
          `${f.rel}: renders an in-flow <SafeChrome> without position:fixed; MainShell's SidebarInset already applies safe-area insets to routed pages, so an in-flow <SafeChrome> doubles the top/side inset`,
        )
      }
    }
  }
  expect(offenders).toEqual([])
})
