// Multi-composer focus routing: with a session composer and a terminal composer (or two composers) mounted at once,
// Mod+D (⌘D / Ctrl+D) dictation, streamed transcripts, focus-composer, and attach events must route ONLY to the focused composer —
// never mirroring into another mounted composer.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, expect, type Mock, test, vi } from 'vitest'
import { TerminalComposer } from '@/components/cloud/TerminalComposer'
import { TileHost } from '@/components/tiles/host'
import { TooltipProvider } from '@/components/ui/tooltip'
import { attachTo } from '@/lib/attach'
import { isApple } from '@/lib/chord'
import * as dictation from '@/lib/dictation'
import { EMPTY, useDrafts } from '@/lib/drafts'
import { useHotkeys } from '@/lib/hotkeys'
import { notify } from '@/lib/notify'
import { usePanes } from '@/lib/panes'
import type * as Rpc from '@/lib/rpc'
import { fallback, useShortcuts } from '@/lib/shortcuts'
import type { VoiceEvent } from '@/rpc/bindings/event.voice_2eevents.output'
import type { ModelState } from '@/rpc/bindings/method.talk.output'
import { useSessions } from '@/store/sessions'
import { Composer } from './Composer'
import { FRESH } from './slash'

const h0 = vi.hoisted(() => {
  const calls = { dictation_start: vi.fn(), dictation_stop: vi.fn(), send_input: vi.fn(), steer: vi.fn(), cancel: vi.fn() }
  const rest = new Map<string, Mock>()
  const api = new Proxy(calls as Record<string, Mock>, {
    get: (t, k: string) => {
      if (k in t) return t[k]
      if (!rest.has(k)) rest.set(k, vi.fn(async () => (k.startsWith('list_') ? [] : null)))
      return rest.get(k)
    },
  })
  return { calls, api, voice: new Map<string, (e: unknown) => void>() }
})
const api = h0.calls
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => vi.fn(), useRouterState: () => '/c/s1' }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('@/lib/speech', async (original) => ({ ...(await original<object>()), useVoice: () => true, release: async () => undefined }))
vi.mock('@/store/sessions', async (original) => ({
  ...(await original<object>()),
  on: (_topic: string, type: string, cb: (e: unknown) => void) => {
    h0.voice.set(type, cb)
    return () => h0.voice.delete(type)
  },
}))

const SESSION = 's1'
const TERM_TILE = 'tile:view::%2Fterminal%2Fxeus%2Fmain'
const origPanes = usePanes.getState()

let root: Root | null = null
let host: HTMLDivElement
let offListeners: () => void

function HotkeysHost({ children }: { children: ReactNode }) {
  useHotkeys()
  return children
}

const emit = async (e: Record<string, unknown>) => {
  await act(async () => h0.voice.get(String(e.type))?.(e as VoiceEvent))
}
const textEvent = (id: string, utterance: number, shaped: string, final: boolean) =>
  emit({ type: 'DictationText', id, utterance, text: shaped, shaped, final, command: null, actions: [] })
const finished = (id = 'd1') => emit({ type: 'DictationFinished', id, reason: { reason: 'stopped' } })

async function pressDictate(target: EventTarget) {
  const apple = isApple()
  await act(async () => {
    target.dispatchEvent(
      new window.KeyboardEvent('keydown', { key: 'd', code: 'KeyD', metaKey: apple, ctrlKey: !apple, bubbles: true, cancelable: true }),
    )
  })
}

function nativeEditing() {
  document.execCommand = ((cmd: string, _ui?: boolean, value?: string) => {
    const ta = document.activeElement
    if (!(ta instanceof window.HTMLTextAreaElement)) return false
    if (cmd !== 'insertText' && cmd !== 'delete') return false
    ta.setRangeText(cmd === 'insertText' ? (value ?? '') : '', ta.selectionStart, ta.selectionEnd, 'end')
    ta.dispatchEvent(new window.InputEvent('input', { bubbles: true, inputType: cmd === 'insertText' ? 'insertText' : 'deleteContentBackward' }))
    return true
  }) as typeof document.execCommand
}

async function mount(node: ReactNode) {
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () =>
    root!.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, h(HotkeysHost, null, node)))),
  )
}

