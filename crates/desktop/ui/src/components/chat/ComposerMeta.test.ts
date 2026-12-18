import '../settings/test-dom'
import { readFileSync } from 'node:fs'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import { TileHost } from '@/components/tiles/host'
import * as tilesOpen from '@/components/tiles/open'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import type { Api } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'
import { phone } from './test-rotate'
import { applyApprovalsChanged, approvalsChoice, setApprovalsLevel } from './approvals-level'
import type { TailContextReading } from './ContextMeter'
import {
  ApprovalShield,
  ApprovalShieldView,
  ComposerMeta,
  ContextButton,
  ContextButtonView,
  ContextPopoverBody,
  costBallpark,
  formatLogIndexState,
  formatTail,
  shieldState,
  tailTone,
} from './ComposerMeta'
import { type LimitTone, type PaceTone, resolveWindowPace } from './subscription-limit'

vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn() }) }))

test('cost: whole units from 1 up, cents only below 1', () => {
  expect(costBallpark(1.62)).toBe('~$2')
  expect(costBallpark(44.09)).toBe('~$44')
  expect(costBallpark(1)).toBe('~$1')
  expect(costBallpark(0.38)).toBe('~$0.38')
  expect(costBallpark(0.999)).toBe('~$1.00')
  expect(costBallpark(0)).toBe('~$0.00')
  expect(costBallpark(131.5, '€')).toBe('~€132')
})

test('shield state: a waiting approval outranks the level; else off or on', () => {
  expect(shieldState(0, false)).toBe('on')
  expect(shieldState(0, true)).toBe('off')
  expect(shieldState(1, true)).toBe('waiting')
  expect(shieldState(2, false)).toBe('waiting')
})

let root: ReturnType<typeof createRoot> | null = null
let host: HTMLElement | null = null
afterEach(() => {
  act(() => root?.unmount())
  host?.remove()
  root = null
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useConnection.setState({ api: null, info: null, discovery: { phase: 'connecting', capabilities: null, document: null, unavailable: new Set() } })
})

function mount(props: Partial<Parameters<typeof ApprovalShieldView>[0]> = {}) {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const onPick = vi.fn()
  const onJump = vi.fn()
  const choice = approvalsChoice({ approvals: { global: true, session: true, pin: null } })
  act(() => root!.render(h(ApprovalShieldView, { state: 'on', choice, waiting: 0, onPick, onJump, ...props })))
  return { onPick, onJump }
}

const shield = () => document.querySelector<HTMLButtonElement>('[data-shield]')!

test('the three shield states: muted shield-check, carnelian struck shield, filled carnelian pulsing', () => {
  mount({ state: 'on' })
  expect(shield().dataset.shield).toBe('on')
  expect(shield().className).toContain('text-fg-tertiary')
  expect(shield().querySelector('svg')?.getAttribute('fill')).toBe('none')
  act(() => root!.unmount())
  mount({ state: 'off' })
  expect(shield().className).toContain('text-danger')
  expect(shield().className).not.toContain('animate-pulse')
  expect(shield().getAttribute('aria-label')).toMatch(/off/)
  act(() => root!.unmount())
  mount({ state: 'waiting', waiting: 1 })
  expect(shield().className).toContain('text-danger')
  expect(shield().className).toContain('animate-pulse')
  expect(shield().querySelector('svg')?.getAttribute('fill')).toBe('currentColor')
})

const click = (el: Element) => act(() => void el.dispatchEvent(new MouseEvent('click', { bubbles: true })))

test('clicking the shield opens the popover with the levels the engine has; picking one hands its value over', () => {
  const { onPick } = mount()
  expect(document.querySelector('[data-level]')).toBeNull()
  click(shield())
  const levels = [...document.querySelectorAll<HTMLElement>('[role="radio"]')]
  expect(levels.map((l) => l.dataset.level)).toEqual(['on', 'off', 'default'])
  expect(levels.map((l) => l.textContent)).toEqual(['Ask before risky tools', 'Never ask (off)', 'Machine default (on)'])
  expect(levels.find((l) => l.getAttribute('aria-checked') === 'true')?.dataset.level).toBe('default')
  expect(document.querySelector('[data-level="jump"]')).toBeNull()
  click(levels[1]!)
  expect(onPick).toHaveBeenCalledWith('off')
})

test('with an approval waiting the popover leads with the jump row', () => {
  const { onJump } = mount({ state: 'waiting', waiting: 1 })
  click(shield())
  const rows = [...document.querySelectorAll<HTMLElement>('[data-level]')]
  expect(rows[0]?.dataset.level).toBe('jump')
  expect(rows[0]?.textContent).toBe('1 waiting: jump to it')
  click(rows[0]!)
  expect(onJump).toHaveBeenCalled()
})

test('a level goes out through set_approvals exactly as the ⋯ menu sends it, and both call the one setter', async () => {
  const set_approvals = vi.fn(async () => ({ global: true, session: true }))
  const api = { set_approvals } as unknown as Api
  await setApprovalsLevel(api, 's1', 'on', false)
  await setApprovalsLevel(api, 's1', 'off', false)
  await setApprovalsLevel(api, 's1', 'default', false)
  expect(set_approvals.mock.calls).toEqual([['s1', true], ['s1', false], ['s1', false, true]])
  for (const f of ['./ComposerMeta.tsx', './SessionMenu.tsx']) expect(readFileSync(new URL(f, import.meta.url), 'utf8')).toContain('setApprovalsLevel(api, session,')
})

test('the meta is a row at the top of the box, before the text in DOM order, never in the bottom bar; the shield stays in the bar after MCP', () => {
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  const at = (s: string) => src.indexOf(s)
  const box = at('data-composer=""')
  const row = at('<ComposerMeta session={session} meta={meta}')
  const bar = at('{/* 215 C2: row 2, the toolbar')
  expect(row).toBeGreaterThan(box)
  expect(row).toBeLessThan(at('<HeldStrip'))
  expect(row).toBeLessThan(at('<Textarea'))
  expect(src.slice(bar).includes('<ComposerMeta')).toBe(false)
  expect(at('<McpMenu')).toBeLessThan(at('<ApprovalShield'))
  expect(at('<ApprovalShield')).toBeGreaterThan(bar)
  expect(at('<ApprovalShield')).toBeLessThan(at('<ModelSlot '))
  // No container-query shedding of the % or the cost.
  expect(readFileSync(new URL('./ComposerMeta.tsx', import.meta.url), 'utf8')).not.toMatch(/@max-|\/bar:hidden/)
})

