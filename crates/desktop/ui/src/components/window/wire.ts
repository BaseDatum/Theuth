// 240 §3: Frozen wire types, 32-byte binary frame header codec, control-stream messages,
// and generic RpcClient helpers for live native window panes (`show_window`).
// Hand-written against §3 so Lane 6 builds independently of generated `src/rpc/bindings/**`.

import type { RpcClient } from '@/rpc/client'

export const WINDOW_VIEW_OPENED_TOPIC = 'computer.window-view-opened@1' as const
export const DESKTOP_VIEWING_TOPIC = 'computer.desktop-viewing@1' as const

export interface WindowViewOpenedEvent {
  type: 'WindowViewOpened'
  session: string
  call_id: string
  window_id: string
  title: string
  app: string
  engine?: string | null
  interactive: boolean
}

export interface DesktopViewingChangedEvent {
  type: 'DesktopViewingChanged'
  active_viewers: number
  displays: string[]
}

export interface DisplayDescriptor {
  id: string
  index: number
  native_id: number
  name: string
  main: boolean
  x: number
  y: number
  width: number
  height: number
  scale: number
}

export interface DesktopStatus {
  available: boolean
  has_display: boolean
  capture_permission: boolean
  input_permission: boolean
  interactive: boolean
  reason?: string | null
  platform?: HostPlatform | null
  displays: DisplayDescriptor[]
  viewing_count: number
}

/** Whether a canonical window ID targets a whole physical desktop display (`display-<id>`). */
export function isDesktopWindowId(windowId: string): boolean {
  const bare = windowId.includes(':') ? windowId.slice(windowId.indexOf(':') + 1) : windowId
  return bare.startsWith('display-')
}

export type CodecKind = 'avc1' | 'hvc1' | 'jpeg'
export type ControlMode = 'pid' | 'hid'
export type RemoteWindowPolicy = 'allow' | 'view_only' | 'off'

export type EncoderBackend =
  | 'videotoolbox'
  | 'mediafoundation'
  | 'vaapi'
  | 'nvenc'
  | 'openh264'
  | 'jpeg'

export type HostPlatform =
  | 'macos'
  | 'windows'
  | 'linux-x11'
  | 'linux-wayland'

/** Single unified capability object carried in BOTH WindowOpenReply and Geometry (0x05). */
export interface WindowCapabilities {
  background_input: boolean
  resize: boolean
  virtual_display: boolean
  take_control: boolean
  encoder: EncoderBackend
  platform: HostPlatform
}

export interface WindowBounds {
  x: number
  y: number
  width: number
  height: number
}

export interface WindowSummary {
  window_id: string
  title: string
  app: string
  pid: number
  bounds: WindowBounds | null
  focused: boolean
  minimized: boolean
}

export interface WindowOpenReq {
  window_id: string
  engine?: string | null
  codecs: CodecKind[]
  prefer_hevc?: boolean
  max_edge?: number | null
  fps?: number | null
  scale?: number | null
}

export interface WindowOpenReply {
  stream_id: string
  /** Server-resolved concrete window ID (e.g. `"wl-pw-42"` after opening `"wl-pick"`). */
  window_id?: string | null
  ws_url: string | null
  codec: CodecKind
  width_px: number
  height_px: number
  logical_w: number
  logical_h: number
  scale: number
  title: string
  app: string
  interactive: boolean
  control_mode: ControlMode
  degraded_inplace: boolean
  capabilities: WindowCapabilities
  driver_host: 'desktop' | 'engine' | 'fallback'
}

export interface KeyModifiers {
  shift: boolean
  ctrl: boolean
  alt: boolean
  meta: boolean
}

export type MouseButton = 'left' | 'right' | 'middle'

export type WindowInputEvent =
  | { kind: 'move'; x: number; y: number }
  | { kind: 'mouse_down'; x: number; y: number; button: MouseButton; click_count: number; modifiers: KeyModifiers }
  | { kind: 'mouse_up'; x: number; y: number; button: MouseButton; click_count: number; modifiers: KeyModifiers }
  | { kind: 'scroll'; x: number; y: number; dx: number; dy: number; pixel_delta: boolean; modifiers: KeyModifiers }
  | { kind: 'key_down'; dom_code: string; text?: string | null; modifiers: KeyModifiers; repeat?: boolean }
  | { kind: 'key_up'; dom_code: string; modifiers: KeyModifiers }
  | { kind: 'type_text'; text: string }
  | { kind: 'chord'; chord: string }

