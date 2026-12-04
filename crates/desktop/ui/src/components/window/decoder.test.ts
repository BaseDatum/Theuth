// 240 §6.1: Binary header decode + WebCodecs `probeCodecs()` + `WindowVideoDecoder` unit tests
// (avc1/hvc1 probing, secure-context / missing VideoDecoder fallback to JPEG, gopId drop recovery,
// decodeQueueSize > 4 reset + IDR request, guaranteed `frame.close()` on every frame, 3-error JPEG fallback,
// and JPEG `createImageBitmap` + `bmp.close()`).

import { afterEach, describe, expect, test, vi } from 'vitest'
import { type CanvasSurface, WindowVideoDecoder, probeCodecs } from './decoder'
import {
  FRAME_HEADER_BYTES,
  FrameFlags,
  FrameType,
  MAX_FRAME_PAYLOAD_BYTES,
  decodeVideoConfigPayload,
  decodeWindowFrame,
  encodeClientControlFrame,
  encodeVideoConfigPayload,
  encodeWindowFrame,
} from './wire'

class FakeEncodedVideoChunk {
  readonly type: 'key' | 'delta'
  readonly timestamp: number
  readonly data: Uint8Array
  constructor(init: { type: 'key' | 'delta'; timestamp: number; data: BufferSource }) {
    this.type = init.type
    this.timestamp = init.timestamp
    this.data =
      init.data instanceof Uint8Array
        ? new Uint8Array(init.data)
        : new Uint8Array(init.data as ArrayBuffer)
  }
}

interface FakeVideoFrame {
  displayWidth: number
  displayHeight: number
  codedWidth: number
  codedHeight: number
  closed: boolean
  close: () => void
}

class FakeVideoDecoder {
  static instances: FakeVideoDecoder[] = []
  static supportedCodecs = new Set<string>(['avc1.640028', 'hvc1.1.6.L123.B0'])
  static throwOnDecode: Error | null = null
  static throwOnConfig: Error | null = null

  static async isConfigSupported(config: VideoDecoderConfig) {
    return { supported: FakeVideoDecoder.supportedCodecs.has(config.codec), config }
  }

  state: 'unconfigured' | 'configured' | 'closed' = 'unconfigured'
  decodeQueueSize = 0
  configs: VideoDecoderConfig[] = []
  decoded: FakeEncodedVideoChunk[] = []
  resetCount = 0
  closeCount = 0
  readonly #output: (frame: FakeVideoFrame) => void
  readonly #error: (err: DOMException) => void

  constructor(init: { output: (frame: FakeVideoFrame) => void; error: (err: DOMException) => void }) {
    this.#output = init.output
    this.#error = init.error
    FakeVideoDecoder.instances.push(this)
  }

  configure(config: VideoDecoderConfig) {
    if (FakeVideoDecoder.throwOnConfig) throw FakeVideoDecoder.throwOnConfig
    this.configs.push(config)
    this.state = 'configured'
  }

  decode(chunk: FakeEncodedVideoChunk) {
    if (FakeVideoDecoder.throwOnDecode) throw FakeVideoDecoder.throwOnDecode
    this.decoded.push(chunk)
  }

  reset() {
    this.resetCount += 1
    this.state = 'unconfigured'
    this.decodeQueueSize = 0
  }

  close() {
    this.closeCount += 1
    this.state = 'closed'
  }

  emitFrame(w = 1280, h = 800): FakeVideoFrame {
    const frame: FakeVideoFrame = {
      displayWidth: w,
      displayHeight: h,
      codedWidth: w,
      codedHeight: h,
      closed: false,
      close() {
        this.closed = true
      },
    }
    this.#output(frame)
    return frame
  }

  emitError(message: string) {
    this.#error(new DOMException(message, 'EncodingError'))
  }
}

function makeCanvas(opts?: { throwOnDraw?: boolean }) {
  const draws: Array<{ source: unknown; w: number; h: number }> = []
  const canvas: CanvasSurface = {
    width: 0,
    height: 0,
    getContext() {
      return {
        drawImage(source, _dx, _dy, dw, dh) {
          if (opts?.throwOnDraw) throw new Error('canvas draw failed')
          draws.push({ source, w: dw, h: dh })
        },
      }
    },
  }
  return { canvas, draws }
}