test('the row exists for an existing session with a reading only (never the draft or a HUD composer), and its height comes out of the text\'s max', () => {
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  expect(src).toContain('const meta = useComposerMeta(!resolveSession && session ? session : null)')
  expect(src).toContain('{meta && session && <ComposerMeta session={session} meta={meta} hidden={stage !== \'idle\'} />}')
  // The box's top padding: 4 px over the row, 10 px with none (no room for a picker hover any more).
  expect(src).toContain("shadow-sm', meta ? 'pt-1' : 'pt-2.5')}")
  expect(src).not.toMatch(/topRow|pickModel/)
  expect(src).toContain("const textMax = meta ? (touch() ? 'max-h-[144px]' : 'max-h-[184px]') : touch() ? 'max-h-[160px]' : 'max-h-[200px]'")
  // One textarea (dictation edits in place since bb4f0adc7) takes the max.
  expect(src.match(/className=\{cn\(BOX, textMax[,)]/g)).toHaveLength(1)
  // A voice note keeps the row (same height, empty): no jump.
  expect(src).toContain('hidden={stage !== \'idle\'}')
})

const META = { cost: { short: '~$131', exact: '$131.40', title: '$131.40' } }

test('the row: only the cost, right-aligned; no context percent (the context button has it); the cost opens the breakdown', () => {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  act(() => root!.render(h(ComposerMeta, { session: 's1', meta: META })))
  const row = host.querySelector<HTMLElement>('[data-composer-meta]')!
  expect(row.className).toContain('h-3')
  expect(row.className).toContain('justify-end')
  expect([...row.children].map((c) => (c as HTMLElement).dataset.meta)).toEqual(['cost'])
  expect(row.querySelector('[data-meta="context"]')).toBeNull()
  expect(row.textContent).not.toContain('%')
  expect(row.querySelector('[data-tour="chat-model"]')).toBeNull()
  expect(row.className).not.toContain('invisible')
  const cost = row.querySelector<HTMLElement>('[data-meta="cost"]')!
  expect(cost.textContent).toBe('~$131')
  expect(cost.title).toBe('$131.40')
  const opened = vi.fn()
  window.addEventListener('theuth:open-cost', opened)
  click(cost)
  window.removeEventListener('theuth:open-cost', opened)
  expect((opened.mock.calls[0]?.[0] as CustomEvent).detail).toEqual({ session: 's1' })
})

test('recording: the row keeps its height but shows nothing and takes no focus', () => {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  act(() => root!.render(h(ComposerMeta, { session: 's1', meta: META, hidden: true })))
  const row = host.querySelector<HTMLElement>('[data-composer-meta]')!
  expect(row.className).toContain('invisible')
  expect(row.className).toContain('h-3')
  expect(row.getAttribute('aria-hidden')).toBe('true')
  expect(row.querySelector<HTMLElement>('[data-meta="cost"]')!.tabIndex).toBe(-1)
})

test('the bar fits its pane instead of pushing buttons out: tighter gaps and 32 px buttons; nothing is dropped', async () => {
  const { barFit, BAR_TIGHT_PX } = await import('./Composer')
  expect(barFit(false)).toBe('')
  expect(barFit(true).split(' ').sort()).toEqual(['[&_button.size-9]:size-8', 'gap-0.5'])
  expect(BAR_TIGHT_PX).toBe(300)
  expect(barFit(true)).not.toMatch(/:hidden/)
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  // Measured by a ResizeObserver, never a CSS container query: containment around the bar is what iOS WebKit has
  // left unpainted.
  expect(src).not.toMatch(/@container\/|@max-\[/)
  expect(src).toContain("className={cn('mt-1 flex items-center gap-1', barFit(barTight))}")
  expect(src).toContain('const barTight = useNarrow(box, BAR_TIGHT_PX)')
  expect(src).not.toContain('BAR_TINY_PX')
  // The shield shares the row's icon box (shrunk with the rest by `barFit`), is never shed, and only pulses while an approval waits.
  const meta = readFileSync(new URL('./ComposerMeta.tsx', import.meta.url), 'utf8')
  expect(meta).toContain("className={cn(COMPOSER_ICON_BOX, 'grid place-items-center outline-none")
  expect(meta.match(/animate-pulse/g)).toHaveLength(1)
  expect(meta).toContain("waiting: { icon: Shield, tone: 'text-danger motion-safe:animate-pulse'")
}, 60_000)

test('mic, send and talk keep their conditions: Send holds 1.4 s after a send, and stays live while dictating', () => {
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  // Talk: voice allowed, not dictating, no note held, an empty box.
  expect(src).toContain(") : canDictate && !dictating && stage === 'idle' && !text.trim() && (")
  // Mic: voice allowed, unless dictation is live (its stop lives in the voice bar) or the inline talk column is shown.
  expect(src).toContain('{!talkColumn && canDictate && !(dictating && dict.active) && (')
  expect(src).toContain('const canDictate = voice && !priv && !readOnly')
  // Send (or Steer + Stop while a turn runs) whenever no voice note holds the row and the inline talk column is not shown.
  // After each send Send keeps the slot 1.4 s (`playing`, the eclipse) before Steer + Stop take it; reduced motion never sets `playing`.
  expect(src).toContain('const stopping = at !== \'idle\' && !!session && !playing')
  expect(src).toContain("{!talkColumn && stage === 'idle' &&\n            (stopping ? (")
  expect(src).toContain('setTimeout(() => setPlaying(false), 1400)')
  // Send and the running-turn SendGestureButton stay live while dictating (pressing either stops dictation and sends once the words land), so
  // `dictating` is not in either disabled set. An attachment still uploading holds Send: `waiting`.
  expect(src).toContain('<SendButton disabled={!filled || busy || readOnly || !!starting} waiting={uploading')
  expect(src).toContain('blocked={busy || readOnly || !!starting}')
  expect(src).toContain('waiting={uploading}')
})

test('the box never clips its own content: no max height or overflow on the box, the text keeps a one-line floor', () => {
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  const box = src.slice(src.indexOf('data-composer=""'), src.indexOf('onDragOver={(e) => e.preventDefault()}'))
  expect(box).not.toMatch(/overflow-hidden|max-h-/)
  // The max height is the text's alone (its own scroll area); the held strip and the top row add to the box.
  expect(src).toMatch(/const BOX =\n\s+'min-h-8 /)
  expect(src.match(/className=\{cn\(BOX, textMax[,)]/g)).toHaveLength(1)
})

/** The bottom bar's source: from its opening tag to the end of the box. */
function barSource(): string {
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  return src.slice(src.indexOf('<div data-composer-bar=""'), src.indexOf('function HeardMirror'))
}

test('the model picker is on the bar, right before talk · mic · send, and not in the top row', () => {
  const src = readFileSync(new URL('./Composer.tsx', import.meta.url), 'utf8')
  const bar = barSource()
  // The picker lives in `ModelSlot` (its own component, so the slot's live width re-renders it alone), placed once.
  const slot = src.slice(src.indexOf('function ModelSlot('), src.indexOf('\n}\n', src.indexOf('function ModelSlot(')))
  expect(src.match(/<ComposerModel /g)).toHaveLength(1)
  expect(slot).toContain('<ComposerModel session={session} own={own} room={room} targetEngine={targetEngine} />')
  expect(src.match(/<ModelSlot /g)).toHaveLength(1)
  expect(src.slice(0, src.indexOf('<div data-composer-bar=""')).includes('<ModelSlot ')).toBe(false)
  expect(readFileSync(new URL('./ComposerMeta.tsx', import.meta.url), 'utf8')).not.toMatch(/ComposerModel|chat-model|model\?: ReactNode/)
  // + · MCP · shield … [slot: spacer + model] · talk · mic · send
  const order = ['<ResponsivePopover', '<McpMenu', '<ApprovalShield', '<ModelSlot ', 'aria-label="Talk"', '<MicButton', '<SendButton ']
  const idx = order.map((s) => bar.indexOf(s))
  expect(idx.every((i) => i >= 0)).toBe(true)
  expect([...idx].sort((a, b) => a - b)).toEqual(idx)
  // The slot is the bar's one flex-1 item from a 0 basis, so its measured width is the room the buttons leave.
  expect(slot).toContain('<div ref={slot} data-model-slot="" className="-ml-1 flex min-w-0 flex-1 justify-end">')
  expect(bar.match(/className="[^"]*\bflex-1\b/g) ?? []).toHaveLength(0)
  expect(slot).toContain('const room = useWidth(slot)')
  // Hidden during a voice note, in a HUD composer, and in the broadcast dialog.
  expect(bar).toContain("<ModelSlot session={session} own={ownModel} show={!resolveSession && !broadcast && stage === 'idle'} targetEngine={targetEngine} />")
  // The menu still opens upward.
  expect(readFileSync(new URL('./ModelMenu.tsx', import.meta.url), 'utf8')).toContain('<PopoverContent side="top" align="end"')
})

test('no button is ever hidden or shrunk for room: only the label shortens', () => {
  const bar = barSource()
  expect(bar).not.toMatch(/:hidden|max-sm:hidden|@container|@max-/)
  const menu = readFileSync(new URL('./ModelMenu.tsx', import.meta.url), 'utf8')
  expect(menu).toContain("const QUIET = 'h-8 max-w-full min-w-0'")
})

test('219 §6.1: always-ask entries are named, with where they are set, on a line that opens the Tools sheet', () => {
  const onAlwaysAsk = vi.fn()
  const alwaysAsk = [
    ...['read', 'write', 'send', 'delete'].map((d) => ({ entry: `secret:bw/vw:${d}`, scope: 'every chat' as const })),
    { entry: 'secret_delete', scope: 'every chat' as const },
  ]
  mount({ state: 'off', alwaysAsk, onAlwaysAsk })
  expect(shield().getAttribute('title')).toBe('Approvals off · always ask: vw (Bitwarden): read, write, send, delete; secret_delete')
  click(shield())
  const line = document.querySelector<HTMLElement>('[data-level="always-ask"]')!
  expect(line.textContent).toBe('Always ask: vw (Bitwarden): read, write, send, delete; secret_deleteSet for every chat (Settings › Approvals)')
  click(line)
  expect(onAlwaysAsk).toHaveBeenCalled()
  act(() => root!.unmount())
  mount({ state: 'on', alwaysAsk: [] })
  expect(shield().getAttribute('title')).toBe('Approvals on: asks before risky tools')
  click(shield())
  expect(document.querySelector('[data-level="always-ask"]')).toBeNull()
})

test('context button: the ring fills with the used share and warns from 80 %, danger from 95 %; compact by style, shake, and a two-tap clear', () => {
  vi.useFakeTimers()
  try {
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const onAction = vi.fn()
    const show = (pct: number | null) => act(() => root!.render(h(ContextButtonView, { reading: pct === null ? null : { used: 128_000, limit: 200_000, pct, cache: null, estimated: false }, onAction })))
    const button = () => document.querySelector<HTMLButtonElement>('[data-context-button]')!
    const tone = () => button().className.split(' ').filter((c) => /^text-(fg-tertiary|warning|danger)$/.test(c))
    show(null)
    expect(tone()).toEqual(['text-fg-tertiary'])
    expect(button().querySelector('[data-ring-used]')).toBeNull()
    for (const [pct, want] of [[64, 'text-fg-tertiary'], [79, 'text-fg-tertiary'], [80, 'text-warning'], [94, 'text-warning'], [95, 'text-danger']] as const) {
      show(pct)
      expect(tone(), `${pct}%`).toEqual([want])
    }
    show(64)
    const used = button().querySelector('[data-ring-used]')!.getAttribute('stroke-dasharray')!.split(' ').map(Number)
    expect(used[0]! / used[1]!).toBeCloseTo(0.64)
    click(button())
    expect(document.body.textContent).toContain('128k of 200k · 64%')

    // Compact: one icon button per style, each labelled, ≥ 36 px, running exactly that style.
    const styles = [...document.querySelectorAll<HTMLButtonElement>('[data-compact-style]')]
    expect(styles.map((b) => b.dataset.compactStyle)).toEqual(['snap', 'cut', 'summary'])
    expect(styles.map((b) => b.getAttribute('aria-label'))).toEqual([
      'Compact: snap — keep older turns as images',
      'Compact: cut — drop older turns, keep the recent ones',
      'Compact: summary — fold older turns into a summary',
    ])
    expect(styles.every((b) => b.title === b.getAttribute('aria-label') && b.className.split(' ').includes('size-9'))).toBe(true)
    const caption = () => document.querySelector('[data-compact-caption]')!.textContent
    // The popover focuses its first control on open, so the caption starts on snap; hover moves it, leaving restores the static line.
    expect(caption()).toBe('Snap — keep older turns as images')
    act(() => void styles[2]!.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })))
    expect(caption()).toBe('Summary — fold older turns into a summary')
    act(() => void styles[2]!.dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: document.body })))
    act(() => styles[0]!.blur())
    expect(caption()).toBe('Fold older turns: snap, cut or summary')
    act(() => styles[1]!.focus())
    expect(caption()).toBe('Cut — drop older turns, keep the recent ones')
    act(() => styles[1]!.blur())
    expect(caption()).toBe('Fold older turns: snap, cut or summary')
    for (const b of styles) click(b)
    expect(onAction.mock.calls).toEqual([[{ compact: 'snap' }], [{ compact: 'cut' }], [{ compact: 'summary' }]])
    onAction.mockClear()

    const rows = [...document.querySelectorAll<HTMLElement>('[data-context-action]')]
    expect(rows.map((r) => r.dataset.contextAction)).toEqual(['/shake', '/clear'])
    expect(rows.every((r) => r.className.split(' ').includes('min-h-9'))).toBe(true)
    const clear = rows[1]!
    const armed = () => clear.hasAttribute('data-confirm')

    // Clear: the first tap only arms it; the second within 4 s clears.
    click(clear)
    expect(onAction).not.toHaveBeenCalled()
    expect(armed()).toBe(true)
    expect(clear.className.split(' ')).toContain('bg-danger')
    expect(clear.textContent).toContain('Tap again to clear')
    expect(clear.textContent).toContain('This drops the whole conversation')
    act(() => void vi.advanceTimersByTime(3900))
    click(clear)
    expect(onAction.mock.calls).toEqual([['/clear']])
    expect(armed()).toBe(false)
    onAction.mockClear()

    // It disarms by itself after 4 s: the next tap arms again rather than clearing.
    click(clear)
    act(() => void vi.advanceTimersByTime(4000))
    expect(armed()).toBe(false)
    expect(clear.textContent).toContain('Clear')
    expect(clear.textContent).not.toContain('Tap again')
    click(clear)
    expect(onAction).not.toHaveBeenCalled()
    expect(armed()).toBe(true)

    // Using another row disarms it.
    click(rows[0]!)
    expect(onAction.mock.calls).toEqual([['/shake']])
    expect(armed()).toBe(false)
    onAction.mockClear()

    // Closing the popover disarms it.
    click(clear)
    expect(armed()).toBe(true)
    act(() => void document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })))
    expect(document.querySelector('[data-context-action="/clear"]')).toBeNull()
    click(button())
    const reopened = document.querySelector<HTMLElement>('[data-context-action="/clear"]')!
    expect(reopened.hasAttribute('data-confirm')).toBe(false)
    click(reopened)
    expect(onAction).not.toHaveBeenCalled()
  } finally {
    vi.useRealTimers()
  }
})

