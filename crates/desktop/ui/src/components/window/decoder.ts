// 240 §3.6 & §4.2: WebCodecs `VideoDecoder` + `probeCodecs()` + binary JPEG fallback.
// Covers macOS/iOS WKWebView (VideoToolbox, immediate `frame.close()`),
// Windows WebView2 (avc1 universal, hvc1 with HEVC Video Extensions),
// and Linux WebKitGTK (>= 2.44 GStreamer WebCodecs, graceful JPEG fallback otherwise).

import {
  type CodecKind,
  FrameType,
  type WindowFrame,
  decodeVideoConfigPayload,
} from './wire'

/** Candidate H.264 RFC 6381 strings probed in order: High L4.0, Main L4.0, Constrained Baseline L4.0 (openh264). */
export const AVC_PROBE_CODECS = ['avc1.640028', 'avc1.4D4028', 'avc1.42E028'] as const
/** Candidate HEVC RFC 6381 string (strictly `hvc1.*`, never `hev1.*`). */
export const HEVC_PROBE_CODEC = 'hvc1.1.6.L123.B0' as const

const MAX_DECODE_QUEUE_SIZE = 4
const MAX_CONSECUTIVE_DECODER_ERRORS = 3

function bytesEqual(a: Uint8Array | null | undefined, b: Uint8Array | null | undefined): boolean {
  const aLen = a?.byteLength ?? 0
  const bLen = b?.byteLength ?? 0
  if (aLen !== bLen) return false
  if (aLen === 0) return true
  for (let i = 0; i < aLen; i += 1) {
    if (a![i] !== b![i]) return false
  }
  return true
}

/** Minimal canvas surface contract accepted by `WindowVideoDecoder` (DOM canvas or test double). */
export interface CanvasSurface {
  width: number
  height: number
  getContext(contextId: '2d'): Canvas2DContext | null
}

export interface Canvas2DContext {
  drawImage(image: CanvasImageSource, dx: number, dy: number, dWidth: number, dHeight: number): void
}

export interface WindowVideoDecoderOptions {
  canvas: CanvasSurface
  onRequestIdr: () => void
  onFallbackToJpeg: (reason: string) => void
  onDimensions?: (widthPx: number, heightPx: number) => void
}

async function isCodecSupported(codec: string): Promise<boolean> {
  try {
    const res = await VideoDecoder.isConfigSupported({
      codec,
      hardwareAcceleration: 'prefer-hardware',
      optimizeForLatency: true,
    })
    return res.supported === true
  } catch {
    return false
  }
}

/**
 * Probe WebCodecs support before opening a window stream (§3.6).
 * Always terminates with `'jpeg'` as the universal fallback.
 */
export async function probeCodecs(opts?: { preferHevc?: boolean }): Promise<CodecKind[]> {
  const secure =
    typeof globalThis.isSecureContext === 'boolean'
      ? globalThis.isSecureContext
      : typeof window !== 'undefined' && window.isSecureContext === true

  if (!secure || typeof globalThis.VideoDecoder !== 'function') {
    return ['jpeg']
  }

  let hasAvc = false
  for (const codec of AVC_PROBE_CODECS) {
    if (await isCodecSupported(codec)) {
      hasAvc = true
      break
    }
  }
  const hasHevc = await isCodecSupported(HEVC_PROBE_CODEC)

  const codecs: CodecKind[] = []
  if (opts?.preferHevc) {
    if (hasHevc) codecs.push('hvc1')
    if (hasAvc) codecs.push('avc1')
  } else {
    if (hasAvc) codecs.push('avc1')
    if (hasHevc) codecs.push('hvc1')
  }
  codecs.push('jpeg')
  return codecs
}

/**
 * Decodes `VideoConfig (0x01)`, `VideoKey (0x02)`, `VideoDelta (0x03)`, and `JpegFrame (0x04)`
 * packets onto a 2D `<canvas>` with immediate `VideoFrame.close()` / `ImageBitmap.close()`,
 * `gopId` guard, queue-depth reset + IDR request, and 3-error automatic JPEG fallback.
 */
export class WindowVideoDecoder {
  readonly #canvas: CanvasSurface
  readonly #ctx: Canvas2DContext | null
  readonly #onRequestIdr: () => void
  readonly #onFallbackToJpeg: (reason: string) => void
  readonly #onDimensions?: (widthPx: number, heightPx: number) => void

  #decoder: VideoDecoder | null = null
  #currentConfig: VideoDecoderConfig | null = null
  #currentExtradata: Uint8Array<ArrayBuffer> | null = null
  #awaitingKey = true
  #activeGopId = -1
  #consecutiveErrors = 0
  #fallbackTriggered = false
  #closed = false
  #lastWidthPx = 0
  #lastHeightPx = 0

