// iOS / mobile interactive push notification action dispatcher:
// - `theuth.read_aloud` (from `theuth.response_ready`): foreground action that opens the target
//   chat session, invokes `session_speak_last { session, turn? }`, and plays the returned audio
//   via native iOS `AVAudioSession(.playback)` (`ios_audio_play`) or web audio fallback.
// - `theuth.call_me` (from `theuth.needs_you`): opens the existing Talk call UI (`/talk/$session`)
//   and starts the existing call flow with `open_with: { kind: 'needs_you', attention }`.
// - Default notification tap with `session` metadata: switches to the target engine and opens `/c/$session`
//   (a `needs_you` item with a chat opens the chat: approvals, asks and decisions answer inline there).
// - Default tap with only an `attention` id (a task review, decision or approval with no chat): opens
//   that Inbox item (`theuth://attention/<id>`).

import { invoke } from '@tauri-apps/api/core'
import { notify as toast } from '@/lib/notify'
import { isIos } from '@/lib/platform'
import {
  PUSH_ACTION_CALL_ME,
  PUSH_ACTION_READ_ALOUD,
  type PushTapPayload,
  scanAndSwitchOnForeground,
} from '@/lib/push'
import { LOCAL, useEngines } from '@/link/engines'
import { type RpcClient, RpcError } from '@/rpc/client'
import { type Discovery, UnsupportedCapability } from '@/rpc/discovery'
import { scope } from '@/store/engine-scope'

import type { TalkOpenWith } from '@/lib/ios-call'

export type { TalkOpenWith }

/** Normalized response returned by the engine RPC `session_speak_last`. */
export interface SpeakLastResult {
  audioB64?: string
  mime?: string
  url?: string
  headers?: Record<string, string>
  text?: string
}

export type SpeakLastOutcome =
  | { status: 'ok'; result: SpeakLastResult }
  | { status: 'unsupported' }
  | { status: 'refused'; message: string }

export interface PushActionDeps {
  navigateChat: (sessionId: string) => void
  navigateTalk: (sessionId: string) => void
  /** Open one Inbox item (`/attention/$id`), for `needs_you` alerts that have no chat. */
  navigateAttention: (attentionId: string) => void
  startCall: (engineId: string, sessionId: string, openWith?: TalkOpenWith) => Promise<void>
  playAudioB64?: (audioB64: string, mime?: string) => Promise<void>
  fetchAudioUrl?: (url: string, headers?: Record<string, string>) => Promise<{ bytes: Uint8Array; mime?: string }>
  speakFallbackText?: (engineId: string, sessionId: string, text: string) => Promise<void>
  waitForConnection?: (engineId: string, timeoutMs?: number) => Promise<{ client: RpcClient; discovery: Discovery } | null>
  notifyError?: (msg: string) => void
  notifyInfo?: (msg: string) => void
}

const DEFAULT_CONNECT_TIMEOUT_MS = 15_000

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null
}

function nonEmptyString(v: unknown): string | undefined {
  if (typeof v !== 'string') return undefined
  const t = v.trim()
  return t.length > 0 ? t : undefined
}

function isMethodNotFound(err: unknown): boolean {
  if (err instanceof UnsupportedCapability) return true
  if (err instanceof RpcError && err.code === -32601) return true
  return isRecord(err) && err.code === -32601
}

function parseHeaders(v: unknown): Record<string, string> | undefined {
  if (!isRecord(v)) return undefined
  const out: Record<string, string> = {}
  let any = false
  for (const [k, val] of Object.entries(v)) {
    if (typeof val === 'string' && val.length > 0) {
      out[k] = val
      any = true
    }
  }
  return any ? out : undefined
}

/** Parse the JSON-RPC result of `session_speak_last` across supported audio/url/text shapes. */
export function parseSpeakLastResult(raw: unknown): SpeakLastResult | null {
  if (!isRecord(raw)) return null
  const audioB64 =
    nonEmptyString(raw.audio_b64) ??
    nonEmptyString(raw.audioB64) ??
    nonEmptyString(raw.audio) ??
    nonEmptyString(raw.data) ??
    nonEmptyString(raw.clip_b64)
  const mime =
    nonEmptyString(raw.mime) ??
    nonEmptyString(raw.content_type) ??
    nonEmptyString(raw.contentType) ??
    nonEmptyString(raw.format)
  const url =
    nonEmptyString(raw.url) ??
    nonEmptyString(raw.audio_url) ??
    nonEmptyString(raw.audioUrl) ??
    nonEmptyString(raw.clip_url)
  const headers = parseHeaders(raw.headers)
  const text = nonEmptyString(raw.text)

  if (!audioB64 && !url && !text) return null
  const out: SpeakLastResult = {}
  if (audioB64 !== undefined) out.audioB64 = audioB64
  if (mime !== undefined) out.mime = mime
  if (url !== undefined) out.url = url
  if (headers !== undefined) out.headers = headers
  if (text !== undefined) out.text = text
  return out
}

