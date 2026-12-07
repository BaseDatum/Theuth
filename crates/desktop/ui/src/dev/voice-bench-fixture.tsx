// Settings › Voice › Dictation › Test this machine, dev only: `bunx vite` then open `/src/dev/voice-bench-fixture.html`
// (dark; `?light` for light). `?state=empty` (never run), `?state=stored` (default: the last run: fast, OK and slow with an MLX switch),
// `?state=cpu` (forced CPU: slow with the cloud link, missing), `?state=running` (press Run test: the call never answers). The real app shell and router on a fake engine.
import type { VoiceBenchRun } from '@/components/settings/voice-bench'
import { bootRealApp, query } from './webkit/real-app'

const state = query.get('state') ?? 'stored'
const stored: VoiceBenchRun = {
  atMs: Date.now() - 3 * 60_000,
  machine: { accelerator: 'cpu', label: 'Apple M2 Pro' },
  components: [
    { id: 'tts', label: 'Text to speech', tier: 'kokoro-82m', rtf: 0.18, ttfaMs: 120, verdict: 'fast', switch: null },
    { id: 'stt-stream', label: 'Streaming speech recognition', tier: 'parakeet-tdt-0.6b-v3 int8', rtf: 0.71, ttfaMs: 410, verdict: 'ok', switch: null },
    {
      id: 'stt-utterance',
      label: 'Whole-utterance speech recognition',
      tier: 'parakeet-tdt-0.6b-v3 int8',
      rtf: 2.1,
      ttfaMs: 5200,
      verdict: 'slow',
      switch: { kind: 'mlx', text: 'Set voice.stt_engine = "mlx" to run the full model on the Apple GPU.' },
    },
  ],
  summary: { ok: false, text: 'Whole-utterance recognition is slower than real time here. Switch it to MLX to keep dictation responsive.' },
}
/** A machine forced to CPU: slow speech with the cloud link, and a missing streaming model. */
const cpu: VoiceBenchRun = {
  atMs: Date.now() - 20_000,
  machine: { accelerator: 'cpu', label: 'Intel Core i7 (forced CPU)' },
  components: [
    {
      id: 'tts',
      label: 'Text to speech',
      tier: 'kokoro-82m',
      rtf: 3.4,
      ttfaMs: 2400,
      verdict: 'slow',
      switch: { kind: 'cloud', text: 'Set voice.tts_provider = "cloud" to synthesise in the cloud.', cloudSettings: '/settings/voice' },
    },
    {
      id: 'stt-stream',
      label: 'Streaming speech recognition',
      tier: 'parakeet-stream',
      rtf: null,
      ttfaMs: null,
      verdict: 'missing',
      switch: null,
      detail: 'The streaming model is not installed: expected parakeet-stream at ~/.theuth/models/stt/stream.',
    },
    {
      id: 'stt-utterance',
      label: 'Whole-utterance speech recognition',
      tier: 'parakeet-tdt-0.6b-v3 int8',
      rtf: 1.6,
      ttfaMs: 5200,
      verdict: 'slow',
      switch: { kind: 'smaller-tier', tier: 'small', text: 'Set voice.stt_tier = "small" for a smaller model.' },
    },
  ],
  summary: { ok: false, text: 'Speech is slower than real time on this machine. Use the suggestions above.' },
}
const run = state === 'cpu' ? cpu : stored

bootRealApp({
  chat: 'qa',
  path: '/settings/dictation',
  rows: [],
  answers: {
    voice_mlx_status: () => ({ engine: 'onnx', available: true, state: { state: 'absent' } }),
    voice_settings: () => ({ shape: { enabled: true, composer: 'full', phone: 'full' }, end_commands: { send: ['send it'], scratch: ['scratch that'], literal: 'literal' }, polish_enabled: true }),
    voice_bench_last: () => (state === 'empty' || state === 'running' ? null : run),
    voice_bench: () => new Promise(() => {}),
  },
})
setTimeout(() => Object.assign(window, { __ready: true }), 2000)
