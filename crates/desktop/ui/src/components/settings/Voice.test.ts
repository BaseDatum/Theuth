import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { type ComponentType, createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type { AppleState, HistoryRow, MlxState, SttEngine } from "@/rpc/bindings/method.talk.output"
import { Dictation, Microphone, SYSTEM_DEFAULT, VoiceHistory, appleStatusText, cloudStatusText, formatDb, inputDevicesFor, mlxStatusText, phrases, timingsLine } from './Voice'

const row: HistoryRow = {
  id: 'd1',
  started_ms: Date.now() - 3 * 60_000,
  finished_ms: Date.now() - 3 * 60_000 + 4_000,
  surface: 'composer',
  destination: 'agent_prompt',
  app: null,
  raw: 'git hub comma twenty three',
  shaped: 'GitHub, 23',
  polished: null,
  delivered: 'GitHub, 23',
  press_ms: 42,
  first_partial_ms: 310,
  first_final_ms: 890,
  final_ms: 1_300,
  reason: 'done',
  audio_bytes: 128_000,
  has_audio: true,
}
const polishedRow: HistoryRow = { ...row, id: 'd2', surface: 'phone', raw: 'hello there', shaped: 'hello there', polished: 'Hello there.', has_audio: false }

const calls: Record<string, unknown[][]> = {}
const record =
  <T,>(name: string, reply: T) =>
  async (...args: unknown[]) => {
    ;(calls[name] ??= []).push(args)
    return reply
  }

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    list_input_devices: async () => [
      { name: 'MacBook Pro Microphone', default: true },
      { name: 'Shure MV7', default: false },
    ],
    voice_status: async () => ({ model: { state: 'ready' }, accelerator: '', voice: 'af', voices: [], speaking: null, queued: [], input_devices: ['Shure MV7'] }),
    voice_settings: record('voice_settings', {
      shape: { enabled: true, composer: 'plain', tui: 'full', companion: 'full', phone: 'off', any_app: 'full' },
      end_commands: { send: ['ship it', 'send it'], scratch: ['scratch that'], literal: 'verbatim' },
      input_devices: ['Shure MV7'],
      standby_secs: 8,
      duck_media: 'off',
      polish_enabled: true,
      polish_model: null,
      polish_profiles: {},
      history: { enabled: true, rows: 200, audio_mib: 64, learn: true },
    }),
    list_models: async () => [{ id: 'anthropic/claude-haiku-4-5', name: 'Claude Haiku 4.5' }],
    polish_model: async () => null,
    polish_effort: async () => null,
    dictation_history: record('dictation_history', [row, polishedRow]),
    dictation_status: async () => ({
      model: { state: 'ready' },
      active: null,
      input_device: 'Shure MV7',
      last: { surface: 'composer', press_to_first_pcm_ms: 42, press_to_first_partial_ms: 310, press_to_first_final_ms: 890, stop_to_final_ms: 420, polish_ms: null, device: 'Shure MV7' },
    }),
    set_polish_enabled: record('set_polish_enabled', null),
    voice_mlx_status: record('voice_mlx_status', {
      engine: 'mlx',
      available: true,
      state: { state: 'downloading', done_bytes: 1_250, total_bytes: 2_500 },
      apple: { available: true, state: { state: 'ready', locale: 'en_US' } },
    }),
    set_input_devices: record('set_input_devices', null),
  }),
}))

async function render(tab: ComponentType): Promise<string> {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const paint = () => renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: createElement(tab) as ReactNode }))
  paint()
  for (const query of qc.getQueryCache().findAll()) await qc.fetchQuery({ ...query.options, queryKey: query.queryKey })
  return paint()
}