  #jpegBusy = false
  #pendingJpeg: WindowFrame | null = null

  constructor(opts: WindowVideoDecoderOptions) {
    this.#canvas = opts.canvas
    this.#ctx = opts.canvas.getContext('2d')
    this.#onRequestIdr = opts.onRequestIdr
    this.#onFallbackToJpeg = opts.onFallbackToJpeg
    this.#onDimensions = opts.onDimensions
  }

  get awaitingKey(): boolean {
    return this.#awaitingKey
  }

  get activeGopId(): number {
    return this.#activeGopId
  }

  get consecutiveErrors(): number {
    return this.#consecutiveErrors
  }

  handleFrame(frame: WindowFrame): void {
    if (this.#closed) return
    switch (frame.header.frameType) {
      case FrameType.VideoConfig:
        this.#handleVideoConfig(frame)
        break
      case FrameType.VideoKey:
        this.#handleVideoKey(frame)
        break
      case FrameType.VideoDelta:
        this.#handleVideoDelta(frame)
        break
      case FrameType.JpegFrame:
        this.#handleJpegFrame(frame)
        break
      default:
        break
    }
  }

  destroy(): void {
    this.#closed = true
    this.#pendingJpeg = null
    this.#closeDecoder()
  }

  #closeDecoder(): void {
    const dec = this.#decoder
    this.#decoder = null
    if (!dec) return
    try {
      if (dec.state !== 'closed') dec.close()
    } catch {
      // Ignore WebCodecs close errors on already-closed or errored decoders.
    }
  }