export interface WindowInputReply {
  ok: boolean
  occluded_by_self?: boolean
}

export interface WindowResizeReply {
  requested_w: number
  requested_h: number
  actual_w: number
  actual_h: number
  clamped: boolean
}

export interface ControlModeReply {
  mode: ControlMode
  degraded_inplace: boolean
  capabilities: WindowCapabilities
}

// ---------------------------------------------------------------------------
// §3.4 Binary Frame Wire Format (32-byte fixed big-endian header + payload)
// ---------------------------------------------------------------------------

export const FRAME_VERSION = 1
export const FRAME_HEADER_BYTES = 32
/** Max payload ceiling (8 MiB), matching `crates/winstream/src/frame.rs`. */
export const MAX_FRAME_PAYLOAD_BYTES = 8 * 1024 * 1024

export const FrameType = {
  VideoConfig: 0x01,
  VideoKey: 0x02,
  VideoDelta: 0x03,
  JpegFrame: 0x04,
  Geometry: 0x05,
  Closed: 0x06,
  Error: 0x07,
  ClientControl: 0x10,
} as const

export type FrameTypeValue = (typeof FrameType)[keyof typeof FrameType]

export const FrameFlags = {
  CODEC_HEVC: 0x0001,
  HIDPI_2X: 0x0002,
  DEGRADED_INPLACE: 0x0004,
  CONTROL_HID: 0x0008,
} as const

export interface WindowFrameHeader {
  version: number
  frameType: FrameTypeValue
  flags: number
  gopId: number
  seq: number
  /** Presentation timestamp in microseconds. */
  ptsUs: number
  widthPx: number
  heightPx: number
  logicalW: number
  logicalH: number
  payloadLen: number
}

export interface WindowFrame {
  header: WindowFrameHeader
  payload: Uint8Array<ArrayBuffer>
}

export interface VideoConfigPayload {
  codec: string
  extradata: Uint8Array<ArrayBuffer>
}

export interface GeometryPayload {
  /** Optional server-resolved concrete window ID when sent by the host. */
  window_id?: string | null
  logical_w: number
  logical_h: number
  window_x: number
  window_y: number
  scale: number
  clamped: boolean
  title: string
  focused: boolean
  control_mode: ControlMode
  degraded_inplace: boolean
  capabilities: WindowCapabilities
}

export interface ClosedPayload {
  reason: string
}

export const ERROR_CODE_SESSION_LOCKED = 'session_locked' as const

export interface ErrorPayload {
  message: string
  recoverable: boolean
  code?: string | null
}

export type ClientControlMsg =
  | { op: 'input'; event: WindowInputEvent }
  | { op: 'resize'; width: number; height: number }
  /** `warp_to`: target pointer position as fractions 0..1 of the window bounds, origin top-left (host clamps); absent = no pointer move. */
  | { op: 'focus'; pop_out: boolean; warp_to?: { x: number; y: number } }
  | { op: 'control_mode'; mode: ControlMode }
  | { op: 'request_idr' }
  | { op: 'quality'; max_edge?: number | null; fps?: number | null; scale?: number | null }

const VALID_FRAME_TYPES = new Set<number>(Object.values(FrameType))
const utf8Enc = new TextEncoder()
const utf8Dec = new TextDecoder()

