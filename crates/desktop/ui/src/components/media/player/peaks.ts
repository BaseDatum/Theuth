import type { MediaPeaksPayload } from './types'

export interface NormalizedWaveSurferPeaks {
  peaks: number[][]
  durationSec?: number
}

/**
 * Convert contract §1 peaks JSON (`{"peaks": [[min, max], ...], "per_second": N}`)
 * into WaveSurfer's `peaks` option (`Array<number[]>`).
 *
 * Also defensively handles flat `number[]` or multi-channel `number[][]` arrays.
 */
export function normalizePeaksForWaveSurfer(payload: MediaPeaksPayload | null | undefined): NormalizedWaveSurferPeaks | null {
  if (!payload || !Array.isArray(payload.peaks) || payload.peaks.length === 0) {
    return null
  }

  const perSecond = typeof payload.per_second === 'number' && payload.per_second > 0 ? payload.per_second : undefined
  const first = payload.peaks[0]

  // Contract format: [[min, max], [min, max], ...]
  if (
    Array.isArray(first) &&
    first.length === 2 &&
    payload.peaks.every((entry) => Array.isArray(entry) && entry.length === 2)
  ) {
    const pairs = payload.peaks as Array<[number, number]>
    // Convert each [min, max] pair to peak amplitude preserving polarity envelope (max abs magnitude, signed or interleaved).
    // WaveSurfer v8 accepts a channel array of floats in [-1, 1]; alternating min/max preserves asymmetric envelopes cleanly.
    const channel: number[] = new Array(pairs.length * 2)
    for (let i = 0; i < pairs.length; i++) {
      const pair = pairs[i]!
      const min = clampPeak(pair[0])
      const max = clampPeak(pair[1])
      channel[i * 2] = min
      channel[i * 2 + 1] = max
    }
    const durationSec =
      typeof payload.duration_ms === 'number' && payload.duration_ms > 0
        ? payload.duration_ms / 1000
        : perSecond
          ? pairs.length / perSecond
          : undefined
    return { peaks: [channel], durationSec }
  }

  // Flat single-channel array: [0.1, -0.2, ...]
  if (typeof first === 'number') {
    const channel = (payload.peaks as number[]).map(clampPeak)
    const durationSec =
      typeof payload.duration_ms === 'number' && payload.duration_ms > 0
        ? payload.duration_ms / 1000
        : perSecond
          ? channel.length / perSecond
          : undefined
    return { peaks: [channel], durationSec }
  }

  // Multi-channel array: [[...left], [...right]]
  if (Array.isArray(first)) {
    const channels = (payload.peaks as number[][]).map((ch) => ch.map(clampPeak))
    const len = channels[0]?.length ?? 0
    const durationSec =
      typeof payload.duration_ms === 'number' && payload.duration_ms > 0
        ? payload.duration_ms / 1000
        : perSecond && len > 0
          ? len / perSecond
          : undefined
    return { peaks: channels, durationSec }
  }

  return null
}

function clampPeak(v: unknown): number {
  if (typeof v !== 'number' || !Number.isFinite(v)) return 0
  return Math.max(-1, Math.min(1, v))
}