function sessionAndTerminalLayout() {
  return h(
    'div',
    null,
    h(
      'div',
      { 'data-testid': 'session-pane' },
      h(TileHost.Provider, { value: SESSION }, h(Composer, { session: SESSION })),
    ),
    h(
      'div',
      { 'data-testid': 'terminal-pane' },
      h(
        TileHost.Provider,
        { value: TERM_TILE },
        h(TerminalComposer, { engine: 'xeus', shell: 'main', title: 'Xeus', popped: false, inTile: true }),
      ),
    ),
  )
}

beforeEach(() => {
  for (const f of Object.values(api)) f.mockReset().mockResolvedValue(null)
  vi.mocked(notify).mockClear()
  vi.mocked(notify.error).mockClear()
  api.dictation_start.mockResolvedValue('d1')
  offListeners = dictation.installDictationListeners()
  dictation.setModel({ state: 'ready' } as ModelState)
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: false }, 'replace')
  useDrafts.setState({ by: { [SESSION]: EMPTY, 'term:xeus:main:': EMPTY } })
  useShortcuts.setState({
    chords: {
      ...useShortcuts.getState().chords,
      dictate: fallback('dictate'),
      'focus-composer': fallback('focus-composer'),
    },
  })
  usePanes.setState({ ws: {} as never, leaves: [SESSION, TERM_TILE], focused: SESSION, selected: SESSION })
  nativeEditing()
})

afterEach(async () => {
  const activeId = dictation.current().active?.id
  if (dictation.current().active) await finished(activeId || 'd1')
  act(() => root?.unmount())
  root = null
  host.remove()
  offListeners()
  usePanes.setState(origPanes)
  useSessions.setState((s) => {
    const { [SESSION]: _, ...rest } = s.sessions
    return { sessions: rest }
  })
})

test('session pane + terminal composer: Mod+D while focused in session composer streams dictation ONLY into session composer', async () => {
  await mount(sessionAndTerminalLayout())
  const sessionBox = host.querySelector<HTMLTextAreaElement>('[data-testid="session-pane"] textarea')!
  const termBox = host.querySelector<HTMLTextAreaElement>('[data-testid="terminal-pane"] textarea')!
  expect(sessionBox).not.toBeNull()
  expect(termBox).not.toBeNull()

  // Focus the session composer and press Mod+D (⌘D on macOS).
  await act(async () => sessionBox.focus())
  await pressDictate(sessionBox)
  await emit({ type: 'DictationStarted', id: 'd1' })

  expect(api.dictation_start).toHaveBeenCalledTimes(1)
  expect(host.querySelector('[data-testid="session-pane"] button[aria-label="Stop dictation"]')).not.toBeNull()
  expect(host.querySelector('[data-testid="terminal-pane"] button[aria-label="Stop dictation"]')).toBeNull()

  // Stream partial and final utterances: ONLY the session composer receives them.
  await textEvent('d1', 0, 'hello from', false)
  expect(sessionBox.value).toBe('Hello from')
  expect(termBox.value).toBe('')

  await textEvent('d1', 0, 'hello from session', true)
  await finished('d1')

  expect(sessionBox.value).toBe('Hello from session')
  expect(termBox.value).toBe('')
})

test('session pane + terminal composer: Mod+D while focused in terminal composer streams dictation ONLY into terminal composer', async () => {
  await mount(sessionAndTerminalLayout())
  const sessionBox = host.querySelector<HTMLTextAreaElement>('[data-testid="session-pane"] textarea')!
  const termBox = host.querySelector<HTMLTextAreaElement>('[data-testid="terminal-pane"] textarea')!

  // Selecting the terminal tile keeps `usePanes.focused` on `SESSION` (tiles are frames), while DOM focus is in terminal composer.
  usePanes.setState({ selected: TERM_TILE })
  await act(async () => termBox.focus())
  await pressDictate(termBox)
  await emit({ type: 'DictationStarted', id: 'd1' })

  expect(api.dictation_start).toHaveBeenCalledTimes(1)
  expect(host.querySelector('[data-testid="terminal-pane"] button[aria-label="Stop dictation"]')).not.toBeNull()
  expect(host.querySelector('[data-testid="session-pane"] button[aria-label="Stop dictation"]')).toBeNull()

  await textEvent('d1', 0, 'hello from terminal', false)
  expect(termBox.value).toBe('Hello from terminal')
  expect(sessionBox.value).toBe('')

  await textEvent('d1', 0, 'hello from terminal', true)
  await finished('d1')

  expect(termBox.value).toBe('Hello from terminal')
  expect(sessionBox.value).toBe('')
})