  #ensureDecoder(): VideoDecoder | null {
    if (typeof globalThis.VideoDecoder !== 'function') {
      this.#triggerFallback('WebCodecs VideoDecoder is unavailable')
      return null
    }
    if (!this.#decoder || this.#decoder.state === 'closed') {
      this.#decoder = new VideoDecoder({
        output: (vf) => this.#onVideoFrame(vf),
        error: (err) => this.#handleDecoderError(err),
      })
    }
    return this.#decoder
  }

  #handleVideoConfig(frame: WindowFrame): void {
    let parsed: { codec: string; extradata: Uint8Array<ArrayBuffer> }
    try {
      parsed = decodeVideoConfigPayload(frame.payload)
    } catch (e) {
      this.#handleDecoderError(e)
      return
    }

    const dec = this.#ensureDecoder()
    if (!dec) return

    // Skip reset/configure when the decoder is already configured with the exact same
    // codec and extradata (e.g. redundant VideoConfig emitted before forced IDRs).
    if (
      dec.state === 'configured' &&
      this.#currentConfig !== null &&
      this.#currentConfig.codec === parsed.codec &&
      bytesEqual(this.#currentExtradata, parsed.extradata)
    ) {
      if (frame.header.widthPx > 0 && frame.header.heightPx > 0) {
        this.#lastWidthPx = frame.header.widthPx
        this.#lastHeightPx = frame.header.heightPx
      }
      return
    }

    const config: VideoDecoderConfig = {
      codec: parsed.codec,
      ...(parsed.extradata.byteLength > 0 ? { description: parsed.extradata } : {}),
      hardwareAcceleration: 'prefer-hardware',
      optimizeForLatency: true,
    }
    try {
      if (dec.state === 'configured') {
        dec.reset()
      }
      dec.configure(config)
      this.#currentConfig = config
      this.#currentExtradata = parsed.extradata
      this.#awaitingKey = true
      this.#activeGopId = -1
      if (frame.header.widthPx > 0 && frame.header.heightPx > 0) {
        this.#lastWidthPx = frame.header.widthPx
        this.#lastHeightPx = frame.header.heightPx
      }
    } catch (e) {
      this.#handleDecoderError(e)
    }
  }

  #handleVideoKey(frame: WindowFrame): void {
    let dec = this.#decoder
    if (!dec || dec.state !== 'configured') {
      if (!this.#currentConfig) {
        this.#awaitingKey = true
        this.#onRequestIdr()
        return
      }
      dec = this.#ensureDecoder()
      if (!dec) return
      try {
        dec.configure(this.#currentConfig)
      } catch (e) {
        this.#handleDecoderError(e)
        return
      }
    }

    if (dec.decodeQueueSize > MAX_DECODE_QUEUE_SIZE) {
      this.#resetForBackpressure()
      return
    }

    this.#activeGopId = frame.header.gopId
    this.#awaitingKey = false
    if (frame.header.widthPx > 0 && frame.header.heightPx > 0) {
      this.#lastWidthPx = frame.header.widthPx
      this.#lastHeightPx = frame.header.heightPx
    }

    try {
      dec.decode(
        new EncodedVideoChunk({
          type: 'key',
          timestamp: frame.header.ptsUs,
          data: frame.payload,
        }),
      )
    } catch (e) {
      this.#handleDecoderError(e)
    }
  }

  #handleVideoDelta(frame: WindowFrame): void {
    if (this.#awaitingKey || frame.header.gopId < this.#activeGopId) {
      return
    }
    if (this.#activeGopId >= 0 && frame.header.gopId > this.#activeGopId) {
      // Missed the new GOP's IDR keyframe; drop delta and request a fresh IDR.
      this.#awaitingKey = true
      this.#onRequestIdr()
      return
    }
    const dec = this.#decoder
    if (!dec || dec.state !== 'configured') {
      this.#awaitingKey = true
      this.#onRequestIdr()
      return
    }
    if (dec.decodeQueueSize > MAX_DECODE_QUEUE_SIZE) {
      this.#resetForBackpressure()
      return
    }

    try {
      dec.decode(
        new EncodedVideoChunk({
          type: 'delta',
          timestamp: frame.header.ptsUs,
          data: frame.payload,
        }),
      )
    } catch (e) {
      this.#handleDecoderError(e)
    }
  }

  #resetForBackpressure(): void {
    const dec = this.#decoder
    if (dec && dec.state !== 'closed') {
      try {
        dec.reset()
        if (this.#currentConfig) dec.configure(this.#currentConfig)
      } catch {
        this.#closeDecoder()
      }
    }
    this.#awaitingKey = true
    this.#onRequestIdr()
  }

  #onVideoFrame(vf: VideoFrame): void {
    try {
      if (this.#closed) return
      const w = vf.displayWidth || vf.codedWidth || this.#lastWidthPx
      const h = vf.displayHeight || vf.codedHeight || this.#lastHeightPx
      this.#paint(vf, w, h)
      this.#consecutiveErrors = 0
    } finally {
      // Mandatory on macOS/iOS WebKit to prevent IOSurface pool exhaustion.
      vf.close()
    }
  }

  #handleJpegFrame(frame: WindowFrame): void {
    if (this.#jpegBusy) {
      // Keep only the latest JPEG while one is decoding so slow hosts never queue frames.
      this.#pendingJpeg = frame
      return
    }
    this.#jpegBusy = true
    void this.#decodeJpeg(frame)
  }

  async #decodeJpeg(frame: WindowFrame): Promise<void> {
    try {
      const blob = new Blob([frame.payload], { type: 'image/jpeg' })
      const bmp = await createImageBitmap(blob)
      try {
        if (!this.#closed) {
          const w = bmp.width || frame.header.widthPx
          const h = bmp.height || frame.header.heightPx
          this.#paint(bmp, w, h)
          this.#consecutiveErrors = 0
        }
      } finally {
        bmp.close()
      }
    } catch {
      // Malformed/interrupted JPEG frame: ignore and let the next frame recover.
    } finally {
      this.#jpegBusy = false
      const next = this.#pendingJpeg
      this.#pendingJpeg = null
      if (next && !this.#closed) {
        this.#handleJpegFrame(next)
      }
    }
  }

  #paint(source: CanvasImageSource, widthPx: number, heightPx: number): void {
    if (widthPx > 0 && heightPx > 0) {
      if (this.#canvas.width !== widthPx || this.#canvas.height !== heightPx) {
        this.#canvas.width = widthPx
        this.#canvas.height = heightPx
        this.#onDimensions?.(widthPx, heightPx)
      }
    }
    if (this.#ctx && this.#canvas.width > 0 && this.#canvas.height > 0) {
      this.#ctx.drawImage(source, 0, 0, this.#canvas.width, this.#canvas.height)
    }
  }

  #handleDecoderError(err: unknown): void {
    if (this.#closed) return
    this.#consecutiveErrors += 1
    this.#awaitingKey = true

    const dec = this.#decoder
    if (dec && dec.state !== 'closed') {
      try {
        dec.reset()
      } catch {
        this.#closeDecoder()
      }
    } else {
      this.#decoder = null
    }

    if (this.#consecutiveErrors >= MAX_CONSECUTIVE_DECODER_ERRORS) {
      this.#triggerFallback(err instanceof Error ? err.message : String(err))
      return
    }

    if (this.#currentConfig && this.#decoder && this.#decoder.state === 'unconfigured') {
      try {
        this.#decoder.configure(this.#currentConfig)
      } catch {
        this.#closeDecoder()
      }
    }
    this.#onRequestIdr()
  }

  #triggerFallback(reason: string): void {
    if (this.#fallbackTriggered || this.#closed) return
    this.#fallbackTriggered = true
    this.#closeDecoder()
    this.#onFallbackToJpeg(reason)
  }
}
