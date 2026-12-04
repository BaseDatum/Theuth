/**
 * In-webview canvas thumbnail generator for video scrubbing (no server, no FFmpeg).
 * Uses a single detached hidden `<video>` element + `<canvas>` with quantized bucket
 * caching and request coalescing so scrubbing stays responsive.
 */
export class ScrubThumbnailGenerator {
  private readonly src: string
  private readonly maxWidth: number
  private readonly maxHeight: number
  private readonly maxEntries: number
  private readonly cache = new Map<number, string>()
  private video: HTMLVideoElement | null = null
  private canvas: HTMLCanvasElement | null = null
  private readyPromise: Promise<HTMLVideoElement | null> | null = null
  private pendingTime: number | null = null
  private pendingResolvers: Array<(url: string | null) => void> = []
  private busy = false
  private destroyed = false

  constructor(src: string, opts?: { maxWidth?: number; maxHeight?: number; maxEntries?: number }) {
    this.src = src
    this.maxWidth = opts?.maxWidth ?? 160
    this.maxHeight = opts?.maxHeight ?? 90
    this.maxEntries = opts?.maxEntries ?? 64
  }

  /** Quantize timestamp to a cache bucket based on clip duration. */
  private bucketFor(timeSec: number, durationSec: number): number {
    const step = durationSec > 600 ? 2 : durationSec > 120 ? 1 : 0.5
    return Math.max(0, Math.round(timeSec / step) * step)
  }

  /** Synchronous cache hit check (avoids flicker when re-hovering). */
  peek(timeSec: number, durationSec: number): string | null {
    const key = this.bucketFor(timeSec, durationSec)
    return this.cache.get(key) ?? null
  }

  /** Request a thumbnail data URL near `timeSec`; coalesces rapid hover moves. */
  request(timeSec: number, durationSec: number): Promise<string | null> {
    if (this.destroyed || typeof document === 'undefined' || !Number.isFinite(timeSec)) {
      return Promise.resolve(null)
    }
    const key = this.bucketFor(timeSec, durationSec)
    const cached = this.cache.get(key)
    if (cached) {
      // Refresh LRU ordering.
      this.cache.delete(key)
      this.cache.set(key, cached)
      return Promise.resolve(cached)
    }

    return new Promise<string | null>((resolve) => {
      // Drop superseded pending requests so we always decode the latest hover position.
      if (this.pendingResolvers.length > 0 && this.pendingTime !== key) {
        const stale = this.pendingResolvers.splice(0)
        for (const fn of stale) fn(null)
      }
      this.pendingTime = key
      this.pendingResolvers.push(resolve)
      if (!this.busy) {
        void this.pump()
      }
    })
  }

  private ensureVideo(): Promise<HTMLVideoElement | null> {
    if (this.destroyed) return Promise.resolve(null)
    if (this.readyPromise) return this.readyPromise

    this.readyPromise = new Promise<HTMLVideoElement | null>((resolve) => {
      const video = document.createElement('video')
      video.muted = true
      video.playsInline = true
      video.preload = 'auto'
      video.crossOrigin = 'anonymous'
      video.src = this.src
      this.video = video

      const onLoaded = () => {
        cleanup()
        resolve(this.destroyed ? null : video)
      }
      const onError = () => {
        cleanup()
        resolve(null)
      }
      const cleanup = () => {
        video.removeEventListener('loadeddata', onLoaded)
        video.removeEventListener('error', onError)
      }
      video.addEventListener('loadeddata', onLoaded)
      video.addEventListener('error', onError)
      video.load()
    })

    return this.readyPromise
  }