test('the composer row\'s icon buttons (+, tools, context, shield) share one box, one glyph size and one stroke', async () => {
  const { COMPOSER_ICON, COMPOSER_ICON_BOX, COMPOSER_ICON_STROKE } = await import('./composer-icons')
  expect(COMPOSER_ICON_BOX.split(' ')).toContain('size-9')
  expect(COMPOSER_ICON).toBe('size-[18px]')
  expect(COMPOSER_ICON_STROKE).toBe(2)
  const read = (f: string) => readFileSync(new URL(f, import.meta.url), 'utf8')
  const composer = read('./Composer.tsx')
  const mcp = read('./McpMenu.tsx')
  const meta = read('./ComposerMeta.tsx')
  expect(composer).toContain('<Plus className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} />')
  expect(composer).toContain("className={cn(COMPOSER_ICON_BOX, 'text-fg-secondary', stage !== 'idle' && 'hidden')}")
  expect(mcp).toContain('<FunctionIcon className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE} />')
  expect(mcp).toContain("className={cn(COMPOSER_ICON_BOX, 'text-fg-secondary', className)}")
  expect(meta).toContain('<Icon className={COMPOSER_ICON} strokeWidth={COMPOSER_ICON_STROKE}')
  expect(meta).toContain('<ContextRing pct={pct} className={COMPOSER_ICON} />')
  expect(meta.match(/className=\{cn\(COMPOSER_ICON_BOX, 'grid place-items-center/g)).toHaveLength(2)
  expect(mcp).not.toMatch(/size-5/)
})

test('ContextButtonView keeps the context meter for harness sessions but disables native-only actions with a tooltip', () => {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const onAction = vi.fn()
  act(() =>
    root!.render(
      h(ContextButtonView, {
        reading: { used: 42_000, limit: 200_000, pct: 21, cache: null, estimated: false },
        onAction,
        agent: 'omp',
        open: true,
      }),
    ),
  )
  expect(document.body.textContent).toContain('42k of 200k')
  const reason = 'not available for omp sessions'
  const compactButtons = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-compact-style]'))
  expect(compactButtons).toHaveLength(3)
  for (const btn of compactButtons) {
    expect(btn.disabled).toBe(true)
    expect(btn.title).toBe(reason)
  }
  const shake = document.querySelector<HTMLButtonElement>('[data-context-action="/shake"]')!
  const clear = document.querySelector<HTMLButtonElement>('[data-context-action="/clear"]')!
  expect(shake.disabled).toBe(true)
  expect(shake.title).toBe(reason)
  expect(clear.disabled).toBe(true)
  expect(clear.title).toBe(reason)
  click(shake)
  click(clear)
  expect(onAction).not.toHaveBeenCalled()
})

test('ContextButtonView with no session (new chat) renders an empty ring and disables all actions with a pre-chat caption', () => {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const onAction = vi.fn()
  act(() =>
    root!.render(
      h(ContextButtonView, {
        reading: null,
        hasSession: false,
        onAction,
        open: true,
      }),
    ),
  )
  const button = document.querySelector<HTMLButtonElement>('[data-context-button]')!
  expect(button.querySelector('[data-ring-used]')).toBeNull()
  const reason = 'Available once the chat starts'
  const compactButtons = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-compact-style]'))
  expect(compactButtons).toHaveLength(3)
  for (const btn of compactButtons) {
    expect(btn.disabled).toBe(true)
    expect(btn.title).toBe(reason)
  }
  expect(document.querySelector('[data-compact-caption]')!.textContent).toBe(reason)
  const shake = document.querySelector<HTMLButtonElement>('[data-context-action="/shake"]')!
  const clear = document.querySelector<HTMLButtonElement>('[data-context-action="/clear"]')!
  expect(shake.disabled).toBe(true)
  expect(shake.title).toBe(reason)
  expect(shake.textContent).toContain(reason)
  expect(clear.disabled).toBe(true)
  expect(clear.title).toBe(reason)
  expect(clear.textContent).toContain(reason)
  click(shake)
  click(clear)
  expect(onAction).not.toHaveBeenCalled()
})

const discoveryDoc = (methods: string[]) =>
  ({
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [], events: [] },
  }) as never

test('ApprovalShield with session=null shows machine default, updates draft approvals on pick, and resets to null on default', async () => {
  const get_approvals = vi.fn(async (_session: string | null) => ({ global: true, session: true }))
  const set_approvals = vi.fn(async () => ({ global: true, session: true }))
  const get_always_ask = vi.fn(async () => ({ global: [], session: [], inherited: [] }))
  const mesh_status = vi.fn(async () => ({ self_id: 'self', self_name: 'This Mac', peers: [] }))
  const fakeApi = { get_approvals, set_approvals, get_always_ask, mesh_status } as unknown as Api
  const methods = ['get_approvals', 'get_always_ask', 'mesh_status']
  useConnection.setState({
    api: fakeApi,
    info: { approvals: { global: true, session: true } } as never,
    discovery: { phase: 'ready', capabilities: null, document: discoveryDoc(methods), unavailable: new Set() },
  })
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(ApprovalShield, { session: null })))
  })
  await vi.waitFor(() => expect(get_approvals).toHaveBeenCalledWith(null))

  // Starts on machine default (on).
  expect(shield().dataset.shield).toBe('on')
  click(shield())
  let levels = [...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
  expect(levels.map((l) => l.textContent)).toEqual(['Ask before risky tools', 'Never ask (off)', 'Machine default (on)'])
  expect(levels.find((l) => l.getAttribute('aria-checked') === 'true')?.dataset.level).toBe('default')

  // Pick off -> draft setting becomes false, shield flips to off, no live RPC sent.
  click(levels.find((l) => l.dataset.level === 'off')!)
  expect(useDrafts.getState().settings.approvals).toBe(false)
  expect(set_approvals).not.toHaveBeenCalled()
  expect(shield().dataset.shield).toBe('off')

  // Reopen -> off is checked, default option still displays machine default (on).
  click(shield())
  levels = [...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
  expect(levels.find((l) => l.getAttribute('aria-checked') === 'true')?.dataset.level).toBe('off')
  expect(levels.find((l) => l.dataset.level === 'default')?.textContent).toBe('Machine default (on)')

  // Pick default -> draft setting becomes null, shield returns to on.
  click(levels.find((l) => l.dataset.level === 'default')!)
  expect(useDrafts.getState().settings.approvals).toBeNull()
  expect(shield().dataset.shield).toBe('on')
})