afterEach(() => {
  FakeVideoDecoder.instances = []
  FakeVideoDecoder.supportedCodecs = new Set(['avc1.640028', 'hvc1.1.6.L123.B0'])
  FakeVideoDecoder.throwOnDecode = null
  FakeVideoDecoder.throwOnConfig = null
  vi.unstubAllGlobals()
})

describe('binary frame header codec (wire.ts)', () => {
  test('round-trips 32-byte big-endian header with u64 ptsUs and payload', () => {
    const payload = new Uint8Array([0x00, 0x00, 0x00, 0x02, 0x65, 0x88])
    const ptsUs = 0x0000_0002_1234_5678 // > 2^32 to exercise hi+lo split
    const encoded = encodeWindowFrame(
      {
        frameType: FrameType.VideoKey,
        flags: FrameFlags.CODEC_HEVC | FrameFlags.HIDPI_2X | FrameFlags.CONTROL_HID,
        gopId: 12,
        seq: 999,
        ptsUs,
        widthPx: 2560,
        heightPx: 1440,
        logicalW: 1280,
        logicalH: 720,
      },
      payload,
    )
    expect(encoded.byteLength).toBe(FRAME_HEADER_BYTES + payload.byteLength)
    const decoded = decodeWindowFrame(encoded)
    expect(decoded.header).toEqual({
      version: 1,
      frameType: FrameType.VideoKey,
      flags: FrameFlags.CODEC_HEVC | FrameFlags.HIDPI_2X | FrameFlags.CONTROL_HID,
      gopId: 12,
      seq: 999,
      ptsUs,
      widthPx: 2560,
      heightPx: 1440,
      logicalW: 1280,
      logicalH: 720,
      payloadLen: payload.byteLength,
    })
    expect(Array.from(decoded.payload)).toEqual(Array.from(payload))
  })

  test('rejects short, wrong-version, unknown-type, truncated, trailing, and >8 MiB frames', () => {
    expect(() => decodeWindowFrame(new Uint8Array(16))).toThrow(/too short/)

    const badVer = encodeWindowFrame(
      { version: 2, frameType: FrameType.VideoKey, flags: 0, gopId: 0, seq: 0, ptsUs: 0, widthPx: 1, heightPx: 1, logicalW: 1, logicalH: 1 },
      new Uint8Array(0),
    )
    expect(() => decodeWindowFrame(badVer)).toThrow(/unsupported window frame version/)

    const badType = new Uint8Array(FRAME_HEADER_BYTES)
    badType[0] = 1
    badType[1] = 0xfe
    expect(() => decodeWindowFrame(badType)).toThrow(/unknown window frame type/)

    const truncated = new Uint8Array(FRAME_HEADER_BYTES + 2)
    truncated[0] = 1
    truncated[1] = FrameType.VideoDelta
    new DataView(truncated.buffer).setUint32(28, 10, false)
    expect(() => decodeWindowFrame(truncated)).toThrow(/truncated/)

    const oversized = new Uint8Array(FRAME_HEADER_BYTES)
    oversized[0] = 1
    oversized[1] = FrameType.JpegFrame
    new DataView(oversized.buffer).setUint32(28, MAX_FRAME_PAYLOAD_BYTES + 1, false)
    expect(() => decodeWindowFrame(oversized)).toThrow(/8 MiB/)
  })

  test('encodes ClientControl and VideoConfig payloads accurately', () => {
    const ctrl = encodeClientControlFrame({ op: 'resize', width: 1024, height: 768 }, 5)
    const parsedCtrl = decodeWindowFrame(ctrl)
    expect(parsedCtrl.header.frameType).toBe(FrameType.ClientControl)
    expect(parsedCtrl.header.seq).toBe(5)
    expect(JSON.parse(new TextDecoder().decode(parsedCtrl.payload))).toEqual({ op: 'resize', width: 1024, height: 768 })

    const extra = new Uint8Array([1, 0x64, 0, 0x28])
    const vc = encodeVideoConfigPayload('avc1.640028', extra)
    const decodedVc = decodeVideoConfigPayload(vc)
    expect(decodedVc.codec).toBe('avc1.640028')
    expect(Array.from(decodedVc.extradata)).toEqual([1, 0x64, 0, 0x28])
  })
})

