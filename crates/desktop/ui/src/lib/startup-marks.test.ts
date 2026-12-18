import { afterEach, describe, expect, it, vi } from 'vitest'
import { markStartup, resetStartupMarks, setStartupSink, startupLine, startupMarks } from './startup-marks'

afterEach(() => resetStartupMarks())

describe('startup marks', () => {
  it('takes each mark once and keeps the first', () => {
    const first = markStartup('first-frame')
    expect(first?.ms).toBeGreaterThanOrEqual(0)
    expect(markStartup('first-frame')).toBeUndefined()
    expect(startupMarks().size).toBe(1)
    expect(performance.getEntriesByName('theuth:first-frame').length).toBeGreaterThan(0)
  })

  it('names the detail in the line', () => {
    markStartup('first-frame')
    markStartup('last-session-visible', 'stale')
    expect(startupLine()).toMatch(/^first-frame=\d+ last-session-visible=\d+\/stale$/)
  })

  it('reports to the engine once a sink exists, and again only for new marks', () => {
    const sink = vi.fn()
    markStartup('first-frame')
    setStartupSink(sink)
    expect(sink).toHaveBeenCalledTimes(1)
    expect(sink.mock.calls[0]?.[0]).toMatch(/^startup first-frame=\d+$/)
    setStartupSink(sink)
    expect(sink).toHaveBeenCalledTimes(1)
    markStartup('live')
    expect(sink).toHaveBeenCalledTimes(2)
  })

  it('a throwing sink never loses the marks', () => {
    setStartupSink(() => {
      throw new Error('no client_log')
    })
    markStartup('interactive')
    expect(startupMarks().has('interactive')).toBe(true)
  })
})