test('moving focus to terminal composer mid-dictation keeps stream bound to session composer and Mod+D stops it cleanly', async () => {
  await mount(sessionAndTerminalLayout())
  const sessionBox = host.querySelector<HTMLTextAreaElement>('[data-testid="session-pane"] textarea')!
  const termBox = host.querySelector<HTMLTextAreaElement>('[data-testid="terminal-pane"] textarea')!

  await act(async () => sessionBox.focus())
  await pressDictate(sessionBox)
  await emit({ type: 'DictationStarted', id: 'd1' })
  await textEvent('d1', 0, 'first part', false)
  expect(sessionBox.value).toBe('First part')
  expect(termBox.value).toBe('')

  // Move focus to the terminal composer mid-stream.
  usePanes.setState({ selected: TERM_TILE })
  await act(async () => termBox.focus())

  // Further utterances still go ONLY to the session composer that started dictation.
  await textEvent('d1', 0, 'first part second part', true)
  expect(sessionBox.value).toBe('First part second part')
  expect(termBox.value).toBe('')

  // Pressing Mod+D stops the active dictation rather than starting a second one in the terminal composer.
  await pressDictate(termBox)
  expect(api.dictation_stop).toHaveBeenCalledTimes(1)
  expect(api.dictation_stop).toHaveBeenCalledWith('d1')
  expect(api.dictation_start).toHaveBeenCalledTimes(1)

  await finished('d1')
  expect(sessionBox.value).toBe('First part second part')
  expect(termBox.value).toBe('')
})

test('two unpaned composers (pane=null): Mod+D and dictation text go only to whichever composer is focused', async () => {
  usePanes.setState({ ws: null, leaves: [], focused: null, selected: null })
  useDrafts.setState({ by: { 'a:': EMPTY, 'b:': EMPTY } })
  await mount(
    h(
      'div',
      null,
      h('div', { 'data-testid': 'comp-a' }, h(Composer, { session: null, pane: null, draftScope: 'a:' })),
      h('div', { 'data-testid': 'comp-b' }, h(Composer, { session: null, pane: null, draftScope: 'b:' })),
    ),
  )
  const boxA = host.querySelector<HTMLTextAreaElement>('[data-testid="comp-a"] textarea')!
  const boxB = host.querySelector<HTMLTextAreaElement>('[data-testid="comp-b"] textarea')!

  await act(async () => boxA.focus())
  await pressDictate(boxA)
  await emit({ type: 'DictationStarted', id: 'd1' })
  await textEvent('d1', 0, 'only in a', true)
  await finished('d1')
  expect(boxA.value).toBe('Only in a')
  expect(boxB.value).toBe('')

  api.dictation_start.mockResolvedValue('d2')
  await act(async () => boxB.focus())
  await pressDictate(boxB)
  await emit({ type: 'DictationStarted', id: 'd2' })
  await textEvent('d2', 0, 'only in b', true)
  await finished('d2')
  expect(boxA.value).toBe('Only in a')
  expect(boxB.value).toBe('Only in b')
})

test('theuth:focus-composer and theuth:attach target only the single active composer', async () => {
  useDrafts.setState({ by: { 'draft:1:': EMPTY, 'term:xeus:main:': EMPTY } })
  usePanes.setState({ ws: {} as never, leaves: ['draft:1', TERM_TILE], focused: 'draft:1', selected: 'draft:1' })
  await mount(
    h(
      'div',
      null,
      h(
        'div',
        { 'data-testid': 'draft-pane' },
        h(TileHost.Provider, { value: 'draft:1' }, h(Composer, { session: null, pane: 'draft:1', draftScope: 'draft:1:' })),
      ),
      h(
        'div',
        { 'data-testid': 'terminal-pane' },
        h(
          TileHost.Provider,
          { value: TERM_TILE },
          h(TerminalComposer, { engine: 'xeus', shell: 'main', title: 'Xeus', popped: false, inTile: true }),
        ),
      ),
    ),
  )
  const draftBox = host.querySelector<HTMLTextAreaElement>('[data-testid="draft-pane"] textarea')!
  const termBox = host.querySelector<HTMLTextAreaElement>('[data-testid="terminal-pane"] textarea')!

  // Focus composer shortcut focuses the draft composer (autoFocus=true), never the terminal composer (autoFocus=false).
  await act(async () => termBox.blur())
  await act(async () => void window.dispatchEvent(new Event('theuth:focus-composer')))
  expect(document.activeElement).toBe(draftBox)

  // Both composers have session=null, but attachTo(null, ref) lands ONLY in the focused draft composer.
  await act(async () => attachTo(null, { kind: 'note', id: 'n1', title: 'Design note', meta: '2 blocks' }))
  expect(host.querySelectorAll('[data-testid="draft-pane"] [data-testid="held-strip"], [data-testid="draft-pane"] button').length).toBeGreaterThan(0)
  expect(useDrafts.getState().by['draft:1:']?.pastes.size).toBe(1)
  expect(useDrafts.getState().by['term:xeus:main:']?.pastes.size ?? 0).toBe(0)
})

