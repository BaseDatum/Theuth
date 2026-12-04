import { describe, expect, it } from 'vitest'
import { cleanCueText, detectCaptionsFormat, findActiveCues, parseCaptionsContent } from './captions'

const SAMPLE_VTT = `WEBVTT

1
00:00:01.000 --> 00:00:03.500
Hello <i>world</i>!

2
00:00:03.000 --> 00:00:06.000
Overlapping cue
second line
`

const SAMPLE_SRT = `\uFEFF1
00:00:00,500 --> 00:00:02,250
First SubRip line

2
00:00:04,000 --> 00:00:07,500
<b>Bold</b> speaker line
`

describe('captions parser glue (media-captions)', () => {
  it('detects VTT and SRT formats from paths and raw content', () => {
    expect(detectCaptionsFormat('', '/clips/demo.vtt')).toBe('vtt')
    expect(detectCaptionsFormat('', '/clips/demo.srt')).toBe('srt')
    expect(detectCaptionsFormat(SAMPLE_VTT)).toBe('vtt')
    expect(detectCaptionsFormat(SAMPLE_SRT)).toBe('srt')
  })

  it('parses WebVTT cues with cleaned markup and millisecond timestamps', async () => {
    const res = await parseCaptionsContent(SAMPLE_VTT, { path: 'demo.vtt' })
    expect(res.format).toBe('vtt')
    expect(res.cues).toHaveLength(2)
    expect(res.cues[0]).toMatchObject({
      startTime: 1,
      endTime: 3.5,
      startMs: 1000,
      endMs: 3500,
      text: 'Hello world!',
    })
    expect(res.cues[1]?.text).toBe('Overlapping cue\nsecond line')
  })

  it('parses SubRip (.srt) cues including UTF-8 BOM and comma timestamps', async () => {
    const res = await parseCaptionsContent(SAMPLE_SRT, { path: 'demo.srt' })
    expect(res.format).toBe('srt')
    expect(res.cues).toHaveLength(2)
    expect(res.cues[0]).toMatchObject({
      startMs: 500,
      endMs: 2250,
      text: 'First SubRip line',
    })
    expect(res.cues[1]).toMatchObject({
      startMs: 4000,
      endMs: 7500,
      text: 'Bold speaker line',
    })
  })

  it('finds active cues including overlaps and exact boundaries', async () => {
    const { cues } = await parseCaptionsContent(SAMPLE_VTT)
    expect(findActiveCues(cues, 0.5)).toHaveLength(0)
    expect(findActiveCues(cues, 1.0).map((c) => c.text)).toEqual(['Hello world!'])
    expect(findActiveCues(cues, 3.2).map((c) => c.text)).toEqual(['Hello world!', 'Overlapping cue\nsecond line'])
    expect(findActiveCues(cues, 3.5).map((c) => c.text)).toEqual(['Overlapping cue\nsecond line'])
    expect(findActiveCues(cues, 6.0)).toHaveLength(0)
  })

  it('strips inline VTT/SRT voice and timestamp tags cleanly', () => {
    expect(cleanCueText('<v Speaker>Hi <00:01.200><c.yellow>there</c></v>')).toBe('Hi there')
  })
})