test('ApprovalShield with session=null falls back to info.approvals when get_approvals is unavailable', async () => {
  const fakeApi = { get_approvals: vi.fn(), get_always_ask: vi.fn(), mesh_status: vi.fn() } as unknown as Api
  useConnection.setState({
    api: fakeApi,
    info: { approvals: { global: false, session: false } } as never,
    discovery: { phase: 'ready', capabilities: null, document: discoveryDoc([]), unavailable: new Set() },
  })
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(ApprovalShield, { session: null })))
  })
  expect(shield().dataset.shield).toBe('off')
  click(shield())
  const levels = [...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
  expect(levels.find((l) => l.dataset.level === 'default')?.textContent).toBe('Machine default (off)')
  expect(levels.find((l) => l.getAttribute('aria-checked') === 'true')?.dataset.level).toBe('default')

  click(levels.find((l) => l.dataset.level === 'on')!)
  expect(useDrafts.getState().settings.approvals).toBe(true)
  expect(shield().dataset.shield).toBe('on')
})

test('ApprovalShield with session=null reads approvals from a remote draft target via engine_call and labels the owner', async () => {
  const engine_call = vi.fn(async (_engine: string, method: string) => (method === 'get_approvals' ? { global: false, session: false } : null))
  const mesh_status = vi.fn(async () => ({ self_id: 'self', self_name: 'This Mac', peers: [{ id: 'p50', name: 'Studio', reachable: true }] }))
  const fakeApi = { engine_call, mesh_status, get_approvals: vi.fn(), get_always_ask: vi.fn() } as unknown as Api
  const methods = ['get_approvals', 'engine_call', 'mesh_status']
  useDraftTarget.getState().set({ engine: 'p50' })
  useConnection.setState({
    api: fakeApi,
    info: { approvals: { global: true, session: true } } as never,
    discovery: { phase: 'ready', capabilities: null, document: discoveryDoc(methods), unavailable: new Set() },
  })
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(ApprovalShield, { session: null })))
  })
  await vi.waitFor(() => expect(engine_call).toHaveBeenCalledWith('p50', 'get_approvals', { session: null }))
  await vi.waitFor(() => expect(shield().dataset.shield).toBe('off'))
  click(shield())
  const levels = [...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
  expect(levels.find((l) => l.dataset.level === 'default')?.textContent).toBe('Studio default (off)')
})

