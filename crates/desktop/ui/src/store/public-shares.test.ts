import { beforeEach, expect, test } from 'vitest'
import type { Share, ShareTraffic } from '@/components/public-share/wire'
import {
  DANGER_WINDOW_MS,
  activeShares,
  firstVisitors,
  isEventsShare,
  isInDangerWindow,
  isMcpShare,
  isTemporaryShare,
  machineBreakdown,
  newlyLive,
  parseTermsError,
  pillModel,
  pillTimeLeft,
  servedBy,
  shareHostPath,
  shareSourceKind,
  soonestExpiryMs,
  sourceLabel,
  summarize,
  termsRefusal,
  termsToast,
  timeLeft,
  trayBadge,
  usePublicShares,
} from './public-shares'

const share = (id: string, state: Share['state'], over: Partial<Share> = {}): Share => ({
  id,
  engine: 'e1',
  edge: 'edge1',
  domain: 'tun.zip',
  host: `${id}.sky.tun.zip`,
  path: '/',
  url: `https://${id}.sky.tun.zip/`,
  source: { port: 5173 },
  access: 'public',
  interstitial: true,
  created_ms: 1,
  live_ms: state === 'pending' ? null : 1,
  expires_ms: null,
  created_by: 'settings',
  approved_by: { approval_id: '', surface: '' },
  state,
  stopped_ms: null,
  stopped_by: null,
  ...over,
})

const eventsShare = (id = 'rx', state: Share['state'] = 'live'): Share =>
  share(id, state, {
    host: 'events.sky.tun.zip',
    path: '/',
    url: 'https://events.sky.tun.zip/',
    source: 'receiver',
    interstitial: false,
    expires_ms: null,
  })

const traffic = (id: string, visitors: number): ShareTraffic => ({ type: 'ShareTraffic', id, visitors, requests: visitors, last_ms: null })

beforeEach(() => usePublicShares.getState().reset())

test('share_list seeds the store; share.changed replaces a record in place and a stop leaves the active set', () => {
  const st = usePublicShares.getState()
  st.replace([share('a', 'live'), share('b', 'pending', { created_ms: 2 })])
  expect(usePublicShares.getState().loaded).toBe(true)
  expect(activeShares(usePublicShares.getState().shares).map((s) => s.id)).toEqual(['b', 'a'])
  st.changed(share('a', 'stopped', { stopped_by: 'user', stopped_ms: 5 }))
  st.changed(share('c', 'live'))
  expect(activeShares(usePublicShares.getState().shares).map((s) => s.id).sort()).toEqual(['b', 'c'])
  expect(Object.keys(usePublicShares.getState().shares)).toHaveLength(3)
})

test('permanent webhook events share is discriminated by source="receiver" and excluded everywhere', () => {
  const rx = eventsShare('rx')
  const tmp = share('demo', 'live', { expires_ms: 41 * 60_000 })
  expect(isEventsShare(rx)).toBe(true)
  expect(isEventsShare(tmp)).toBe(false)

  const onlyEvents = { rx }
  expect(activeShares(onlyEvents)).toEqual([])
  expect(summarize(onlyEvents, { rx: traffic('rx', 12) })).toEqual({ live: 0, pending: 0, visitors: null })
  expect(pillModel(onlyEvents, null, 0)).toBeNull()
  expect(servedBy(onlyEvents)).toEqual({})
  expect(machineBreakdown(onlyEvents, { self: 'e1', hub: null, names: { e1: 'Mac' } })).toBeNull()
  expect(newlyLive({}, onlyEvents)).toEqual([])

  const mixed = { rx, demo: tmp }
  expect(activeShares(mixed).map((s) => s.id)).toEqual(['demo'])
  expect(summarize(mixed, { rx: traffic('rx', 12), demo: traffic('demo', 3) })).toEqual({ live: 1, pending: 0, visitors: 3 })
  const pm = pillModel(mixed, null, 0)
  expect(pm?.mode).toBe('active')
  expect(pm?.count).toBe(1)
  expect(pm?.label).toBe('Public · demo.sky.tun.zip · 41m')
})