  private async pump(): Promise<void> {
    this.busy = true
    try {
      while (!this.destroyed && this.pendingTime !== null) {
        const target = this.pendingTime
        const resolvers = this.pendingResolvers.splice(0)
        this.pendingTime = null

        const cached = this.cache.get(target)
        if (cached) {
          for (const fn of resolvers) fn(cached)
          continue
        }

        const dataUrl = await this.renderFrame(target)
        if (dataUrl) {
          this.cache.set(target, dataUrl)
          if (this.cache.size > this.maxEntries) {
            const oldest = this.cache.keys().next().value
            if (oldest !== undefined) this.cache.delete(oldest)
          }
        }
        for (const fn of resolvers) fn(dataUrl)
      }
    } finally {
      this.busy = false
    }
  }

  private async renderFrame(timeSec: number): Promise<string | null> {
    const video = await this.ensureVideo()
    if (!video || this.destroyed) return null
    if (!video.videoWidth || !video.videoHeight) return null

    const clamped =
      Number.isFinite(video.duration) && video.duration > 0
        ? Math.max(0, Math.min(video.duration - 0.01, timeSec))
        : Math.max(0, timeSec)

    const seeked = await seekVideo(video, clamped, 1500)
    if (!seeked || this.destroyed) return null

    const scale = Math.min(this.maxWidth / video.videoWidth, this.maxHeight / video.videoHeight, 1)
    const width = Math.max(1, Math.round(video.videoWidth * scale))
    const height = Math.max(1, Math.round(video.videoHeight * scale))

    const canvas = (this.canvas ??= document.createElement('canvas'))
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width
      canvas.height = height
    }
    const ctx = canvas.getContext('2d')
    if (!ctx) return null
    try {
      ctx.drawImage(video, 0, 0, width, height)
      return canvas.toDataURL('image/jpeg', 0.72)
    } catch {
      // Tainted canvas if cross-origin without CORS headers.
      return null
    }
  }

  destroy(): void {
    this.destroyed = true
    const stale = this.pendingResolvers.splice(0)
    for (const fn of stale) fn(null)
    this.pendingTime = null
    if (this.video) {
      this.video.pause()
      this.video.removeAttribute('src')
      this.video.load()
      this.video = null
    }
    this.canvas = null
    this.cache.clear()
    this.readyPromise = null
  }
}

function seekVideo(video: HTMLVideoElement, timeSec: number, timeoutMs: number): Promise<boolean> {
  return new Promise<boolean>((resolve) => {
    if (Math.abs(video.currentTime - timeSec) < 0.02 && video.readyState >= 2) {
      resolve(true)
      return
    }
    let settled = false
    const finish = (ok: boolean) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      video.removeEventListener('seeked', onSeeked)
      video.removeEventListener('error', onError)
      resolve(ok)
    }
    const onSeeked = () => finish(true)
    const onError = () => finish(false)
    const timer = setTimeout(() => finish(false), timeoutMs)
    video.addEventListener('seeked', onSeeked, { once: true })
    video.addEventListener('error', onError, { once: true })
    try {
      video.currentTime = timeSec
    } catch {
      finish(false)
    }
  })
}

/**
 * Capture the current `<video>` frame to a full-resolution PNG Blob via `<canvas>`.
 * Used by `media_control` `snapshot{}` and paused-frame annotation.
 */
export async function captureVideoFramePng(video: HTMLVideoElement): Promise<{ blob: Blob; dataUrl: string; width: number; height: number }> {
  const width = video.videoWidth || video.clientWidth
  const height = video.videoHeight || video.clientHeight
  if (!width || !height) {
    throw new Error('video frame not ready for snapshot')
  }
  const canvas = document.createElement('canvas')
  canvas.width = width
  canvas.height = height
  const ctx = canvas.getContext('2d')
  if (!ctx) {
    throw new Error('2d canvas context unavailable')
  }
  ctx.drawImage(video, 0, 0, width, height)

  const blob = await new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((b) => {
      if (b) resolve(b)
      else reject(new Error('failed to encode video snapshot to PNG'))
    }, 'image/png')
  })

  return {
    blob,
    dataUrl: canvas.toDataURL('image/png'),
    width,
    height,
  }
}