test('Microphone: the device list lands (the select is enabled); Call sounds (Off/Minimal/Full) and Sound volume sit beside it', async () => {
  const html = await render(Microphone)
  // Radix renders no value text server-side (the old whole-page match on "Shure MV7" hit the debug row instead).
  expect(html).toMatch(/<button(?![^>]*\sdisabled(?:=""|\s|>))[^>]*aria-label="Input device"/)
  expect(html).toContain('Call sounds')
  expect(html).toContain('Off')
  expect(html).toContain('Minimal')
  expect(html).toContain('Full')
  expect(html).toContain('Sound volume')
  expect(html).toMatch(/<input type="range" aria-label="Call sound volume"[^>]*min="-12" max="6" step="1" value="0"/)
  expect(html).toContain('0 dB')
  expect(formatDb(-12)).toBe('-12 dB')
  expect(formatDb(0)).toBe('0 dB')
  expect(formatDb(3)).toBe('+3 dB')
})

test('Dictation: shaping + end phrases come from voice_settings (nothing remembered locally), the polish row names the chain', async () => {
  const html = await render(Dictation)
  expect(calls.voice_settings).toHaveLength(1)
  // Radix renders no value text server-side; the enabled trigger proves `voice_settings` landed, the phrase inputs its content.
  expect(html).toMatch(/<button(?![^>]*\sdisabled(?:=""|\s|>))[^>]*aria-label="Composer shaping"/)
  expect(html).toContain('value="ship it, send it"')
  expect(html).toContain('value="verbatim"')
  expect(html).toContain('Chain (title model, then session)')
  expect(html).toContain('never polished')
})

test('Dictation: the shaping switch and the speech model row come from the engine', async () => {
  const html = await render(Dictation)
  expect(html).toMatch(/<button(?![^>]*\sdisabled(?:=""|\s|>))[^>]*aria-checked="true"[^>]*aria-label="Shape dictated text"|<button(?![^>]*\sdisabled(?:=""|\s|>))[^>]*aria-label="Shape dictated text"[^>]*aria-checked="true"/)
  expect(html).toMatch(/<button(?![^>]*\sdisabled(?:=""|\s|>))[^>]*aria-label="Speech model"/)
  expect(html).toContain('Downloading 50%. ONNX is used until the MLX model is ready.')
  expect(html).toContain('Ready (on-device, en_US)')
  expect(html).toContain('the live preview still comes from the streaming model')
  // 204: the polish switch reads `voice_settings.polish_enabled` (on) and is enabled once settings land.
  expect(html).toMatch(/<button(?![^>]*\sdisabled(?:=""|\s|>))[^>]*aria-checked="true"[^>]*aria-label="Polish dictated text"|<button(?![^>]*\sdisabled(?:=""|\s|>))[^>]*aria-label="Polish dictated text"[^>]*aria-checked="true"/)
  expect(html).toContain('Off: dictation is never sent to a model for correction.')
})

test('mlxStatusText: every state, and the ONNX note only while MLX is chosen and not ready', () => {
  const apple = { available: true, state: { state: 'ready', locale: 'en_US' } as AppleState }
  const s = (state: MlxState, engine: SttEngine = 'onnx') => mlxStatusText({ engine, available: state.state !== 'unavailable', state, apple })
  expect(mlxStatusText(undefined)).toBe('')
  expect(s({ state: 'absent' })).toBe('Not downloaded')
  expect(s({ state: 'downloading', done_bytes: 0, total_bytes: 0 })).toBe('Downloading…')
  expect(s({ state: 'ready' }, 'mlx')).toBe('Ready')
  expect(s({ state: 'failed', reason: 'HEAD config.json: 404' })).toBe('Failed: HEAD config.json: 404')
  expect(s({ state: 'unavailable', reason: 'mlx.metallib not found' })).toBe('Unavailable: mlx.metallib not found')
  expect(s({ state: 'absent' }, 'mlx')).toBe('Not downloaded. ONNX is used until the MLX model is ready.')
})