test('pill countdown formatting: 7h, 41m, m:ss under 10 min, 0:00 at expiry, null without expiry', () => {
  const m = 60_000
  const h = 3_600_000
  expect(pillTimeLeft(null, 0)).toBeNull()
  expect(pillTimeLeft(7 * h + 15 * m, 0)).toBe('7h')
  expect(pillTimeLeft(41 * m + 30_000, 0)).toBe('41m')
  expect(pillTimeLeft(10 * m, 0)).toBe('10m')
  expect(pillTimeLeft(9 * m + 59_000, 0)).toBe('9:59')
  expect(pillTimeLeft(4 * m + 12_000, 0)).toBe('4:12')
  expect(pillTimeLeft(9_000, 0)).toBe('0:09')
  expect(pillTimeLeft(0, 0)).toBe('0:00')
  expect(pillTimeLeft(5, 10)).toBe('0:00')
  expect(pillTimeLeft(2 * 24 * h, 0)).toBe('2d')
})

test('pillModel: single share, multiple shares, soonest expiry, last-5-min danger, edge pending, empty', () => {
  const now = 1_000_000
  const m = 60_000
  expect(pillModel({}, null, now)).toBeNull()

  const one = { a: share('demo', 'live', { host: 'demo.sky.tun.zip', expires_ms: now + 41 * m }) }
  expect(pillModel(one, null, now)).toMatchObject({
    mode: 'active',
    count: 1,
    label: 'Public · demo.sky.tun.zip · 41m',
    compactLabel: 'Public · 41m',
    danger: false,
  })

  const two = {
    a: share('demo', 'live', { host: 'demo.sky.tun.zip', expires_ms: now + 7 * 3_600_000 }),
    b: share('docs', 'live', { host: 'sky.tun.zip', path: '/docs', source: { dir: '/srv/docs' }, expires_ms: now + 4 * m + 12_000 }),
  }
  expect(soonestExpiryMs(Object.values(two))).toBe(now + 4 * m + 12_000)
  expect(isInDangerWindow(now + DANGER_WINDOW_MS, now)).toBe(true)
  expect(isInDangerWindow(now + DANGER_WINDOW_MS + 1, now)).toBe(false)
  expect(pillModel(two, null, now)).toMatchObject({
    mode: 'active',
    count: 2,
    label: 'Public · 2 shares · 4:12',
    compactLabel: 'Public · 4:12',
    danger: true,
  })

  const pendingOnly = { c: share('c', 'pending', { host: 'c.sky.tun.zip' }) }
  expect(pillModel(pendingOnly, null, now)).toMatchObject({
    mode: 'active',
    count: 1,
    label: 'Public · c.sky.tun.zip · pending',
    compactLabel: 'Public · pending',
    danger: false,
  })

  expect(pillModel({}, 'edge detached', now)).toMatchObject({
    mode: 'edge_pending',
    label: 'stopping… edge pending',
    compactLabel: 'edge pending',
    danger: false,
    edgePending: 'edge detached',
  })

  expect(shareHostPath({ host: 'sky.tun.zip', path: '/docs' })).toBe('sky.tun.zip/docs')
  expect(shareHostPath({ host: 'demo.sky.tun.zip', path: '/' })).toBe('demo.sky.tun.zip')
  expect(shareSourceKind({ port: 5173 })).toBe('port 5173')
  expect(shareSourceKind({ dir: '/srv/docs' })).toBe('dir')
  expect(shareSourceKind('receiver')).toBe('webhook receiver')
})

test('time left counts down to expired; no expiry is null', () => {
  const h = 3_600_000
  expect(timeLeft(null, 0)).toBeNull()
  expect(timeLeft(8 * h, 0)).toBe('8h')
  expect(timeLeft(7 * h + 12 * 60_000 + 5, 0)).toBe('7h 12m')
  expect(timeLeft(3 * 60_000 + 1, 0)).toBe('3m')
  expect(timeLeft(30_000, 0)).toBe('<1m')
  expect(timeLeft(7 * 24 * h, 0)).toBe('7d')
  expect(timeLeft(5, 10)).toBe('expired')
})