describe('probeCodecs()', () => {
  test('returns [avc1, hvc1, jpeg] by default and [hvc1, avc1, jpeg] when preferHevc is set', async () => {
    vi.stubGlobal('isSecureContext', true)
    vi.stubGlobal('VideoDecoder', FakeVideoDecoder)

    expect(await probeCodecs()).toEqual(['avc1', 'hvc1', 'jpeg'])
    expect(await probeCodecs({ preferHevc: true })).toEqual(['hvc1', 'avc1', 'jpeg'])
  })

  test('falls back to Baseline AVC profile (openh264) when High/Main are unsupported', async () => {
    vi.stubGlobal('isSecureContext', true)
    vi.stubGlobal('VideoDecoder', FakeVideoDecoder)
    FakeVideoDecoder.supportedCodecs = new Set(['avc1.42E028'])

    expect(await probeCodecs()).toEqual(['avc1', 'jpeg'])
  })

  test('returns [jpeg] when insecure context or VideoDecoder is absent', async () => {
    vi.stubGlobal('isSecureContext', false)
    vi.stubGlobal('VideoDecoder', FakeVideoDecoder)
    expect(await probeCodecs()).toEqual(['jpeg'])

    vi.stubGlobal('isSecureContext', true)
    vi.stubGlobal('VideoDecoder', undefined)
    expect(await probeCodecs()).toEqual(['jpeg'])
  })
})

