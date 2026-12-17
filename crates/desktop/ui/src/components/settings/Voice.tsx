import { useQuerySupport } from '@/rpc/capabilities'
// Settings › Voice (153 §8.1, §4.5, §7.2, §9.2, §6.7, §8.7): the microphone, the shaping preset per surface, the
// spoken end phrases, the polish model, the dictation history and the latency debug row. Everything reads and writes
// the engine except the talk view's turn chime (client-only, `lib/talk-settings.ts`). 188: one component per tab —
// Microphone (with the chime, from Chat › Talk), Dictation, History; the query keys below are what they share.

import { useQuery } from '@tanstack/react-query'
import { Play } from 'lucide-react'
import { useState } from 'react'
import { notify as toast } from '@/lib/notify'
import { ModelCombobox } from '@/components/chat/ModelCombobox'
import { Empty, Range, Row, Section, useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { pcmSamples, playPcm } from '@/components/ui/DictionarySuggestion'
import { Input } from '@/components/ui/input'
import { VoiceBench } from '@/components/settings/VoiceBench'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Switch } from '@/components/ui/switch'
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group'
import { ago } from '@/lib/codemap/map'
import { previewCue } from '@/lib/cue'
import { queryKeys, useApi } from '@/lib/rpc'
import { type CueMode, MAX_CUE_VOLUME_DB, MIN_CUE_VOLUME_DB, useTalkSettings } from '@/lib/talk-settings'
import type { DictationTimings } from "@/rpc/bindings/method.talk.output"
import type { EndPhrases } from "@/rpc/bindings/method.talk.output"
import type { HistoryRow } from "@/rpc/bindings/method.talk.output"
import type { Preset } from "@/rpc/bindings/method.talk.output"
import type { Surface } from "@/rpc/bindings/method.talk.output"
import type { MlxStatus } from "@/rpc/bindings/method.talk.output"
import type { SttEngine } from "@/rpc/bindings/method.talk.output"
import type { CloudSpeech, TtsEngine, TtsFormat } from "@/rpc/bindings/method.talk.output"

const DEFAULT_DEVICE = '__default__'
const PRESETS: [Preset, string][] = [
  ['full', 'Full'],
  ['plain', 'Plain'],
  ['off', 'Off'],
]
const SURFACES: [Surface, string, string][] = [
  ['composer', 'Composer', 'The chat box and every text field of this app.'],
  ['phone', 'Phone', 'The webview on a phone.'],
]
/** 202 §5 / 247 §6: `voice.stt_engine`. */
const ENGINES: [SttEngine, string][] = [
  ['onnx', 'Parakeet TDT v3 — ONNX int8 (built in)'],
  ['mlx', 'Parakeet TDT v3 — MLX full precision (Apple GPU, 2.5 GB download)'],
  ['apple', 'Apple Speech — on-device (macOS 26+, no download)'],
  ['cloud', 'Cloud — the provider below (audio leaves this machine)'],
]
/** `voice.tts_engine`: who speaks replies and renders voice-note clips. */
const TTS_ENGINES: [TtsEngine, string][] = [
  ['local', 'Pocket TTS — on-device (built in)'],
  ['cloud', 'Cloud — the provider below (audio leaves this machine)'],
]
const TTS_FORMATS: [TtsFormat, string][] = [
  ['pcm', 'PCM 24 kHz (OpenAI)'],
  ['wav', 'WAV (Groq and servers without PCM)'],
]
/** `voice.cloud.provider`. Speech-only providers leave transcription on the local engine. */
const PROVIDERS: [CloudSpeech['provider'], string][] = [
  ['openai', 'OpenAI-compatible'],
  ['elevenlabs', 'ElevenLabs (speech + Scribe)'],
  ['fish', 'Fish Audio (speech only)'],
  ['deepgram', 'Deepgram (Nova + Aura)'],
  ['cartesia', 'Cartesia (speech only)'],
]
/** §7.2 defaults. */
const END_DEFAULTS: EndPhrases = { send: ['send it'], scratch: ['scratch that'], literal: 'literal' }
const HISTORY = 50
/** Exported for the settings nav, which reads the mic list to tell a mic-less engine (`scope.ts`). */
export const keys = {
  devices: ['voice', 'input-devices'] as const,
  status: ['voice', 'status'] as const,
  settings: ['voice', 'settings'] as const,
  polishModel: ['polish-model'] as const,
  /** `polish_effort()` (194); refetched with `polishModel` (a model change may drop it). */
  polishEffort: ['polish-effort'] as const,
  history: ['voice', 'history'] as const,
  dictation: ['voice', 'dictation-status'] as const,
  mlx: ['voice', 'mlx-status'] as const,
}