test('the engine’s terms refusal parses into edge, url and revision', () => {
  const msg =
    'share_publish: accept the terms of abc123 first (https://tun.zip/terms, revision 2026-11): Settings › Sharing or the first-run card'
  expect(parseTermsError(msg)).toEqual({ edge: 'abc123', url: 'https://tun.zip/terms', rev: '2026-11' })
  expect(parseTermsError('share_publish: no such port')).toBeNull()
})

test('TERMS-FIRST: a terms refusal is the engine’s text or a raw edge terms_required; other errors are not', () => {
  expect(termsRefusal('accept the terms of tun.zip first (https://tun.zip/terms, revision 2): x')).toEqual({ ask: { edge: 'tun.zip', url: 'https://tun.zip/terms', rev: '2' } })
  expect(termsRefusal('edge answered 403: terms_required')).toEqual({ ask: null })
  expect(termsRefusal('edge answered 409: name_taken')).toBeNull()
  expect(termsToast(null)).toBe('Accept the terms of the sharing edge first: Settings › Sharing › Domains › Terms')
})

test('notifications: newly live (not offline → live) and first visitor', () => {
  const before = { a: share('a', 'pending'), b: share('b', 'offline') }
  const after = { a: share('a', 'live'), b: share('b', 'live'), c: share('c', 'live') }
  expect(newlyLive(before, after).sort()).toEqual(['a', 'c'])
  expect(firstVisitors({ a: traffic('a', 0) }, { a: traffic('a', 1), b: traffic('b', 2) }).sort()).toEqual(['a', 'b'])
  expect(firstVisitors({ a: traffic('a', 1) }, { a: traffic('a', 4) })).toEqual([])
})

test('tray badge: LIVE leads while sharing, attention count follows; tooltip says it too', () => {
  expect(trayBadge(0, 0)).toEqual({ title: null, tooltip: 'theuth · nothing needs you' })
  expect(trayBadge(2, 0)).toEqual({ title: '●2', tooltip: 'theuth · 2 need you' })
  expect(trayBadge(1, 2)).toEqual({ title: '◉ LIVE 2 ●1', tooltip: 'theuth · sharing publicly (2) · 1 needs you' })
})

test('237: source="mcp" is labelled "MCP server", kind "MCP", and counts as a temporary share in pill and tray', () => {
  const now = 1_000_000
  const mcp = share('mcp1', 'live', {
    host: 'mcp.sky.tun.zip',
    path: '/mcp',
    url: 'https://mcp.sky.tun.zip/mcp',
    source: 'mcp',
    interstitial: false,
    expires_ms: now + 8 * 3_600_000,
  })
  expect(sourceLabel('mcp')).toBe('MCP server')
  expect(shareSourceKind('mcp')).toBe('MCP')
  expect(isMcpShare(mcp)).toBe(true)
  expect(isEventsShare(mcp)).toBe(false)
  expect(isTemporaryShare(mcp)).toBe(true)

  const map = { mcp1: mcp }
  expect(activeShares(map).map((s) => s.id)).toEqual(['mcp1'])
  expect(summarize(map, {})).toEqual({ live: 1, pending: 0, visitors: null })
  expect(pillModel(map, null, now)).toMatchObject({
    mode: 'active',
    count: 1,
    label: 'Public · mcp.sky.tun.zip/mcp · 8h',
    compactLabel: 'Public · 8h',
  })
  expect(newlyLive({}, map)).toEqual(['mcp1'])
  expect(trayBadge(0, summarize(map, {}).live)).toEqual({
    title: '◉ LIVE 1',
    tooltip: 'theuth · sharing publicly (1) · nothing needs you',
  })
})