test('appleStatusText: ready, unavailable, and visible ONNX fallback when apple is selected', () => {
  const a = (state: AppleState, engine: SttEngine = 'onnx') =>
    appleStatusText({
      engine,
      available: false,
      state: { state: 'absent' },
      apple: { available: state.state === 'ready', state },
    })
  expect(appleStatusText(undefined)).toBe('')
  expect(a({ state: 'ready', locale: 'en_US' })).toBe('Ready (on-device, en_US)')
  expect(a({ state: 'ready', locale: 'en_US' }, 'apple')).toBe('Ready (on-device, en_US)')
  expect(a({ state: 'unavailable', reason: 'Apple SpeechAnalyzer requires macOS 26 / iOS 26 or later' })).toBe(
    'Unavailable: Apple SpeechAnalyzer requires macOS 26 / iOS 26 or later',
  )
  expect(a({ state: 'unavailable', reason: 'locale fr_FR not installed' }, 'apple')).toBe(
    'Unavailable: locale fr_FR not installed. ONNX is used as fallback.',
  )
})

test('cloudStatusText: off stays local; on names what leaves, the host, and a missing key', () => {
  const config = {
    provider: 'openai' as const,
    base_url: '',
    stt_model: 'gpt-4o-mini-transcribe',
    tts_model: 'gpt-4o-mini-tts',
    tts_voice: 'alloy',
    tts_format: 'pcm' as const,
    api_key_secret: 'openai.api_key',
  }
  const c = (engine: SttEngine, tts: 'local' | 'cloud', key: 'present' | 'missing' | 'not_needed' | 'unknown' = 'present') =>
    cloudStatusText({
      engine,
      available: false,
      state: { state: 'absent' },
      apple: { available: false, state: { state: 'unavailable', reason: 'x' } },
      cloud: { tts_engine: tts, config, host: 'api.openai.com', key },
    })
  expect(cloudStatusText(undefined)).toBe('')
  expect(c('onnx', 'local')).toBe('Off: speech stays on this machine.')
  expect(c('cloud', 'local')).toBe('Audio leaves this machine: speech recognition goes to api.openai.com (openai).')
  expect(c('onnx', 'cloud', 'missing')).toBe(
    'Audio leaves this machine: speech output goes to api.openai.com (openai). The key "openai.api_key" is not in the vault; the on-device engines answer until it is.',
  )
  expect(c('cloud', 'cloud', 'not_needed')).toBe('Audio leaves this machine: speech recognition and speech output go to api.openai.com (openai). No key is sent.')
})

test('History: rows show raw → shaped (+ polished), the debug row the four numbers', async () => {
  const html = await render(VoiceHistory)
  expect(calls.dictation_history?.[0]).toEqual([50])
  expect(html).toContain('3 min ago · Composer')
  expect(html).toMatch(/line-through">git hub comma twenty three <\/span>→ GitHub, 23/)
  expect(html).toContain('polished: Hello there.')
  expect(html).toMatch(/aria-label="Play"/)
  expect(html).toContain('Composer · press → first PCM 42 ms · → first partial 310 ms · → first final 890 ms · stop → final 420 ms · Shure MV7')
})

test('timingsLine: missing numbers print as —, polish only when it ran, no dictation yet', () => {
  expect(timingsLine(null)).toBe('No dictation yet.')
  expect(timingsLine({ surface: 'phone', press_to_first_pcm_ms: 10, press_to_first_partial_ms: null, press_to_first_final_ms: null, stop_to_final_ms: 5, polish_ms: 700, device: null })).toBe(
    'Phone · press → first PCM 10 ms · → first partial — · → first final — · stop → final 5 ms · polish 700 ms',
  )
})

test('phrases: comma-separated, trimmed, lower-cased, empties dropped', () => {
  expect(phrases(' Send It, ship it ,, ')).toEqual(['send it', 'ship it'])
  expect(phrases('')).toEqual([])
})

test('set_input_devices call shape (§8.1): the picked name alone, "System default" = the empty list', () => {
  expect(inputDevicesFor('Shure MV7')).toEqual(['Shure MV7'])
  expect(inputDevicesFor(SYSTEM_DEFAULT)).toEqual([])
})