/** Encode raw bytes into standard base64 for passing to native `ios_audio_play`. */
export function bytesToBase64(bytes: Uint8Array): string {
  let binary = ''
  const chunk = 0x8000
  for (let i = 0; i < bytes.length; i += chunk) {
    const slice = bytes.subarray(i, Math.min(i + chunk, bytes.length))
    binary += String.fromCharCode(...slice)
  }
  return btoa(binary)
}

/** Resolve which paired remote engine a notification payload targets. */
export function resolveTargetEngineId(hint?: string): string | null {
  const { engines, active } = useEngines.getState()
  const paired = engines.filter((e) => e.id !== LOCAL && e.pairedAt > 0)
  if (hint && paired.some((e) => e.id === hint)) return hint
  if (active !== LOCAL && paired.some((e) => e.id === active)) return active
  if (paired.length === 1) return paired[0]!.id
  return null
}

/** Wait until `engineId`'s engine-scope RPC connection is open (or return `null` on timeout). */
export function waitForEngineConnection(
  engineId: string,
  timeoutMs = DEFAULT_CONNECT_TIMEOUT_MS,
): Promise<{ client: RpcClient; discovery: Discovery } | null> {
  const store = scope(engineId).connection
  const cur = store.getState()
  if (cur.state === 'open' && cur.client && cur.discovery.phase === 'ready') {
    return Promise.resolve({ client: cur.client, discovery: cur.discovery })
  }
  return new Promise((resolve) => {
    let done = false
    const finish = (val: { client: RpcClient; discovery: Discovery } | null) => {
      if (done) return
      done = true
      clearTimeout(timer)
      unsub()
      resolve(val)
    }
    const check = () => {
      const s = store.getState()
      if (s.state === 'open' && s.client && s.discovery.phase === 'ready') {
        finish({ client: s.client, discovery: s.discovery })
      }
    }
    const unsub = store.subscribe(check)
    const timer = setTimeout(() => {
      const s = store.getState()
      if (s.state === 'open' && s.client) {
        finish({ client: s.client, discovery: s.discovery })
      } else {
        finish(null)
      }
    }, timeoutMs)
    check()
  })
}

/** Build JSON-RPC params for `session_speak_last` matching the engine's advertised OpenRPC schema. */
export function buildSpeakLastParams(
  discovery: Discovery,
  session: string,
  turn?: string,
): unknown[] {
  const method =
    discovery.phase === 'ready' && discovery.document
      ? discovery.document.methods.find((m) => m.name === 'session_speak_last')
      : undefined
  // Positional 2-arg signature `(session, turn?)` vs single object param `({ session, turn? })`.
  if (method && method.params.length >= 2) {
    return turn !== undefined ? [session, turn] : [session, null]
  }
  const obj: Record<string, string> = { session }
  if (turn !== undefined) obj.turn = turn
  return [obj]
}

/** Invoke `session_speak_last` on the connected engine, handling unsupported engines and clean refusals. */
export async function callSessionSpeakLast(
  client: RpcClient,
  discovery: Discovery,
  session: string,
  turn?: string,
): Promise<SpeakLastOutcome> {
  if (
    discovery.phase === 'ready' &&
    discovery.document &&
    !discovery.document.methods.some((m) => m.name === 'session_speak_last')
  ) {
    return { status: 'unsupported' }
  }
  const params = buildSpeakLastParams(discovery, session, turn)
  try {
    const raw = await client.call<unknown>('session_speak_last', params)
    const parsed = parseSpeakLastResult(raw)
    if (!parsed) {
      return { status: 'refused', message: 'No spoken reply available for this chat.' }
    }
    return { status: 'ok', result: parsed }
  } catch (err) {
    if (isMethodNotFound(err)) {
      return { status: 'unsupported' }
    }
    const message = err instanceof Error ? err.message : String(err)
    return { status: 'refused', message: message || 'Unable to read the last reply aloud.' }
  }
}

/** Default native iOS / web audio playback for base64-encoded clips. */
export async function defaultPlayAudioB64(audioB64: string, mime = 'audio/mp4'): Promise<void> {
  if (isIos()) {
    await invoke<void>('ios_audio_play', { audioB64 })
    return
  }
  if (typeof Audio === 'undefined') {
    throw new Error('Audio playback is unavailable in this environment.')
  }
  const src = audioB64.startsWith('data:') ? audioB64 : `data:${mime};base64,${audioB64}`
  const el = new Audio(src)
  await el.play()
}