test('183 §12.2: ApprovalShield on a session owned elsewhere shows only the owner\'s reading and follows its ApprovalsChanged', async () => {
  const get_approvals = vi.fn(async (_session: string | null) => ({ global: true, session: false, pin: false }))
  const list_sessions = vi.fn(async () => [{ id: 'remote', owner: 'p50', here: false }])
  const get_always_ask = vi.fn(async () => ({ global: [], session: [], inherited: [] }))
  const mesh_status = vi.fn(async () => ({ self_id: 'self', self_name: 'This Mac', peers: [{ id: 'p50', name: 'Studio', reachable: true }] }))
  const fakeApi = { get_approvals, list_sessions, get_always_ask, mesh_status } as unknown as Api
  const methods = ['get_approvals', 'get_always_ask', 'mesh_status', 'list_sessions']
  // This machine asks; the owner's pin is off. Neither the shield's key nor its fallback may use this machine's switch.
  useConnection.setState({
    api: fakeApi,
    info: { approvals: { global: true, session: true } } as never,
    discovery: { phase: 'ready', capabilities: null, document: discoveryDoc(methods), unavailable: new Set() },
  })
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(h(QueryClientProvider, { client: qc }, h(ApprovalShield, { session: 'remote' })))
  })
  await vi.waitFor(() => expect(get_approvals).toHaveBeenCalledWith('remote'))
  await vi.waitFor(() => expect(shield().dataset.shield).toBe('off'))
  expect(qc.getQueryData(['approvals', 'remote'])).toEqual({ global: true, session: false, pin: false })

  // Another client (on the owner, or relayed from it) turns approvals on: the shield follows without a refetch.
  await act(async () => applyApprovalsChanged(qc, { session: 'remote', state: { global: true, session: true, pin: true } }))
  await vi.waitFor(() => expect(shield().dataset.shield).toBe('on'))
  click(shield())
  const levels = [...document.querySelectorAll<HTMLButtonElement>('[role="radio"]')]
  expect(levels.find((l) => l.getAttribute('aria-checked') === 'true')?.dataset.level).toBe('on')
  expect(levels.find((l) => l.dataset.level === 'default')?.textContent).toBe('Studio default (on)')
  expect(get_approvals).toHaveBeenCalledTimes(1)
})

test('tailTone: muted below the low mark, normal from the low mark up, never warning or danger', () => {
  expect(tailTone(0, 24_000, 64_000)).toBe('text-fg-tertiary')
  expect(tailTone(12_000, 24_000, 64_000)).toBe('text-fg-tertiary')
  expect(tailTone(23_999, 24_000, 64_000)).toBe('text-fg-tertiary')
  expect(tailTone(24_000, 24_000, 64_000)).toBe('text-fg-secondary')
  expect(tailTone(48_000, 24_000, 64_000)).toBe('text-fg-secondary')
  expect(tailTone(64_000, 24_000, 64_000)).toBe('text-fg-secondary')
  expect(tailTone(80_000, 24_000, 64_000)).toBe('text-fg-secondary')
  expect(tailTone(24_000, null, null)).toBe('text-fg-tertiary')
  expect(tailTone(0, 0, 64_000)).toBe('text-fg-tertiary')
})

test('formatTail and formatLogIndexState format bytes and index readiness', () => {
  expect(formatTail(24_000, 64_000)).toBe('24 / 64 KB')
  expect(formatTail(24_000, null)).toBe('24 KB')
  expect(formatLogIndexState({ state: 'ready', percent: 100 })).toBe('ready')
  expect(formatLogIndexState({ state: 'building', percent: 42 })).toBe('building 42 %')
  expect(formatLogIndexState({ state: 'rebuilding', percent: 75 })).toBe('rebuilding 75 %')
  expect(formatLogIndexState({ state: 'off', percent: 0 })).toBe('off')
  expect(formatLogIndexState({ state: 'error', percent: 0 })).toBe('error')
})

test('ContextPopoverBody renders mode-specific rows per mode (renderToStaticMarkup): Log, Fractal, scaled, and Epochs', () => {
  const noop = () => undefined

  const logReading: TailContextReading = {
    mode: 'log',
    tailBytes: 24_000,
    tailLow: 24_000,
    tailHigh: 64_000,
    pct: 38,
    generation: 3,
    viewLines: 12,
    viewBytes: 4_800,
    logStatus: { state: 'ready', percent: 100, rows: 120, sessions: 3, bytes: 8_192, path: '/tmp/log.db', last_optimize: null, error: null },
  }
  const logHtml = renderToStaticMarkup(h(ContextPopoverBody, { reading: logReading, onAction: noop }))
  expect(logHtml).toContain('data-context-mode="log"')
  expect(logHtml).toContain('>Log<')
  expect(logHtml).toContain('Tail')
  expect(logHtml).toContain('24 / 64 KB')
  expect(logHtml).toContain('role="meter"')
  expect(logHtml).toContain('data-tail-low-mark=""')
  expect(logHtml).toContain('Trims so far')
  expect(logHtml).toContain('>3<')
  expect(logHtml).toContain('Markers')
  expect(logHtml).toContain('>12<')
  expect(logHtml).toContain('Log index')
  expect(logHtml).toContain('ready')
  expect(logHtml).toContain('Trim now')
  expect(logHtml).toContain('Open context panel')
  expect(logHtml).toContain('Clear')
  expect(logHtml).not.toContain('data-compact-style')
  expect(logHtml).not.toContain('Shake…')

  // Building index state + scaled mode without marks (no meter bar)
  const logBuildingScaled: TailContextReading = {
    ...logReading,
    tailLow: null,
    tailHigh: null,
    pct: null,
    logStatus: { state: 'building', percent: 42, rows: 10, sessions: 1, bytes: 512, path: '/tmp/log.db', last_optimize: null, error: null },
  }
  const scaledHtml = renderToStaticMarkup(h(ContextPopoverBody, { reading: logBuildingScaled, onAction: noop }))
  expect(scaledHtml).toContain('24 KB')
  expect(scaledHtml).not.toContain('role="meter"')
  expect(scaledHtml).toContain('building 42 %')

  // Fractal (endless) mode
  const fractalReading: TailContextReading = {
    mode: 'endless',
    tailBytes: 48_000,
    tailLow: 24_000,
    tailHigh: 64_000,
    pct: 75,
    generation: 5,
    viewLines: 71,
    viewBytes: 61_000,
  }
  const fractalHtml = renderToStaticMarkup(h(ContextPopoverBody, { reading: fractalReading, onAction: noop }))
  expect(fractalHtml).toContain('data-context-mode="endless"')
  expect(fractalHtml).toContain('>Fractal<')
  expect(fractalHtml).toContain('48 / 64 KB')
  expect(fractalHtml).toContain('Trims so far')
  expect(fractalHtml).toContain('>5<')
  expect(fractalHtml).toContain('View')
  expect(fractalHtml).toContain('71 lines · 61 kB')
  expect(fractalHtml).not.toContain('Markers')
  expect(fractalHtml).not.toContain('Log index')
  expect(fractalHtml).toContain('Trim now')
  expect(fractalHtml).toContain('Open context panel')
  expect(fractalHtml).toContain('Clear')
  expect(fractalHtml).not.toContain('data-compact-style')
  expect(fractalHtml).not.toContain('Shake…')

  // Epochs mode unchanged
  const epochsHtml = renderToStaticMarkup(
    h(ContextPopoverBody, {
      reading: { used: 128_000, limit: 200_000, pct: 64, cache: null, estimated: false },
      onAction: noop,
    }),
  )
  expect(epochsHtml).toContain('128k of 200k · 64%')
  expect(epochsHtml).toContain('data-compact-style="snap"')
  expect(epochsHtml).toContain('data-compact-style="cut"')
  expect(epochsHtml).toContain('data-compact-style="summary"')
  expect(epochsHtml).toContain('Shake…')
  expect(epochsHtml).toContain('Clear')
  expect(epochsHtml).not.toContain('Trim now')
  expect(epochsHtml).not.toContain('Open context panel')
})

