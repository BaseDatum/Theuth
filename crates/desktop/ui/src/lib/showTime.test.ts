import { afterEach, expect, test, vi } from 'vitest'
import { formatDelta, formatInZone, formatRelative, parseReceipt } from './showTime'

const EXAMPLE = `show_time v1 | t1=2026-12-05T18:09:01.000Z | t2=2026-12-05T18:09:01.000Z | t3=2026-12-05T18:09:01.000Z
t1: 2026-12-05T18:09:01Z → 2026-12-05T18:09:01.000Z (rfc3339)
t2: 1764958141 → 2026-12-05T18:09:01.000Z (epoch_s)
t3: 05/Dec/2026:18:09:01 +0000 → 2026-12-05T18:09:01.000Z (clf)`
const T = Date.parse('2026-12-05T18:09:01.000Z')

afterEach(() => vi.restoreAllMocks())

test('the three-input receipt parses to three rows with the instant from line 1, format from the human rows', () => {
  const r = parseReceipt(EXAMPLE)
  expect(r.ok).toBe(true)
  if (!r.ok) return
  expect(r.rows.map((x) => [x.label, x.instant, x.format, x.input])).toEqual([
    ['t1', T, 'rfc3339', '2026-12-05T18:09:01Z'],
    ['t2', T, 'epoch_s', '1764958141'],
    ['t3', T, 'clf', '05/Dec/2026:18:09:01 +0000'],
  ])
})

test('an ERR row carries the reason and the input; the others keep their instants', () => {
  const r = parseReceipt(`show_time v1 | deploy=2026-12-05T16:02:11.000Z | t2=ERR
deploy: Dec  5 16:02:11 → 2026-12-05T16:02:11.000Z (syslog; assumed year 2026, zone UTC)
t2: last tuesday-ish → error: could not parse as RFC 3339, epoch, syslog or CLF`)
  expect(r.ok).toBe(true)
  if (!r.ok) return
  expect(r.rows[0]).toMatchObject({ label: 'deploy', instant: Date.parse('2026-12-05T16:02:11.000Z'), format: 'syslog', assumed: 'year 2026, zone UTC' })
  expect(r.rows[0]!.error).toBeUndefined()
  expect(r.rows[1]).toMatchObject({ label: 't2', instant: null, input: 'last tuesday-ish', error: 'could not parse as RFC 3339, epoch, syslog or CLF' })
})

test('labels with spaces, unknown extra lines and a missing human row are tolerated', () => {
  const r = parseReceipt(`show_time v1 | my label=2026-12-05T18:09:01.000Z | t2=2026-12-05T18:09:02.500Z
note: something a later version added
my label: 1764958141 → 2026-12-05T18:09:01.000Z (epoch_s)`)
  expect(r.ok).toBe(true)
  if (!r.ok) return
  expect(r.rows).toHaveLength(2)
  expect(r.rows[0]).toMatchObject({ label: 'my label', format: 'epoch_s' })
  expect(r.rows[1]).toMatchObject({ label: 't2', instant: Date.parse('2026-12-05T18:09:02.500Z') })
  expect(r.rows[1]!.format).toBeUndefined()
})

test('text that is not a v1 receipt is not ok', () => {
  for (const text of ['', 'garbage', 'show_time: no desktop', 'show_time v2 | t1=2026-12-05T18:09:01.000Z', 'show_time v1']) expect(parseReceipt(text)).toEqual({ ok: false })
})

test('formatDelta picks a compact unit and keeps the sign', () => {
  expect(formatDelta(0)).toBe('+0 s')
  expect(formatDelta(250)).toBe('+250 ms')
  expect(formatDelta(3200)).toBe('+3.2 s')
  expect(formatDelta(3000)).toBe('+3 s')
  expect(formatDelta(90_000)).toBe('+1.5 min')
  expect(formatDelta(59_960)).toBe('+1 min')
  expect(formatDelta(3_600_000)).toBe('+1 h')
  expect(formatDelta(2 * 86_400_000)).toBe('+2 d')
  expect(formatDelta(-3200)).toBe('-3.2 s')
  expect(formatDelta(-90_000)).toBe('-1.5 min')
})

test('formatRelative reads ago / in / just now', () => {
  expect(formatRelative(T - 14 * 60_000, T)).toBe('14 min ago')
  expect(formatRelative(T + 5000, T)).toBe('in 5 s')
  expect(formatRelative(T - 2 * 3_600_000, T)).toBe('2 h ago')
  expect(formatRelative(T - 3 * 86_400_000, T)).toBe('3 d ago')
  expect(formatRelative(T - 500, T)).toBe('just now')
  expect(formatRelative(T - 59_600, T)).toBe('1 min ago')
})

test('formatRelative defaults to Date.now()', () => {
  vi.spyOn(Date, 'now').mockReturnValue(T + 14 * 60_000)
  expect(formatRelative(T)).toBe('14 min ago')
})

test('formatInZone formats in the named zone, whatever the machine zone is', () => {
  expect(formatInZone(T, 'UTC', T)).toBe('Sat 5 Dec, 18:09:01')
  expect(formatInZone(T, 'Europe/Paris', T)).toBe('Sat 5 Dec, 19:09:01')
  expect(formatInZone(T, 'America/Chicago', T)).toBe('Sat 5 Dec, 12:09:01')
})

test('formatInZone shows the year when it is not the current one, milliseconds only when nonzero, and 00 not 24 at midnight', () => {
  expect(formatInZone(T, 'UTC', Date.parse('2027-01-02T00:00:00Z'))).toBe('Sat 5 Dec 2026, 18:09:01')
  expect(formatInZone(T + 250, 'UTC', T)).toBe('Sat 5 Dec, 18:09:01.250')
  expect(formatInZone(T + 7, 'UTC', T)).toBe('Sat 5 Dec, 18:09:01.007')
  expect(formatInZone(Date.parse('2026-12-05T23:30:00Z'), 'Europe/Paris', T)).toBe('Sun 6 Dec, 00:30:00')
})

test('formatInZone defaults the current year to Date.now()', () => {
  vi.spyOn(Date, 'now').mockReturnValue(Date.parse('2030-06-01T00:00:00Z'))
  expect(formatInZone(T, 'UTC')).toBe('Sat 5 Dec 2026, 18:09:01')
})