/** 202 §4: where the MLX model stands, as the settings row prints it; choosing MLX before it is ready says ONNX runs meanwhile. */
export function mlxStatusText(s: MlxStatus | undefined): string {
  if (!s) return ''
  const st = s.state
  const line =
    st.state === 'unavailable' ? `Unavailable: ${st.reason}`
    : st.state === 'absent' ? 'Not downloaded'
    : st.state === 'downloading' ? (st.total_bytes > 0 ? `Downloading ${Math.floor((st.done_bytes * 100) / st.total_bytes)}%` : 'Downloading…')
    : st.state === 'ready' ? 'Ready'
    : `Failed: ${st.reason}`
  return s.engine === 'mlx' && st.state !== 'ready' ? `${line}. ONNX is used until the MLX model is ready.` : line
}

/** 247 §6: where Apple's on-device SpeechAnalyzer stands; choosing Apple when unavailable explains the ONNX fallback. */
export function appleStatusText(s: MlxStatus | undefined): string {
  const a = s?.apple
  if (!a) return ''
  const line = a.state.state === 'ready' ? `Ready (on-device, ${a.state.locale})` : `Unavailable: ${a.state.reason}`
  return s.engine === 'apple' && a.state.state !== 'ready' ? `${line}. ONNX is used as fallback.` : line
}

/**
 * Cloud speech as the status line prints it: whether audio leaves this machine, for what, to which host, and what
 * happens when the vault key is missing. Off: says audio stays here.
 */
export function cloudStatusText(s: MlxStatus | undefined): string {
  const c = s?.cloud
  if (!s || !c) return ''
  const uses = [s.engine === 'cloud' ? 'speech recognition' : null, c.tts_engine === 'cloud' ? 'speech output' : null].filter((u) => u !== null)
  if (uses.length === 0) return 'Off: speech stays on this machine.'
  const key =
    c.key === 'missing' ? ` The key "${c.config.api_key_secret}" is not in the vault; the on-device engines answer until it is.`
    : c.key === 'not_needed' ? ' No key is sent.'
    : ''
  return `Audio leaves this machine: ${uses.join(' and ')} ${uses.length > 1 ? 'go' : 'goes'} to ${c.host} (${c.config.provider}).${key}`
}

/** `ms` as the debug row prints it. */
const ms = (v: number | null): string => (v === null ? '—' : `${v} ms`)

/** §8.1: the `set_input_devices` list for a pick — the chosen name first (the engine falls back to the default), "System default" = `[]`. */
export function inputDevicesFor(choice: string): string[] {
  return choice === DEFAULT_DEVICE ? [] : [choice]
}
/** The Select value for "System default". */
export const SYSTEM_DEFAULT = DEFAULT_DEVICE

/** The §8.7 debug line: "Composer · mic 42 ms · first words 310 ms · final 890 ms · stop → final 420 ms · Shure MV7". */
export function timingsLine(t: DictationTimings | null | undefined): string {
  if (!t) return 'No dictation yet.'
  const parts = [
    SURFACES.find(([s]) => s === t.surface)?.[1] ?? t.surface,
    `press → first PCM ${ms(t.press_to_first_pcm_ms)}`,
    `→ first partial ${ms(t.press_to_first_partial_ms)}`,
    `→ first final ${ms(t.press_to_first_final_ms)}`,
    `stop → final ${ms(t.stop_to_final_ms)}`,
  ]
  if (t.polish_ms !== null) parts.push(`polish ${ms(t.polish_ms)}`)
  if (t.device) parts.push(t.device)
  return parts.join(' · ')
}