async function defaultFetchAudioUrl(
  url: string,
  headers?: Record<string, string>,
): Promise<{ bytes: Uint8Array; mime?: string }> {
  const res = await fetch(url, headers ? { headers } : undefined)
  if (!res.ok) {
    throw new Error(`Failed to fetch audio clip (${res.status})`)
  }
  const buf = await res.arrayBuffer()
  const mime = res.headers.get('content-type') ?? undefined
  return mime ? { bytes: new Uint8Array(buf), mime } : { bytes: new Uint8Array(buf) }
}

/** Stop any active native iOS read-aloud audio playback. */
export async function stopNativeReadAloud(): Promise<void> {
  if (!isIos()) return
  await invoke<void>('ios_audio_stop').catch(() => undefined)
}

/**
 * Execute an interactive push notification tap/action:
 * - `theuth.call_me`: switch engine, open `/talk/$session`, and start the Talk call with `open_with`.
 * - `theuth.read_aloud`: switch engine, open `/c/$session`, call `session_speak_last`, and play audio.
 * - Default tap: switch engine and open `/c/$session`; with no session but an `attention` id, open that
 *   Inbox item; with neither, scan foreground alerts.
 */
export async function handlePushTapAction(
  payload: PushTapPayload,
  deps: PushActionDeps,
): Promise<void> {
  const errToast = deps.notifyError ?? ((m: string) => toast.error(m))
  const infoToast = deps.notifyInfo ?? ((m: string) => toast.info(m))
  const playB64 = deps.playAudioB64 ?? defaultPlayAudioB64
  const fetchUrl = deps.fetchAudioUrl ?? defaultFetchAudioUrl
  const waitConn = deps.waitForConnection ?? waitForEngineConnection

  const targetEngineId = resolveTargetEngineId(payload.engine)
  if (targetEngineId && useEngines.getState().active !== targetEngineId) {
    useEngines.getState().setActive(targetEngineId)
  }

  // 1. "Call me" action from `theuth.needs_you`
  if (payload.action === PUSH_ACTION_CALL_ME) {
    if (!payload.session) {
      errToast('Notification did not specify a session to call.')
      return
    }
    if (!targetEngineId) {
      errToast('Select a paired remote engine to start a call.')
      return
    }
    deps.navigateTalk(payload.session)
    const openWith: TalkOpenWith | undefined = payload.attention
      ? { kind: 'needs_you', attention: payload.attention }
      : undefined
    await deps.startCall(targetEngineId, payload.session, openWith)
    return
  }

  // 2. "Read aloud" action from `theuth.response_ready`
  if (payload.action === PUSH_ACTION_READ_ALOUD) {
    if (!payload.session) {
      errToast('Notification did not specify a session to read aloud.')
      return
    }
    deps.navigateChat(payload.session)
    if (!targetEngineId) {
      errToast('No paired remote engine available to read aloud.')
      return
    }
    const conn = await waitConn(targetEngineId)
    if (!conn) {
      errToast('Could not connect to engine to read the reply aloud.')
      return
    }
    const outcome = await callSessionSpeakLast(
      conn.client,
      conn.discovery,
      payload.session,
      payload.turn,
    )
    if (outcome.status === 'unsupported') {
      infoToast('This engine does not support reading replies aloud yet.')
      return
    }
    if (outcome.status === 'refused') {
      infoToast(outcome.message)
      return
    }
    const { result } = outcome
    try {
      if (result.audioB64) {
        await playB64(result.audioB64, result.mime)
      } else if (result.url) {
        const fetched = await fetchUrl(result.url, result.headers)
        await playB64(bytesToBase64(fetched.bytes), result.mime ?? fetched.mime)
      } else if (result.text && deps.speakFallbackText) {
        await deps.speakFallbackText(targetEngineId, payload.session, result.text)
      } else {
        infoToast('No audio returned for the last reply.')
      }
    } catch (e) {
      errToast(e instanceof Error ? e.message : String(e))
    }
    return
  }

  // 3. Default tap on notification body: open target chat if session is known. A `needs_you` item
  //    with both a chat and an attention id opens the chat, where its card is answered inline.
  if (payload.session) {
    deps.navigateChat(payload.session)
    return
  }

  // 4. Attention-only `needs_you` (task review, decision, approval without a chat): open the Inbox item.
  if (payload.attention) {
    deps.navigateAttention(payload.attention)
    return
  }

  // 5. Legacy / zero-metadata fallback
  if (!targetEngineId) {
    await scanAndSwitchOnForeground()
  }
}