async function tapMic(button: HTMLButtonElement) {
  button.setPointerCapture = vi.fn()
  const pe = (type: string) =>
    Object.assign(new window.MouseEvent(type, { button: 0, clientX: 10, clientY: 10, bubbles: true }), { pointerId: 1 })
  await act(async () => {
    button.dispatchEvent(pe('pointerdown'))
    button.dispatchEvent(pe('pointerup'))
  })
}

test('pressing mic in another composer takes over cleanly without disabling or toasting', async () => {
  await mount(sessionAndTerminalLayout())
  const sessionBox = host.querySelector<HTMLTextAreaElement>('[data-testid="session-pane"] textarea')!
  const termBox = host.querySelector<HTMLTextAreaElement>('[data-testid="terminal-pane"] textarea')!

  // Start dictation in the session composer.
  await act(async () => sessionBox.focus())
  await pressDictate(sessionBox)
  await emit({ type: 'DictationStarted', id: 'd1' })
  await textEvent('d1', 0, 'first pane', true)
  expect(sessionBox.value).toBe('First pane')

  // The terminal composer's mic button stays enabled (not aria-disabled).
  const termMic = host.querySelector<HTMLButtonElement>('[data-testid="terminal-pane"] button[aria-label="Microphone"]')!
  expect(termMic).not.toBeNull()
  expect(termMic.getAttribute('aria-disabled')).toBe('false')
  expect(termMic.disabled).toBe(false)

  // Tapping the terminal composer's mic button takes over dictation cleanly.
  api.dictation_start.mockResolvedValue('d2')
  await tapMic(termMic)
  await emit({ type: 'DictationFinished', id: 'd1', reason: { reason: 'done' } })
  await emit({ type: 'DictationStarted', id: 'd2' })

  expect(api.dictation_start).toHaveBeenCalledTimes(2)
  expect(notify).not.toHaveBeenCalled()
  expect(notify.error).not.toHaveBeenCalled()
  expect(host.querySelector('[data-testid="session-pane"] button[aria-label="Stop dictation"]')).toBeNull()
  expect(host.querySelector('[data-testid="session-pane"] button[aria-label="Microphone"]')).not.toBeNull()
  expect(host.querySelector('[data-testid="terminal-pane"] button[aria-label="Stop dictation"]')).not.toBeNull()

  // New utterances go only to the terminal composer; the session composer keeps its landed text.
  await textEvent('d2', 0, 'second pane', true)
  await finished('d2')
  expect(sessionBox.value).toBe('First pane')
  expect(termBox.value).toBe('Second pane')
})

test('mic button stays enabled when dictating elsewhere (another window/device) and takes over on press', async () => {
  await mount(sessionAndTerminalLayout())
  const sessionBox = host.querySelector<HTMLTextAreaElement>('[data-testid="session-pane"] textarea')!

  // Another frontend holds dictation `d9`.
  await emit({ type: 'DictationStarted', id: 'd9' })
  expect(dictation.current().elsewhere).toBe(true)

  const sessionMic = host.querySelector<HTMLButtonElement>('[data-testid="session-pane"] button[aria-label="Microphone"]')!
  expect(sessionMic).not.toBeNull()
  expect(sessionMic.getAttribute('aria-disabled')).toBe('false')
  expect(sessionMic.disabled).toBe(false)

  api.dictation_start.mockResolvedValue('d2')
  await tapMic(sessionMic)
  await emit({ type: 'DictationFinished', id: 'd9', reason: { reason: 'done' } })
  await emit({ type: 'DictationStarted', id: 'd2' })

  expect(api.dictation_start).toHaveBeenCalledTimes(1)
  expect(notify).not.toHaveBeenCalled()
  expect(notify.error).not.toHaveBeenCalled()
  expect(host.querySelector('[data-testid="session-pane"] button[aria-label="Stop dictation"]')).not.toBeNull()

  await textEvent('d2', 0, 'taken over', true)
  await finished('d2')
  expect(sessionBox.value).toBe('Taken over')
})