/** Comma-separated phrases → trimmed, non-empty, lower-cased list. */
export function phrases(raw: string): string[] {
  return raw
    .split(',')
    .map((p) => p.trim().toLowerCase())
    .filter(Boolean)
}

const CUE_MODES: [CueMode, string][] = [
  ['off', 'Off'],
  ['minimal', 'Minimal'],
  ['full', 'Full'],
]

/** Format a cue volume offset in dB (`-12 dB`, `0 dB`, `+3 dB`). */
export function formatDb(db: number): string {
  return db > 0 ? `+${db} dB` : `${db} dB`
}

/** Voice › Microphone: the input device and Talk audio cues. */
export function Microphone() {
  const canQuery1 = useQuerySupport(["list_input_devices"])
  const canQuery1_2 = useQuerySupport(["voice_status"])
  const api = useApi()
  const devices = useQuery({ enabled: canQuery1, queryKey: keys.devices, queryFn: () => api.list_input_devices() })
  const status = useQuery({ enabled: canQuery1_2, queryKey: keys.status, queryFn: () => api.voice_status() })
  const setDevice = useAction((name: string) => api.set_input_devices(inputDevicesFor(name)), { keys: [keys.status, keys.settings] })
  const cueMode = useTalkSettings((s) => s.cueMode)
  const cueVolumeDb = useTalkSettings((s) => s.cueVolumeDb)
  const [draftVolumeDb, setDraftVolumeDb] = useState<number | null>(null)
  const shownVolumeDb = draftVolumeDb ?? cueVolumeDb

  const preferred = status.data?.input_devices[0]
  // A preferred device the host no longer enumerates stays visible, never silently "System default".
  const deviceNames = devices.data?.map((d) => d.name) ?? []
  const device = preferred ?? DEFAULT_DEVICE

  return (
    <>
      <Section title="Microphone">
        <Row
          label="Input device"
          description={devices.isError ? `Could not list microphones: ${devices.error.message}` : 'Dictation opens this microphone first and falls back to the system default. The companion reads the same choice.'}
        >
          <Select value={device} disabled={!devices.isSuccess || setDevice.isPending} onValueChange={(v) => setDevice.mutate(v)}>
            <SelectTrigger className="w-56" aria-label="Input device">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={DEFAULT_DEVICE}>System default</SelectItem>
              {preferred && !deviceNames.includes(preferred) && <SelectItem value={preferred}>{preferred} (not connected)</SelectItem>}
              {devices.data?.map((d) => (
                <SelectItem key={d.name} value={d.name}>
                  {d.name}
                  {d.default ? ' (default)' : ''}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Row>
      </Section>
      <Section title="Talk">
        <Row
          label="Call sounds"
          description="Audio ticks during Talk. Minimal plays sent, done and error; Full adds listening, thinking and ended."
        >
          <ToggleGroup
            type="single"
            variant="outline"
            size="sm"
            value={cueMode}
            aria-label="Call sounds"
            onValueChange={(v) => {
              if (v) useTalkSettings.getState().setCueMode(v as CueMode)
            }}
          >
            {CUE_MODES.map(([id, label]) => (
              <ToggleGroupItem key={id} value={id}>
                {label}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        </Row>
        <Row
          label="Sound volume"
          description="Cue level relative to voice (−12 to +6 dB). Follows call volume."
        >
          <div className="flex items-center gap-3 max-md:w-full">
            <Range
              aria-label="Call sound volume"
              value={shownVolumeDb}
              min={MIN_CUE_VOLUME_DB}
              max={MAX_CUE_VOLUME_DB}
              step={1}
              disabled={cueMode === 'off'}
              onChange={(v) => setDraftVolumeDb(v)}
              onCommit={(v) => {
                setDraftVolumeDb(null)
                useTalkSettings.getState().setCueVolumeDb(v)
                previewCue(v)
              }}
            />
            <span className="w-12 shrink-0 text-right font-mono text-xs text-fg-secondary tabular-nums">
              {formatDb(shownVolumeDb)}
            </span>
          </div>
        </Row>
      </Section>
    </>
  )
}

/** Voice › Dictation: how dictated words are shaped, the spoken end phrases and the polish model. */
export function Dictation() {
  const canMlx = useQuerySupport(["voice_mlx_status"])
  const canQuery2 = useQuerySupport(["voice_settings"])
  const canQuery2_2 = useQuerySupport(["list_models"])
  const canQuery2_3 = useQuerySupport(["polish_model"])
  const canQuery2_4 = useQuerySupport(["polish_effort"])
  const api = useApi()
  const settings = useQuery({ enabled: canQuery2, queryKey: keys.settings, queryFn: () => api.voice_settings() })
  const models = useQuery({ enabled: canQuery2_2, queryKey: queryKeys.models, queryFn: () => api.list_models() })
  const polishModel = useQuery({ enabled: canQuery2_3, queryKey: keys.polishModel, queryFn: () => api.polish_model() })
  const polishEffort = useQuery({ enabled: canQuery2_4, queryKey: keys.polishEffort, queryFn: () => api.polish_effort() })

  const setShape = useAction(({ surface, preset }: { surface: Surface; preset: Preset }) => api.set_shape(surface, preset), { keys: [keys.settings] })
  const setShapeEnabled = useAction((enabled: boolean) => api.set_shape_enabled(enabled), { keys: [keys.settings] })
  const mlx = useQuery({
    enabled: canMlx,
    queryKey: keys.mlx,
    queryFn: () => api.voice_mlx_status(),
    refetchInterval: (q) => (q.state.data?.state.state === 'downloading' ? 1000 : false),
  })
  const setEngine = useAction((engine: SttEngine) => api.set_stt_engine(engine), { keys: [keys.mlx] })
  const setTtsEngine = useAction((engine: TtsEngine) => api.set_tts_engine(engine), { keys: [keys.mlx] })
  const setCloud = useAction((cloud: CloudSpeech) => api.set_cloud_speech(cloud), { keys: [keys.mlx] })
  const cloud = mlx.data?.cloud
  const cloudOn = mlx.data?.engine === 'cloud' || cloud?.tts_engine === 'cloud'
  const editCloud = (patch: Partial<CloudSpeech>) => cloud && setCloud.mutate({ ...cloud.config, ...patch })
  const download = useAction(() => api.voice_mlx_download(), { keys: [keys.mlx] })
  const mlxState = mlx.data?.state.state
  const setEnd = useAction((p: EndPhrases) => api.set_end_phrases(p), { keys: [keys.settings] })
  const setPolishModel = useAction((id: string | null) => api.set_polish_model(id), { keys: [keys.polishModel, keys.polishEffort, keys.settings] })
  const setPolishEffort = useAction((level: string | null) => api.set_polish_effort(level), { keys: [keys.polishEffort] })
  const setPolishEnabled = useAction((enabled: boolean) => api.set_polish_enabled(enabled), { keys: [keys.settings] })
  const polish = models.data?.find((m) => m.id === polishModel.data?.id)

  const shape = settings.data?.shape
  const shaping = shape?.enabled ?? true
  const end = settings.data?.end_commands ?? END_DEFAULTS
  // 204: `voice.polish_enabled`; off greys the model picker like the shape switch greys the presets.
  const polishing = settings.data?.polish_enabled ?? true

  return (
    <>
      <Section title="Speech model">
        <Row stack label="Speech model" description="MLX and Apple Speech re-transcribe each finished utterance and voice note on-device; the live preview still comes from the streaming model, and unavailable backends fall back to ONNX.">
          <Select value={mlx.data?.engine ?? 'onnx'} disabled={!mlx.isSuccess || setEngine.isPending} onValueChange={(v) => setEngine.mutate(v as SttEngine)}>
            <SelectTrigger className="max-w-96 max-md:w-full max-md:max-w-none" aria-label="Speech model">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {ENGINES.map(([id, name]) => (
                <SelectItem
                  key={id}
                  value={id}
                  disabled={(id === 'mlx' && !mlx.data?.available) || (id === 'apple' && mlx.data?.apple !== undefined && !mlx.data.apple.available)}
                >
                  {name}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Row>
        <Row label="MLX model" description={mlxStatusText(mlx.data)}>
          <Button
            variant="outline"
            size="sm"
            disabled={!mlx.isSuccess || !(mlxState === 'absent' || mlxState === 'failed') || download.isPending}
            onClick={() => download.mutate()}
          >
            Download
          </Button>
        </Row>
        {mlx.data?.apple && <Row label="Apple speech" description={appleStatusText(mlx.data)} />}
      </Section>
      {cloud && (
        <Section title="Cloud speech">
          <Row
            stack
            label={cloudOn ? 'Audio leaves this machine' : 'Status'}
            description={cloudStatusText(mlx.data)}
          />
          <Row stack label="Speech output" description="Who speaks replies and renders voice-note clips. Cloud keeps live talk interruptible: the provider's audio streams sentence by sentence.">
            <Select value={cloud.tts_engine} disabled={setTtsEngine.isPending} onValueChange={(v) => setTtsEngine.mutate(v as TtsEngine)}>
              <SelectTrigger className="max-w-96 max-md:w-full max-md:max-w-none" aria-label="Speech output">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {TTS_ENGINES.map(([id, name]) => (
                  <SelectItem key={id} value={id}>
                    {name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Row>
          <Row label="Provider" description="OpenAI-compatible covers OpenAI, Groq and local servers such as oMLX. Models, voice and key name left at the OpenAI defaults use the chosen provider's own (key: <provider>.api_key).">
            <Select value={cloud.config.provider} disabled={setCloud.isPending} onValueChange={(v) => editCloud({ provider: v as CloudSpeech['provider'] })}>
              <SelectTrigger className="w-56" aria-label="Provider">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {PROVIDERS.map(([id, name]) => (
                  <SelectItem key={id} value={id}>
                    {name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Row>
          <TextRow key={`base:${cloud.config.base_url}`} label="Base URL" description="Up to the version segment, e.g. https://api.groq.com/openai/v1. Empty: the provider's own." value={cloud.config.base_url} placeholder="https://api.openai.com/v1" commit={(base_url) => editCloud({ base_url: base_url.trim() })} />
          <TextRow key={`stt:${cloud.config.stt_model}`} label="Transcription model" description="e.g. gpt-4o-mini-transcribe, whisper-large-v3-turbo." value={cloud.config.stt_model} commit={(stt_model) => editCloud({ stt_model: stt_model.trim() })} />
          <TextRow key={`tts:${cloud.config.tts_model}`} label="Speech model" description="e.g. gpt-4o-mini-tts, tts-1." value={cloud.config.tts_model} commit={(tts_model) => editCloud({ tts_model: tts_model.trim() })} />
          <TextRow key={`voice:${cloud.config.tts_voice}`} label="Voice" description="The provider's voice name; every reply and clip speaks in it." value={cloud.config.tts_voice} commit={(tts_voice) => editCloud({ tts_voice: tts_voice.trim() })} />
          <Row label="Audio format" description="What the speech endpoint is asked to return.">
            <Select value={cloud.config.tts_format} disabled={setCloud.isPending} onValueChange={(v) => editCloud({ tts_format: v as TtsFormat })}>
              <SelectTrigger className="w-56" aria-label="Audio format">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {TTS_FORMATS.map(([id, name]) => (
                  <SelectItem key={id} value={id}>
                    {name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Row>
          <TextRow key={`key:${cloud.config.api_key_secret}`} label="API key (vault name)" description="The name of the vault secret holding the key, never the key itself. Empty: no key is sent (local servers)." value={cloud.config.api_key_secret} commit={(api_key_secret) => editCloud({ api_key_secret: api_key_secret.trim() })} />
        </Section>
      )}
      <VoiceBench />
      <Section title="Shaping">
        <Row label="Shape dictated text" description="Off delivers the speech model's text exactly as heard on every surface: no spoken punctuation, numbers, dictionary terms or end phrases.">
          <Switch aria-label="Shape dictated text" checked={shaping} disabled={!settings.isSuccess || setShapeEnabled.isPending} onCheckedChange={(v) => setShapeEnabled.mutate(v)} />
        </Row>
        {SURFACES.map(([surface, label, description]) => (
          <Row key={surface} label={label} description={`${description} Full writes punctuation, numbers, code words, dictionary terms and takes "send it" / "scratch that"; Plain skips the dictionary and the end phrases; Off keeps the model's words.`}>
            <Select
              value={shape?.[surface] ?? 'full'}
              disabled={!settings.isSuccess || setShape.isPending || !shaping}
              onValueChange={(v) => setShape.mutate({ surface, preset: v as Preset })}
            >
              <SelectTrigger className="w-32" aria-label={`${label} shaping`}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {PRESETS.map(([id, name]) => (
                  <SelectItem key={id} value={id}>
                    {name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Row>
        ))}
      </Section>
      <Section title="End phrases">
        <PhraseRow
          key={`send:${end.send.join(',')}`}
          label="Send"
          description="Said at the end of a dictation, sends the message after 1.5 s of silence. Comma-separated."
          value={end.send.join(', ')}
          commit={(raw) => setEnd.mutate({ ...end, send: phrases(raw) })}
        />
        <PhraseRow
          key={`scratch:${end.scratch.join(',')}`}
          label="Scratch"
          description="Drops the last closed utterance. Comma-separated."
          value={end.scratch.join(', ')}
          commit={(raw) => setEnd.mutate({ ...end, scratch: phrases(raw) })}
        />
        <PhraseRow
          key={`literal:${end.literal}`}
          label="Literal"
          description="Say this before a phrase or symbol word to write it as said."
          value={end.literal}
          commit={(raw) => setEnd.mutate({ ...end, literal: raw.trim().toLowerCase() || END_DEFAULTS.literal })}
        />
      </Section>
      <Section title="Polish">
        <Row
          label="Polish dictated text"
          description="Off: dictation is never sent to a model for correction. On: dictation meant for people (documents, notes, message replies) is corrected by the model below; what you dictate to the agent is never polished."
        >
          <Switch aria-label="Polish dictated text" checked={polishing} disabled={!settings.isSuccess || setPolishEnabled.isPending} onCheckedChange={(v) => setPolishEnabled.mutate(v)} />
        </Row>
        <Row
          stack
          label="Polish model"
          description="Corrects dictation meant for people — documents, notes and message replies — for a human reader. What you dictate to the agent is never polished; it reads the shaped words as spoken."
        >
          <ModelCombobox
            aria-label="Polish model"
            className="max-w-64 max-md:w-full max-md:max-w-none"
            models={models.data ?? []}
            value={polishModel.data?.id}
            none={{ label: 'Chain (title model, then session)' }}
            effort={polish && polish.efforts.length > 0 ? { levels: polish.efforts, current: polishEffort.data, onSelect: (level) => setPolishEffort.mutate(level) } : undefined}
            disabled={!polishing || polishModel.isPending || setPolishModel.isPending || setPolishEffort.isPending}
            onChange={(v) => setPolishModel.mutate(v)}
          />
        </Row>
      </Section>
    </>
  )
}

/** Voice › History: the last dictations with their audio, and the latency of the last one. */
export function VoiceHistory() {
  const canQuery3 = useQuerySupport(["dictation_history"])
  const canQuery3_2 = useQuerySupport(["dictation_status"])
  const api = useApi()
  const history = useQuery({ enabled: canQuery3, queryKey: keys.history, queryFn: () => api.dictation_history(HISTORY) })
  const dictation = useQuery({ enabled: canQuery3_2, queryKey: keys.dictation, queryFn: () => api.dictation_status() })
  const forget = useAction((id: string | null) => api.dictation_history_forget(id), { keys: [keys.history] })

  const play = async (id: string) => {
    try {
      await playPcm(pcmSamples(await api.dictation_audio_get(id, null)))
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }

  return (
    <>
      <Section
        title="History"
        actions={
          <Button variant="outline" size="sm" disabled={!history.data?.length || forget.isPending} onClick={() => forget.mutate(null)}>
            Forget all
          </Button>
        }
      >
        <p className="pb-2 text-[13px] text-fg-secondary">
          The last {HISTORY} dictations on this engine: what was heard, what was written, and the polished text when polish ran. Audio is kept for
          120 s per dictation within a 64 MiB budget; Forget removes the row and its audio.
        </p>
        {history.isError && <Empty>Could not read the history: {history.error.message}</Empty>}
        {history.isSuccess && history.data.length === 0 && <Empty>Nothing dictated yet.</Empty>}
        {history.data?.map((row) => (
          <HistoryLine key={row.id} row={row} onPlay={() => void play(row.id)} onForget={() => forget.mutate(row.id)} />
        ))}
      </Section>
      <Section title="Debug">
        <Row label="Last dictation" description={timingsLine(dictation.data?.last)} />
      </Section>
    </>
  )
}

/** One phrase editor: commits on blur or Enter. */
function PhraseRow({ label, description, value, commit }: { label: string; description: string; value: string; commit: (raw: string) => void }) {
  const [draft, setDraft] = useState(value)
  return (
    <Row label={label} description={description}>
      <Input
        dictate={false}
        aria-label={`${label} phrases`}
        className="w-56"
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => draft !== value && commit(draft)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') (e.target as HTMLInputElement).blur()
        }}
      />
    </Row>
  )
}

/** One text setting: commits on blur or Enter. */
function TextRow({ label, description, value, placeholder, commit }: { label: string; description: string; value: string; placeholder?: string; commit: (raw: string) => void }) {
  const [draft, setDraft] = useState(value)
  return (
    <Row label={label} description={description}>
      <Input
        dictate={false}
        aria-label={label}
        className="w-72 max-md:w-full"
        value={draft}
        placeholder={placeholder}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={() => draft !== value && commit(draft)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') (e.target as HTMLInputElement).blur()
        }}
      />
    </Row>
  )
}

/** when · surface · raw → shaped (+ polished) · play · Forget */
function HistoryLine({ row, onPlay, onForget }: { row: HistoryRow; onPlay: () => void; onForget: () => void }) {
  const surface = SURFACES.find(([s]) => s === row.surface)?.[1] ?? row.surface
  return (
    <div className="flex items-start gap-3 border-b border-border-subtle py-3 text-sm last:border-0 max-lg:flex-wrap">
      <div className="min-w-0 flex-1 max-lg:basis-full">
        <div className="text-xs text-fg-tertiary">
          {ago(Number(row.started_ms))} · {surface}
          {row.reason.startsWith('error') ? ` · ${row.reason}` : ''}
        </div>
        <div className="mt-0.5 break-words">
          {row.raw !== row.shaped && <span className="text-fg-tertiary line-through">{row.raw} </span>}
          {row.raw !== row.shaped && '→ '}
          {row.shaped || <span className="text-fg-tertiary">(nothing)</span>}
        </div>
        {row.polished !== null && <div className="mt-0.5 break-words text-fg-secondary">polished: {row.polished}</div>}
      </div>
      {row.has_audio && (
        <Button variant="ghost" size="icon-xs" aria-label="Play" onClick={onPlay}>
          <Play className="size-3.5" />
        </Button>
      )}
      <Button variant="ghost" size="sm" onClick={onForget}>
        Forget
      </Button>
    </div>
  )
}