describe('WindowVideoDecoder', () => {
  function stubWebCodecs() {
    vi.stubGlobal('VideoDecoder', FakeVideoDecoder)
    vi.stubGlobal('EncodedVideoChunk', FakeEncodedVideoChunk)
  }

  test('configures WebCodecs with optimizeForLatency, guards gopId, and closes every VideoFrame', () => {
    stubWebCodecs()
    const { canvas, draws } = makeCanvas()
    const requestIdr = vi.fn()
    const fallback = vi.fn()
    const dec = new WindowVideoDecoder({ canvas, onRequestIdr: requestIdr, onFallbackToJpeg: fallback })

    const cfgPayload = encodeVideoConfigPayload('avc1.640028', new Uint8Array([0x01, 0x64]))
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoConfig, flags: 0, gopId: 1, seq: 1, ptsUs: 0, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          cfgPayload,
        ),
      ),
    )

    expect(FakeVideoDecoder.instances).toHaveLength(1)
    const fake = FakeVideoDecoder.instances[0]!
    expect(fake.configs[0]).toMatchObject({
      codec: 'avc1.640028',
      hardwareAcceleration: 'prefer-hardware',
      optimizeForLatency: true,
    })

    // Delta before first keyframe is silently dropped.
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoDelta, flags: 0, gopId: 1, seq: 2, ptsUs: 1000, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          new Uint8Array([1, 2]),
        ),
      ),
    )
    expect(fake.decoded).toHaveLength(0)

    // Keyframe for gopId 2 unlocks decoding.
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoKey, flags: 0, gopId: 2, seq: 3, ptsUs: 2000, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          new Uint8Array([3, 4]),
        ),
      ),
    )
    expect(fake.decoded).toHaveLength(1)
    expect(fake.decoded[0]!.type).toBe('key')

    // Stale delta from gopId 1 (< activeGopId 2) is silently dropped.
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoDelta, flags: 0, gopId: 1, seq: 4, ptsUs: 3000, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          new Uint8Array([5]),
        ),
      ),
    )
    expect(fake.decoded).toHaveLength(1)

    // Matching delta for gopId 2 is decoded.
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoDelta, flags: 0, gopId: 2, seq: 5, ptsUs: 4000, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          new Uint8Array([6]),
        ),
      ),
    )
    expect(fake.decoded).toHaveLength(2)
    expect(fake.decoded[1]!.type).toBe('delta')

    // Emitted VideoFrame is painted and immediately closed.
    const f1 = fake.emitFrame(1280, 800)
    expect(f1.closed).toBe(true)
    expect(draws).toHaveLength(1)
    expect(canvas.width).toBe(1280)
    expect(canvas.height).toBe(800)

    // Delta from a future GOP (3 > 2) without its keyframe triggers awaitingKey + IDR request.
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoDelta, flags: 0, gopId: 3, seq: 6, ptsUs: 5000, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          new Uint8Array([7]),
        ),
      ),
    )
    expect(dec.awaitingKey).toBe(true)
    expect(requestIdr).toHaveBeenCalledTimes(1)
    expect(fallback).not.toHaveBeenCalled()
    dec.destroy()
  })

  test('always calls frame.close() even if canvas drawImage throws', () => {
    stubWebCodecs()
    const { canvas } = makeCanvas({ throwOnDraw: true })
    const dec = new WindowVideoDecoder({ canvas, onRequestIdr: vi.fn(), onFallbackToJpeg: vi.fn() })
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoConfig, flags: 0, gopId: 1, seq: 1, ptsUs: 0, widthPx: 640, heightPx: 480, logicalW: 640, logicalH: 480 },
          encodeVideoConfigPayload('avc1.640028', new Uint8Array([1])),
        ),
      ),
    )
    const fake = FakeVideoDecoder.instances[0]!
    let lastFrame: FakeVideoFrame | null = null
    const origEmit = fake.emitFrame.bind(fake)
    // Capture the created frame even when drawImage throws inside output()
    const origClose = FakeVideoDecoder.prototype.emitFrame
    FakeVideoDecoder.prototype.emitFrame = function (this: FakeVideoDecoder, w = 1280, h = 800) {
      const vf: FakeVideoFrame = {
        displayWidth: w,
        displayHeight: h,
        codedWidth: w,
        codedHeight: h,
        closed: false,
        close() {
          this.closed = true
        },
      }
      lastFrame = vf
      return origClose.call(this, w, h)
    }
    try {
      expect(() => origEmit(640, 480)).toThrow('canvas draw failed')
    } finally {
      FakeVideoDecoder.prototype.emitFrame = origClose
    }
    // Verify via a direct test with an explicit frame object tracked outside output()
    const directFrames: FakeVideoFrame[] = []
    vi.stubGlobal(
      'VideoDecoder',
      class {
        state = 'unconfigured' as const
        decodeQueueSize = 0
        #out: (f: FakeVideoFrame) => void
        constructor(init: { output: (f: FakeVideoFrame) => void }) {
          this.#out = init.output
        }
        configure() {
          const vf: FakeVideoFrame = {
            displayWidth: 320,
            displayHeight: 240,
            codedWidth: 320,
            codedHeight: 240,
            closed: false,
            close() {
              this.closed = true
            },
          }
          directFrames.push(vf)
          expect(() => this.#out(vf)).toThrow('canvas draw failed')
        }
        reset() {}
        close() {}
      },
    )
    const dec2 = new WindowVideoDecoder({ canvas, onRequestIdr: vi.fn(), onFallbackToJpeg: vi.fn() })
    dec2.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoConfig, flags: 0, gopId: 1, seq: 1, ptsUs: 0, widthPx: 320, heightPx: 240, logicalW: 320, logicalH: 240 },
          encodeVideoConfigPayload('avc1.640028', new Uint8Array([1])),
        ),
      ),
    )
    expect(directFrames).toHaveLength(1)
    expect(directFrames[0]!.closed).toBe(true)
    expect(lastFrame).toBeNull()
    dec.destroy()
    dec2.destroy()
  })

  test('resets decoder and requests IDR when decodeQueueSize > 4, and falls back to JPEG after 3 consecutive errors', () => {
    stubWebCodecs()
    const { canvas } = makeCanvas()
    const requestIdr = vi.fn()
    const fallback = vi.fn()
    const dec = new WindowVideoDecoder({ canvas, onRequestIdr: requestIdr, onFallbackToJpeg: fallback })

    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoConfig, flags: 0, gopId: 1, seq: 1, ptsUs: 0, widthPx: 800, heightPx: 600, logicalW: 800, logicalH: 600 },
          encodeVideoConfigPayload('avc1.640028', new Uint8Array([1])),
        ),
      ),
    )
    const fake = FakeVideoDecoder.instances[0]!
    fake.decodeQueueSize = 5

    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoKey, flags: 0, gopId: 1, seq: 2, ptsUs: 100, widthPx: 800, heightPx: 600, logicalW: 800, logicalH: 600 },
          new Uint8Array([1]),
        ),
      ),
    )
    expect(fake.resetCount).toBe(1)
    expect(dec.awaitingKey).toBe(true)
    expect(requestIdr).toHaveBeenCalledTimes(1)
    expect(fallback).not.toHaveBeenCalled()

    // 3 consecutive decoder errors trigger automatic JPEG fallback.
    fake.emitError('err 1')
    expect(requestIdr).toHaveBeenCalledTimes(2)
    expect(fallback).not.toHaveBeenCalled()

    fake.emitError('err 2')
    expect(requestIdr).toHaveBeenCalledTimes(3)
    expect(fallback).not.toHaveBeenCalled()

    fake.emitError('err 3')
    expect(fallback).toHaveBeenCalledTimes(1)
    expect(fallback).toHaveBeenCalledWith('err 3')
    dec.destroy()
  })

  test('decodes JpegFrame via createImageBitmap and always closes bitmap', async () => {
    const closedFlags: boolean[] = []
    vi.stubGlobal(
      'createImageBitmap',
      vi.fn(async () => {
        const idx = closedFlags.length
        closedFlags.push(false)
        return {
          width: 640,
          height: 480,
          close() {
            closedFlags[idx] = true
          },
        }
      }),
    )
    const { canvas, draws } = makeCanvas()
    const dec = new WindowVideoDecoder({ canvas, onRequestIdr: vi.fn(), onFallbackToJpeg: vi.fn() })
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.JpegFrame, flags: 0, gopId: 0, seq: 1, ptsUs: 10, widthPx: 640, heightPx: 480, logicalW: 640, logicalH: 480 },
          new Uint8Array([0xff, 0xd8, 0xff, 0xd9]),
        ),
      ),
    )
    await vi.waitFor(() => expect(draws).toHaveLength(1))
    expect(canvas.width).toBe(640)
    expect(canvas.height).toBe(480)
    expect(closedFlags).toEqual([true])
    dec.destroy()
  })

  test('skips reset and configure when VideoConfig codec and extradata are unchanged, and reconfigures on change', () => {
    stubWebCodecs()
    const { canvas } = makeCanvas()
    const requestIdr = vi.fn()
    const fallback = vi.fn()
    const dec = new WindowVideoDecoder({ canvas, onRequestIdr: requestIdr, onFallbackToJpeg: fallback })

    const extra1 = new Uint8Array([0x01, 0x64, 0x00, 0x28])
    const sendConfig = (codec: string, extradata: Uint8Array, seq: number) =>
      dec.handleFrame(
        decodeWindowFrame(
          encodeWindowFrame(
            { frameType: FrameType.VideoConfig, flags: 0, gopId: 1, seq, ptsUs: 0, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
            encodeVideoConfigPayload(codec, extradata),
          ),
        ),
      )

    sendConfig('avc1.640028', extra1, 1)
    const fake = FakeVideoDecoder.instances[0]!
    expect(fake.configs).toHaveLength(1)
    expect(fake.resetCount).toBe(0)

    // Unlock decoding with keyframe for gopId 1.
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoKey, flags: 0, gopId: 1, seq: 2, ptsUs: 1000, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          new Uint8Array([0x65]),
        ),
      ),
    )
    expect(dec.awaitingKey).toBe(false)
    expect(dec.activeGopId).toBe(1)

    // Identical VideoConfig (same codec + equal extradata bytes in a new buffer) skips reset/configure.
    sendConfig('avc1.640028', new Uint8Array([0x01, 0x64, 0x00, 0x28]), 3)
    expect(fake.resetCount).toBe(0)
    expect(fake.configs).toHaveLength(1)
    expect(dec.awaitingKey).toBe(false)
    expect(dec.activeGopId).toBe(1)

    // Subsequent delta for gopId 1 continues decoding without interruption.
    dec.handleFrame(
      decodeWindowFrame(
        encodeWindowFrame(
          { frameType: FrameType.VideoDelta, flags: 0, gopId: 1, seq: 4, ptsUs: 2000, widthPx: 1280, heightPx: 800, logicalW: 640, logicalH: 400 },
          new Uint8Array([0x41]),
        ),
      ),
    )
    expect(fake.decoded).toHaveLength(2)

    // Changed extradata triggers reset + reconfigure and awaits keyframe.
    sendConfig('avc1.640028', new Uint8Array([0x01, 0x64, 0x00, 0x33]), 5)
    expect(fake.resetCount).toBe(1)
    expect(fake.configs).toHaveLength(2)
    expect(dec.awaitingKey).toBe(true)

    // Changed codec triggers reset + reconfigure.
    sendConfig('hvc1.1.6.L123.B0', new Uint8Array([0x01, 0x64, 0x00, 0x33]), 6)
    expect(fake.resetCount).toBe(2)
    expect(fake.configs).toHaveLength(3)
    expect(dec.awaitingKey).toBe(true)

    dec.destroy()
  })
})