test('ContextButtonView in Log and Fractal modes uses tail tone (never alarm), fills ring, and wires Trim now / Open context panel / Clear', () => {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const onAction = vi.fn()
  const show = (reading: TailContextReading) => act(() => root!.render(h(ContextButtonView, { reading, onAction })))
  const button = () => document.querySelector<HTMLButtonElement>('[data-context-button]')!
  const tone = () => button().className.split(' ').filter((c) => /^text-(fg-tertiary|fg-secondary|warning|danger)$/.test(c))

  const base: TailContextReading = {
    mode: 'log',
    tailBytes: 12_000,
    tailLow: 24_000,
    tailHigh: 64_000,
    pct: 19,
    generation: 1,
    viewLines: 4,
    viewBytes: 2_000,
    logStatus: { state: 'ready', percent: 100, rows: 40, sessions: 2, bytes: 2048, path: '/tmp/log.db', last_optimize: null, error: null },
  }

  // Below low mark -> muted
  show(base)
  expect(tone()).toEqual(['text-fg-tertiary'])
  expect(button().getAttribute('aria-label')).toBe('Log · Tail 12 / 64 KB (19%)')

  // At/above low mark and even at 100% -> normal, never warning or danger
  show({ ...base, tailBytes: 64_000, pct: 100 })
  expect(tone()).toEqual(['text-fg-secondary'])
  const used = button().querySelector('[data-ring-used]')!.getAttribute('stroke-dasharray')!.split(' ').map(Number)
  expect(used[0]! / used[1]!).toBeCloseTo(1)

  click(button())
  expect(document.querySelector('[data-compact-style]')).toBeNull()
  const trim = document.querySelector<HTMLButtonElement>('[data-context-action="/compact"]')!
  const panel = document.querySelector<HTMLButtonElement>('[data-context-action="open-panel"]')!
  const clear = document.querySelector<HTMLButtonElement>('[data-context-action="/clear"]')!
  click(trim)
  expect(onAction).toHaveBeenCalledWith('/compact')
  click(panel)
  expect(onAction).toHaveBeenCalledWith('open-panel')
  onAction.mockClear()
  // Clear still requires two taps.
  click(clear)
  expect(onAction).not.toHaveBeenCalled()
  click(clear)
  expect(onAction).toHaveBeenCalledWith('/clear')
})

test('ContextButton in Log mode trims via api.compact(session, null), invalidates sessionMemory, and opens memory tile', async () => {
  const openTileSpy = vi.spyOn(tilesOpen, 'openMemoryTile').mockReturnValue('memory:s1')
  try {
    const compact = vi.fn(async () => 0)
    const session_memory = vi.fn(async () => ({
      mode: 'log',
      model: '',
      model_override: null,
      model_source: '',
      effort: null,
      effort_override: null,
      view: [{ id: 1, n: 4, level: 0, text: '<log seq="1-4">m</log>', mechanical: false }],
      view_bytes: 16_000,
      units: 4,
      unbuilt: 0,
      settling: false,
      backfill: null,
      backlog: null,
      stalled: null,
      spend_today_usd: 0,
      stats: { calls: 0, input_tokens: 0, cache_read_tokens: 0, output_tokens: 0, usd_estimate: 0, guard_trips: { copy: 0, grounding: 0, status: 0, format: 0, empty: 0, size: 0 } },
      tail_bytes: 40_000,
      tail_low: 24_000,
      tail_high: 64_000,
      tail_mode: 'fixed',
      tail_override: null,
      generation: 2,
      drafts: 0,
      profile: 'standard',
      profile_reason: '',
      ledger: null,
      zooms: 0,
      tools_pending: false,
    }))
    const list_sessions = vi.fn(async () => [{ id: 's1', memory: 'log' }])
    const log_index_status = vi.fn(async () => ({ state: 'ready', percent: 100, rows: 10, bytes: 1024, path: '/tmp/log.db', error: null }))
    const fakeApi = { compact, session_memory, list_sessions, log_index_status } as unknown as Api
    useConnection.setState({
      api: fakeApi,
      info: null,
      discovery: {
        phase: 'ready',
        capabilities: null,
        document: discoveryDoc(['list_sessions', 'session_memory', 'log_index_status', 'compact']),
        unavailable: new Set(),
      },
    })
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    await act(async () => {
      root!.render(
        h(
          QueryClientProvider,
          { client: qc },
          h(TileHost.Provider, { value: 's1' }, h(ContextButton, { session: 's1' })),
        ),
      )
    })
    const button = () => document.querySelector<HTMLButtonElement>('[data-context-button]')!
    await vi.waitFor(() => expect(button().getAttribute('aria-label')).toBe('Log · Tail 40 / 64 KB (63%)'))
    expect(session_memory).toHaveBeenCalledTimes(1)

    click(button())
    click(document.querySelector<HTMLButtonElement>('[data-context-action="/compact"]')!)
    await vi.waitFor(() => expect(compact).toHaveBeenCalledWith('s1', null))
    await vi.waitFor(() => expect(session_memory).toHaveBeenCalledTimes(2))

    click(button())
    click(document.querySelector<HTMLButtonElement>('[data-context-action="open-panel"]')!)
    expect(openTileSpy).toHaveBeenCalledWith('s1')
  } finally {
    openTileSpy.mockRestore()
  }
})

test('ContextButtonView on mobile opens a bottom Sheet and shows touch-visible labels for Snap, Cut, and Summary', () => {
  const origMatchMedia = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: query.includes('max-width: 767px') || query.includes('pointer: coarse'),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as unknown as typeof window.matchMedia
  try {
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const onAction = vi.fn()
    act(() =>
      root!.render(
        h(ContextButtonView, {
          reading: { used: 100_000, limit: 200_000, pct: 50, cache: null, estimated: false },
          onAction,
          open: true,
        }),
      ),
    )
    expect(document.querySelector('[data-slot="sheet-content"]')).not.toBeNull()
    const styles = [...document.querySelectorAll<HTMLButtonElement>('[data-compact-style]')]
    expect(styles.map((b) => b.dataset.compactStyle)).toEqual(['snap', 'cut', 'summary'])
    expect(styles.every((b) => b.className.split(/\s+/).includes('min-h-11'))).toBe(true)
    expect(styles[0]!.textContent).toContain('Snap')
    expect(styles[0]!.textContent).toContain('keep older turns as images')
    expect(styles[1]!.textContent).toContain('Cut')
    expect(styles[1]!.textContent).toContain('drop older turns, keep the recent ones')
    expect(styles[2]!.textContent).toContain('Summary')
    expect(styles[2]!.textContent).toContain('fold older turns into a summary')
    click(styles[1]!)
    expect(onAction).toHaveBeenCalledWith({ compact: 'cut' })
  } finally {
    window.matchMedia = origMatchMedia
  }
})