/** Parse a 32-byte big-endian binary frame header + payload slice. Throws on malformed or oversized frames. */
export function decodeWindowFrame(input: ArrayBuffer | Uint8Array): WindowFrame {
  const bytes =
    input instanceof Uint8Array
      ? input
      : new Uint8Array(input)
  if (bytes.byteLength < FRAME_HEADER_BYTES) {
    throw new Error(`window frame too short: ${bytes.byteLength} bytes (need >= ${FRAME_HEADER_BYTES})`)
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  const version = view.getUint8(0)
  if (version !== FRAME_VERSION) {
    throw new Error(`unsupported window frame version: ${version}`)
  }
  const rawType = view.getUint8(1)
  if (!VALID_FRAME_TYPES.has(rawType)) {
    throw new Error(`unknown window frame type: 0x${rawType.toString(16)}`)
  }
  const flags = view.getUint16(2, false)
  const gopId = view.getUint32(4, false)
  const seq = view.getUint32(8, false)
  const ptsHi = view.getUint32(12, false)
  const ptsLo = view.getUint32(16, false)
  const ptsUs = ptsHi * 0x1_0000_0000 + ptsLo
  const widthPx = view.getUint16(20, false)
  const heightPx = view.getUint16(22, false)
  const logicalW = view.getUint16(24, false)
  const logicalH = view.getUint16(26, false)
  const payloadLen = view.getUint32(28, false)

  if (payloadLen > MAX_FRAME_PAYLOAD_BYTES) {
    throw new Error(`window frame payload exceeds 8 MiB ceiling: ${payloadLen}`)
  }
  const expectedTotal = FRAME_HEADER_BYTES + payloadLen
  if (bytes.byteLength < expectedTotal) {
    throw new Error(`window frame truncated: have ${bytes.byteLength} bytes, header declares ${expectedTotal}`)
  }
  if (bytes.byteLength !== expectedTotal) {
    throw new Error(`window frame trailing bytes: have ${bytes.byteLength}, header declares ${expectedTotal}`)
  }

  const payload = new Uint8Array(payloadLen)
  payload.set(bytes.subarray(FRAME_HEADER_BYTES, expectedTotal))

  return {
    header: {
      version,
      frameType: rawType as FrameTypeValue,
      flags,
      gopId,
      seq,
      ptsUs,
      widthPx,
      heightPx,
      logicalW,
      logicalH,
      payloadLen,
    },
    payload,
  }
}

/** Serialize a 32-byte big-endian binary frame header + payload. */
export function encodeWindowFrame(
  header: Omit<WindowFrameHeader, 'version' | 'payloadLen'> & { version?: number },
  payload: Uint8Array = new Uint8Array(0),
): Uint8Array<ArrayBuffer> {
  if (payload.byteLength > MAX_FRAME_PAYLOAD_BYTES) {
    throw new Error(`window frame payload exceeds 8 MiB ceiling: ${payload.byteLength}`)
  }
  const out = new Uint8Array(FRAME_HEADER_BYTES + payload.byteLength)
  const view = new DataView(out.buffer, out.byteOffset, out.byteLength)
  const pts = Math.max(0, Math.floor(header.ptsUs))
  const ptsHi = Math.floor(pts / 0x1_0000_0000) >>> 0
  const ptsLo = (pts >>> 0)

  view.setUint8(0, header.version ?? FRAME_VERSION)
  view.setUint8(1, header.frameType)
  view.setUint16(2, header.flags & 0xffff, false)
  view.setUint32(4, header.gopId >>> 0, false)
  view.setUint32(8, header.seq >>> 0, false)
  view.setUint32(12, ptsHi, false)
  view.setUint32(16, ptsLo, false)
  view.setUint16(20, header.widthPx & 0xffff, false)
  view.setUint16(22, header.heightPx & 0xffff, false)
  view.setUint16(24, header.logicalW & 0xffff, false)
  view.setUint16(26, header.logicalH & 0xffff, false)
  view.setUint32(28, payload.byteLength >>> 0, false)
  out.set(payload, FRAME_HEADER_BYTES)
  return out
}

/** Encode a `ClientControl (0x10)` binary frame carrying UTF-8 JSON `ClientControlMsg`. */
export function encodeClientControlFrame(msg: ClientControlMsg, seq = 0): Uint8Array<ArrayBuffer> {
  const payload = utf8Enc.encode(JSON.stringify(msg))
  return encodeWindowFrame(
    {
      frameType: FrameType.ClientControl,
      flags: 0,
      gopId: 0,
      seq,
      ptsUs: 0,
      widthPx: 0,
      heightPx: 0,
      logicalW: 0,
      logicalH: 0,
    },
    payload,
  )
}

/** Parse a `VideoConfig (0x01)` payload: `[codec_str_len: u8][codec_str: UTF-8][extradata: avcC/hvcC]`. */
export function decodeVideoConfigPayload(payload: Uint8Array): VideoConfigPayload {
  if (payload.byteLength < 1) {
    throw new Error('empty VideoConfig payload')
  }
  const codecLen = payload[0]!
  if (codecLen === 0 || 1 + codecLen > payload.byteLength) {
    throw new Error(`invalid VideoConfig codec length: ${codecLen} (payload ${payload.byteLength} bytes)`)
  }
  const codec = utf8Dec.decode(payload.subarray(1, 1 + codecLen))
  const extraLen = payload.byteLength - (1 + codecLen)
  const extradata = new Uint8Array(extraLen)
  extradata.set(payload.subarray(1 + codecLen))
  return { codec, extradata }
}

/** Build a `VideoConfig (0x01)` payload (primarily for tests). */
export function encodeVideoConfigPayload(codec: string, extradata: Uint8Array): Uint8Array<ArrayBuffer> {
  const codecBytes = utf8Enc.encode(codec)
  if (codecBytes.byteLength === 0 || codecBytes.byteLength > 255) {
    throw new Error(`invalid VideoConfig codec string length: ${codecBytes.byteLength}`)
  }
  const out = new Uint8Array(1 + codecBytes.byteLength + extradata.byteLength)
  out[0] = codecBytes.byteLength
  out.set(codecBytes, 1)
  out.set(extradata, 1 + codecBytes.byteLength)
  return out
}

export function decodeGeometryPayload(payload: Uint8Array): GeometryPayload {
  return JSON.parse(utf8Dec.decode(payload)) as GeometryPayload
}

export function decodeClosedPayload(payload: Uint8Array): ClosedPayload {
  return JSON.parse(utf8Dec.decode(payload)) as ClosedPayload
}

export function decodeErrorPayload(payload: Uint8Array): ErrorPayload {
  return JSON.parse(utf8Dec.decode(payload)) as ErrorPayload
}

// ---------------------------------------------------------------------------
// §3.2 Generic RpcClient helpers (independent of generated bindings)
// ---------------------------------------------------------------------------

export const WINDOW_RPC_METHODS = [
  'window_list',
  'window_open',
  'window_close',
  'window_input',
  'window_resize',
  'window_focus',
  'window_control_mode',
  'window_request_idr',
  'desktop_status',
  'desktop_stop_viewing',
] as const

export type WindowRpcClient = Pick<RpcClient, 'call'>

export function windowRpc(client: WindowRpcClient) {
  return {
    windowList: (app?: string | null, engine?: string | null) =>
      client.call<WindowSummary[]>('window_list', [app ?? null, engine ?? null]),
    windowOpen: (req: WindowOpenReq) =>
      client.call<WindowOpenReply>('window_open', [req]),
    windowClose: (streamId: string, engine?: string | null) =>
      client.call<void>('window_close', [streamId, engine ?? null]),
    windowInput: (windowId: string, event: WindowInputEvent, engine?: string | null) =>
      client.call<WindowInputReply>('window_input', [windowId, event, engine ?? null]),
    windowResize: (windowId: string, width: number, height: number, engine?: string | null) =>
      client.call<WindowResizeReply>('window_resize', [windowId, width, height, engine ?? null]),
    windowFocus: (windowId: string, popOut?: boolean | null, engine?: string | null) =>
      client.call<void>('window_focus', [windowId, popOut ?? null, engine ?? null]),
    windowControlMode: (windowId: string, mode: ControlMode, engine?: string | null) =>
      client.call<ControlModeReply>('window_control_mode', [windowId, mode, engine ?? null]),
    windowRequestIdr: (windowId: string, engine?: string | null) =>
      client.call<void>('window_request_idr', [windowId, engine ?? null]),
    desktopStatus: (engine?: string | null, promptPermission = false) =>
      client.call<DesktopStatus>('desktop_status', [engine ?? null, promptPermission]),
    desktopStopViewing: () =>
      client.call<number>('desktop_stop_viewing', []),
  }
}
