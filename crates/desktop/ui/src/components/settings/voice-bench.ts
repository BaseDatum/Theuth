import { isTab } from '@/components/settings/tab-meta'
import type { MethodMap } from '@/rpc/bindings/client'
import type { Requirements } from '@/rpc/discovery'

// The `voice_bench` wire contract (pinned by the engine side). It is not in the generated bindings yet, so the types live here and
// the calls go through `VoiceBenchApi`, a narrow view of the typed api; once the bindings carry the methods this file can import them.

export type VoiceBenchId = 'tts' | 'stt-stream' | 'stt-utterance'
export type VoiceBenchVerdict = 'fast' | 'ok' | 'slow' | 'missing'
export type VoiceBenchSwitch = { kind: 'mlx' | 'smaller-tier' | 'cloud'; text: string; tier?: string; cloudSettings?: string }
export type VoiceBenchComponent = {
  id: VoiceBenchId
  label: string
  tier: string
  /** Real-time factor: < 1 is faster than real time. `null` when the component is missing. */
  rtf: number | null
  /** Time to first audio (TTS) or first text (streaming STT); the whole-clip latency for `stt-utterance`. */
  ttfaMs: number | null
  verdict: VoiceBenchVerdict
  switch: VoiceBenchSwitch | null
  detail?: string
}
export type VoiceBenchRun = {
  atMs: number
  machine: { accelerator: string; label: string }
  components: VoiceBenchComponent[]
  summary: { ok: boolean; text: string }
}
export type VoiceBenchApi = {
  voice_bench(params?: { components?: VoiceBenchId[] }): Promise<VoiceBenchRun>
  voice_bench_last(): Promise<VoiceBenchRun | null>
}

/** The capability gate of the panel: the engine must answer both methods. */
export const VOICE_BENCH_REQUIRED: Requirements = { methods: ['voice_bench', 'voice_bench_last'] as unknown as (keyof MethodMap)[] }

export const voiceBenchKey = ['voice', 'bench', 'last'] as const

/** The three components in run order, as the panel names them before the engine has answered. */
export const BENCH_COMPONENTS: readonly { id: VoiceBenchId; label: string }[] = [
  { id: 'tts', label: 'Text to speech' },
  { id: 'stt-stream', label: 'Streaming speech recognition' },
  { id: 'stt-utterance', label: 'Whole-utterance speech recognition' },
]

/** The Voice settings tab, and the tab with the speech-model (MLX) row. */
export const VOICE_TAB = 'voice'
export const SPEECH_MODEL_TAB = 'dictation'

/** The wording of the speed column: `x0.42 real time`, or `2.1x too slow` at or past real time; `—` when nothing was measured. */
export function speedText(rtf: number | null): string {
  if (rtf === null) return '—'
  return rtf < 1 ? `x${rtf.toFixed(2)} real time` : `${rtf.toFixed(1)}x too slow`
}

export function msText(v: number | null): string {
  return v === null ? '—' : `${Math.round(v)} ms`
}

/** What each verdict means, for the badge tooltip. */
export const VERDICT_HELP: Record<VoiceBenchVerdict, string> = {
  fast: 'Fast: at most half of real time, and the first audio or text arrives within budget (speech 300 ms, streaming recognition 500 ms).',
  ok: 'OK: faster than real time (RTF up to 1.0), but not by a wide margin.',
  slow: 'Slow: slower than real time, or the first audio or text arrives too late.',
  missing: 'Missing: the model or runtime is not installed on this machine.',
}

export const VERDICT_LABEL: Record<VoiceBenchVerdict, string> = { fast: 'Fast', ok: 'OK', slow: 'Slow', missing: 'Missing' }

/** Where `switch.cloudSettings` leads: an internal `/settings/<tab>` route (with an optional `?focus=` and `#anchor`); anything else is the Voice tab. */
export function cloudTarget(route: string | undefined): { tab: string; focus?: string; hash?: string } {
  const fallback = { tab: VOICE_TAB }
  if (!route || !route.startsWith('/settings/')) return fallback
  let url: URL
  try {
    url = new URL(route, 'http://settings.invalid')
  } catch {
    return fallback
  }
  const m = /^\/settings\/([^/]+)\/?$/.exec(url.pathname)
  if (!m || !isTab(m[1]!)) return fallback
  const focus = url.searchParams.get('focus')
  const hash = url.hash.slice(1)
  return { tab: m[1]!, ...(focus && { focus }), ...(hash && { hash }) }
}