test('rotating a phone portrait -> landscape -> portrait with the Context popover body open keeps ContextActions hooks stable (useTouchLayout, not the short-circuited pair)', async () => {
  const view = phone({ w: 390, h: 844 })
  const errors = vi.spyOn(console, 'error').mockImplementation(() => undefined)
  try {
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const reading = { used: 128_000, limit: 200_000, pct: 64, cache: null, estimated: false }
    act(() => root!.render(h(ContextPopoverBody, { reading, onAction: () => undefined })))
    const snap = () => host!.querySelector('[data-compact-style="snap"]')
    expect(snap()).not.toBeNull()
    for (const [w, h] of [[844, 390], [390, 844], [844, 390], [390, 844]] as const) {
      await view.rotate(w, h)
      expect(snap(), `${w}x${h}`).not.toBeNull()
    }
    expect(errors.mock.calls.flat().join('\n')).not.toMatch(/hooks/i)
  } finally {
    errors.mockRestore()
    view.restore()
  }
})

/** Parse a CSS pixel length (returns `NaN` if absent or non-px). */
function parsePx(value: string): number {
  const m = /^(-?\d+(?:\.\d+)?)px$/.exec(value.trim())
  return m ? Number(m[1]) : Number.NaN
}

/**
 * Resolve any Tailwind height/min-height utility classes (`h-full`, `h-px`, `h-2`, `h-[6px]`, `min-h-*`) to px
 * so class-based heights cannot silently exceed the bar's height.
 */
function parseClassHeightsPx(className: string, containerHeightPx: number): number[] {
  const heights: number[] = []
  for (const token of className.trim().split(/\s+/).filter(Boolean)) {
    const base = token.includes(':') ? token.slice(token.lastIndexOf(':') + 1) : token
    if (base === 'h-full' || base === 'min-h-full') {
      heights.push(containerHeightPx)
      continue
    }
    if (base === 'h-px' || base === 'min-h-px') {
      heights.push(1)
      continue
    }
    const arb = /^(?:min-)?h-\[(-?\d+(?:\.\d+)?)px\]$/.exec(base)
    if (arb) {
      heights.push(Number(arb[1]))
      continue
    }
    const scale = /^(?:min-)?h-(\d+(?:\.\d+)?)$/.exec(base)
    if (scale) {
      heights.push(Number(scale[1]) * 4)
    }
  }
  return heights
}

/** Resolve the tick's top offset in px from inline `style.top` or Tailwind `top-*` / `inset-y-*` classes. */
function parseTopOffsetPx(el: HTMLElement): number {
  if (el.style.top) {
    const px = parsePx(el.style.top)
    if (!Number.isNaN(px)) return px
  }
  for (const token of el.className.trim().split(/\s+/).filter(Boolean)) {
    const base = token.includes(':') ? token.slice(token.lastIndexOf(':') + 1) : token
    if (base === 'top-0' || base === 'inset-y-0') return 0
    if (base === 'top-px' || base === 'inset-y-px') return 1
    if (base === '-top-px' || base === '-inset-y-px') return -1
    const arb = /^(-?)(?:top|inset-y)-\[(-?\d+(?:\.\d+)?)px\]$/.exec(base)
    if (arb) return (arb[1] === '-' ? -1 : 1) * Number(arb[2])
    const scale = /^(-?)(?:top|inset-y)-(\d+(?:\.\d+)?)$/.exec(base)
    if (scale) return (scale[1] === '-' ? -1 : 1) * Number(scale[2]) * 4
  }
  return Number.NaN
}

const EXPECTED_PACE_TONE_CLASSES: Record<PaceTone, { fill: string; text: string }> = {
  muted: { fill: 'bg-fg-tertiary', text: 'text-fg-tertiary' },
  amber: { fill: 'bg-[var(--share-amber)]', text: 'text-[var(--share-amber)]' },
  red: { fill: 'bg-danger', text: 'text-danger' },
}

type PaceTickCase = {
  name: string
  used: number
  elapsed: number
  tone: PaceTone
  pctText: string
  expectedFillPct: number
  windowId: string
  limitTone: LimitTone
  phone320?: boolean
}

const PACE_TICK_CASES: readonly PaceTickCase[] = [
  {
    name: 'under pace (30% used, 50% elapsed, muted)',
    used: 0.3,
    elapsed: 0.5,
    tone: 'muted',
    pctText: '30%',
    expectedFillPct: 30,
    windowId: 'seven_day',
    limitTone: 'ok',
  },
  {
    name: 'on pace (50% used, 50% elapsed, muted)',
    used: 0.5,
    elapsed: 0.5,
    tone: 'muted',
    pctText: '50%',
    expectedFillPct: 50,
    windowId: 'seven_day',
    limitTone: 'ok',
  },
  {
    name: 'ahead of pace (60% used, 50% elapsed, amber)',
    used: 0.6,
    elapsed: 0.5,
    tone: 'amber',
    pctText: '60%',
    expectedFillPct: 60,
    windowId: 'seven_day',
    limitTone: 'ok',
  },
  {
    name: 'well ahead of pace (78% used, 50% elapsed, red)',
    used: 0.78,
    elapsed: 0.5,
    tone: 'red',
    pctText: '78%',
    expectedFillPct: 78,
    windowId: 'seven_day',
    limitTone: 'ok',
  },
  {
    name: '5-hour window (70% used, 0.633 elapsed, amber)',
    used: 0.7,
    elapsed: 0.633,
    tone: 'amber',
    pctText: '70%',
    expectedFillPct: 70,
    windowId: 'five_hour',
    limitTone: 'ok',
  },
  {
    name: '0% used at 0 elapsed (muted)',
    used: 0,
    elapsed: 0,
    tone: 'muted',
    pctText: '0%',
    expectedFillPct: 0,
    windowId: 'seven_day',
    limitTone: 'ok',
  },
  {
    name: '100% used at elapsed 1 (red)',
    used: 1,
    elapsed: 1,
    tone: 'red',
    pctText: '100%',
    expectedFillPct: 100,
    windowId: 'seven_day',
    limitTone: 'limited',
  },
  {
    name: 'used overshoot above 1 (1.2 clamps to 100%, red)',
    used: 1.2,
    elapsed: 0.5,
    tone: 'red',
    pctText: '120%',
    expectedFillPct: 100,
    windowId: 'seven_day',
    limitTone: 'limited',
  },
  {
    name: 'elapsed 0 edge with usage (25% used, 0 elapsed, red)',
    used: 0.25,
    elapsed: 0,
    tone: 'red',
    pctText: '25%',
    expectedFillPct: 25,
    windowId: 'five_hour',
    limitTone: 'ok',
  },
  {
    name: 'elapsed 1 edge with partial usage (40% used, 1 elapsed, muted)',
    used: 0.4,
    elapsed: 1,
    tone: 'muted',
    pctText: '40%',
    expectedFillPct: 40,
    windowId: 'five_hour',
    limitTone: 'ok',
  },
  {
    name: 'narrow phone layout (320px container, mobile viewport, 100% used, 0.4 elapsed, red)',
    used: 1,
    elapsed: 0.4,
    tone: 'red',
    pctText: '100%',
    expectedFillPct: 100,
    windowId: 'five_hour',
    limitTone: 'limited',
    phone320: true,
  },
]

