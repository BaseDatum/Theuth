import { parseText, type CaptionsFileFormat, type ParseError } from 'media-captions'

/** Normalized caption cue returned by our media-captions glue. */
export interface ParsedCaptionCue {
  id: string
  startTime: number
  endTime: number
  text: string
  startMs: number
  endMs: number
}

export interface ParsedCaptionsTrackResult {
  format: CaptionsFileFormat
  cues: ParsedCaptionCue[]
  errors: ParseError[]
}

/** Detect VTT or SRT format from path extension and/or raw text content. */
export function detectCaptionsFormat(text: string, path?: string): CaptionsFileFormat {
  if (path) {
    const clean = path.split('?')[0]?.toLowerCase() ?? ''
    if (clean.endsWith('.srt')) return 'srt'
    if (clean.endsWith('.vtt')) return 'vtt'
    if (clean.endsWith('.ass')) return 'ass'
    if (clean.endsWith('.ssa')) return 'ssa'
  }
  const trimmed = text.replace(/^\uFEFF/, '').trimStart()
  if (/^WEBVTT(?:\s|$)/i.test(trimmed)) return 'vtt'
  // SRT uses comma decimals for milliseconds: 00:00:01,000 --> 00:00:04,500
  if (/\d{1,2}:\d{2}:\d{2},\d{3}\s*-->\s*\d{1,2}:\d{2}:\d{2},\d{3}/.test(trimmed)) return 'srt'
  return 'vtt'
}

/** Strip basic inline VTT/SRT markup tags (`<i>`, `<b>`, `<c.foo>`, `<00:01.000>`) to clean display text. */
export function cleanCueText(raw: string): string {
  return raw
    .replace(/\r\n/g, '\n')
    .replace(/<\/?(?:i|b|u|v|c|lang|ruby|rt|font)(?:\.[^>\s]*|\s[^>]*)?>/gi, '')
    .replace(/<\d{1,2}:\d{2}(?::\d{2})?\.\d{3}>/g, '')
    .trim()
}

/**
 * Parse raw WebVTT or SubRip (.srt) text using `media-captions` (github.com/vidstack/captions).
 * Pure async function with zero DOM dependency so it runs identically in browser and vitest.
 */
export async function parseCaptionsContent(
  rawText: string,
  options?: { path?: string; format?: CaptionsFileFormat; strict?: boolean },
): Promise<ParsedCaptionsTrackResult> {
  const normalized = rawText.replace(/^\uFEFF/, '')
  const format = options?.format ?? detectCaptionsFormat(normalized, options?.path)
  const parsed = await parseText(normalized, {
    type: format,
    strict: options?.strict ?? false,
    errors: true,
  })

  const cues: ParsedCaptionCue[] = parsed.cues
    .filter((cue) => Number.isFinite(cue.startTime) && Number.isFinite(cue.endTime) && cue.endTime >= cue.startTime)
    .map((cue, index) => ({
      id: cue.id || `cue-${index + 1}`,
      startTime: cue.startTime,
      endTime: cue.endTime,
      startMs: Math.round(cue.startTime * 1000),
      endMs: Math.round(cue.endTime * 1000),
      text: cleanCueText(cue.text),
    }))
    .filter((cue) => cue.text.length > 0)
    .sort((a, b) => a.startTime - b.startTime || a.endTime - b.endTime)

  return {
    format,
    cues,
    errors: parsed.errors,
  }
}

/** Return all cues active at `timeSeconds` (`startTime <= t < endTime`, inclusive of exact end only when zero-duration). */
export function findActiveCues(cues: readonly ParsedCaptionCue[], timeSeconds: number): ParsedCaptionCue[] {
  if (!Number.isFinite(timeSeconds) || cues.length === 0) return []
  const active: ParsedCaptionCue[] = []
  for (const cue of cues) {
    if (cue.startTime > timeSeconds) break
    if (timeSeconds >= cue.startTime && (timeSeconds < cue.endTime || (cue.endTime === cue.startTime && timeSeconds === cue.startTime))) {
      active.push(cue)
    }
  }
  return active
}