test.each(PACE_TICK_CASES)('ComposerMeta pace bar: $name', (c) => {
  const mobile = c.phone320 ? phone({ w: 320, h: 568 }) : null
  try {
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    const metaNode = h(ComposerMeta, {
      session: 's1',
      meta: {
        limit: {
          text: `${c.windowId === 'five_hour' ? '5h' : '7d'} ${c.pctText} · Mon 09:00`,
          tone: c.limitTone,
          title: `Limit · ${c.pctText} used · resets Mon 09:00`,
          ariaLabel: `Claude · subscription · Limit · ${c.pctText} used · resets Mon 09:00`,
          windowId: c.windowId,
          rowId: 'anthropic:oauth',
          pace: {
            used: c.used,
            elapsed: c.elapsed,
            tone: c.tone,
            pctText: c.pctText,
          },
        },
      },
    })
    // Mirror Composer.tsx's composer box wrapper (`data-composer=""`) on a 320px phone width when `phone320` is set.
    const tree = c.phone320
      ? h(
          'div',
          {
            'data-composer': '',
            className: 'relative w-[320px] rounded-2xl border border-border-subtle bg-elevated px-3 pt-1 pb-2 shadow-sm',
            style: { width: '320px' },
          },
          metaNode,
        )
      : metaNode
    act(() => root!.render(tree))

    const button = host.querySelector<HTMLButtonElement>('[data-meta="limit"]')!
    const bar = host.querySelector<HTMLElement>('[data-pace-bar]')!
    const fill = host.querySelector<HTMLElement>('[data-pace-fill]')!
    const tick = host.querySelector<HTMLElement>('[data-pace-tick]')!
    const pct = host.querySelector<HTMLElement>('[data-pace-pct]')!

    expect(button).not.toBeNull()
    expect(bar).not.toBeNull()
    expect(fill).not.toBeNull()
    expect(tick).not.toBeNull()
    expect(pct.textContent).toBe(c.pctText)

    // 1. Tick height <= bar height (inline dimensions + any class-based heights).
    const barHeight = parsePx(bar.style.height)
    const tickHeight = parsePx(tick.style.height)
    expect(barHeight).toBeGreaterThan(0)
    expect(tickHeight).toBeGreaterThan(0)
    // Owner constraint: tick must never be taller than the bar it crosses.
    expect(tickHeight).toBeLessThanOrEqual(barHeight)
    for (const hPx of parseClassHeightsPx(tick.className, barHeight)) {
      expect(hPx).toBeLessThanOrEqual(barHeight)
    }
    expect(tick.className).not.toMatch(/(^|\s)(?:min-)?h-(?:screen|dvh|svh|lvh|auto)\b/)

    // 2. Tick top offset >= 0 and top + height <= bar height (no vertical overhang above or below).
    expect(tick.className).not.toMatch(/(^|\s)-(top|bottom|inset-y)-/)
    const tickTop = parseTopOffsetPx(tick)
    expect(Number.isFinite(tickTop)).toBe(true)
    expect(tickTop).toBeGreaterThanOrEqual(0)
    expect(tickTop + tickHeight).toBeLessThanOrEqual(barHeight)

    // 3. Tick sits inside the bar horizontally (left in 0..100% and never spills past right edge at elapsed = 1).
    const barWidth = parsePx(bar.style.width)
    const tickWidth = parsePx(tick.style.width)
    expect(barWidth).toBeGreaterThan(0)
    expect(tickWidth).toBeGreaterThan(0)
    const leftRaw = tick.style.left.trim()
    const tickLeftPx = leftRaw.endsWith('%') ? (Number.parseFloat(leftRaw) / 100) * barWidth : parsePx(leftRaw)
    expect(Number.isFinite(tickLeftPx)).toBe(true)
    const tickLeftPct = (tickLeftPx / barWidth) * 100
    expect(tickLeftPct).toBeGreaterThanOrEqual(0)
    expect(tickLeftPct).toBeLessThanOrEqual(100)
    expect(tickLeftPx).toBeGreaterThanOrEqual(0)
    expect(tickLeftPx + tickWidth).toBeLessThanOrEqual(barWidth + 1e-6)
    if (c.elapsed <= 0) expect(tickLeftPx).toBe(0)
    if (c.elapsed >= 1) expect(tickLeftPx).toBeCloseTo(barWidth - tickWidth, 2)

    // 4. Bar keeps overflow-hidden.
    const barClasses = bar.className.split(/\s+/)
    expect(barClasses).toContain('overflow-hidden')
    if (c.phone320) {
      const box = host.querySelector<HTMLElement>('[data-composer]')!
      expect(parsePx(box.style.width)).toBe(320)
      expect(barClasses).toContain('shrink-0')
      expect(barWidth).toBeLessThanOrEqual(320)
    }

    // 5. Fill width equals the used percentage, clamped to 0–100%.
    expect(fill.style.width).toBe(`${c.expectedFillPct}%`)
    const fillPctNum = Number.parseFloat(fill.style.width)
    expect(fillPctNum).toBeGreaterThanOrEqual(0)
    expect(fillPctNum).toBeLessThanOrEqual(100)

    // 6. Tone attribute and classes match the case.
    const expectedTone = EXPECTED_PACE_TONE_CLASSES[c.tone]
    expect(button.dataset.paceTone).toBe(c.tone)
    expect(fill.className.split(/\s+/)).toContain(expectedTone.fill)
    expect(button.className.split(/\s+/)).toContain(expectedTone.text)
  } finally {
    mobile?.restore()
  }
})

test('ComposerMeta pace bar: no bar or tick renders when pace is null or window period is unknown', () => {
  const now = new Date(2026, 11, 17, 12, 30, 0).getTime()
  const unknownPace = resolveWindowPace(
    { id: 'primary', label: 'Window', used_fraction: 0.42, resets_at_ms: now + 3_600_000, window_secs: null, history: [] },
    now,
  )
  expect(unknownPace).toBeNull()

  for (const pace of [null, unknownPace] as const) {
    host = document.createElement('div')
    document.body.append(host)
    root = createRoot(host)
    act(() =>
      root!.render(
        h(ComposerMeta, {
          session: 's1',
          meta: {
            limit: {
              text: 'Window 42% · 13:30',
              tone: 'ok',
              title: 'Window limit · 42% used · resets 13:30',
              ariaLabel: 'ChatGPT · Codex usage limit Window 42% · 13:30',
              windowId: 'primary',
              rowId: 'openai:oauth',
              pace,
            },
          },
        }),
      ),
    )

    const button = host.querySelector<HTMLButtonElement>('[data-meta="limit"]')!
    expect(button).not.toBeNull()
    expect(button.textContent).toBe('Window 42% · 13:30')
    expect(button.dataset.paceTone).toBeUndefined()
    expect(host.querySelector('[data-pace-bar]')).toBeNull()
    expect(host.querySelector('[data-pace-fill]')).toBeNull()
    expect(host.querySelector('[data-pace-tick]')).toBeNull()
    expect(host.querySelector('[data-pace-pct]')).toBeNull()

    act(() => root!.unmount())
    host.remove()
    root = null
    host = null
  }
})
