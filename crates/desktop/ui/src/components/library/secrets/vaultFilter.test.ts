import { describe, expect, test } from 'vitest'
import type { ConnInfo, ExtEntry, SecretInfo, SendRecord } from '@/rpc/bindings/method.secrets.output'
import { CONN_DEFAULTS } from './types'
import {
  DAY_MS,
  filterConnections,
  filterExternalEntries,
  filterLocalSecrets,
  filterSends,
  groupLocalSecrets,
  hasExpiryData,
  isRecentlyChanged,
  namespaceOf,
  secretHealth,
  sendDisplayTitle,
  validateSecretName,
} from './vaultFilter'

const NOW = Date.parse('2026-12-03T12:00:00Z')

function mkSecret(overrides: Partial<SecretInfo> & { name: string }): SecretInfo {
  const updated = overrides.updated ?? '2026-12-01T12:00:00Z'
  return {
    current: 1,
    expires: null,
    note: '',
    source: 'local',
    updated,
    versions: [{ v: 1, created: updated, source: 'user' }],
    ...overrides,
  }
}

function mkConn(conn: string, backend: 'bw' | 'aws'): ConnInfo {
  return {
    conn,
    backend,
    login: backend === 'bw' ? 'api_key' : null,
    status: { state: 'ready' },
    summary: backend === 'bw' ? 'me@example.org · vw.example' : 'prod · us-east-1',
    ask: { read: true, write: true, delete: true, send: backend === 'bw' ? true : null },
    settings: CONN_DEFAULTS,
  }
}

describe('namespace grouping (incl. Other fold)', () => {
  test('groups multi-item prefixes into <prefix>.* and folds 1-item prefixes & unprefixed secrets into Other', () => {
    const secrets = [
      mkSecret({ name: 'porkbun.tunzip.api_key' }),
      mkSecret({ name: 'porkbun.tunzip.secret_key' }),
      mkSecret({ name: 'ftp.host' }),
      mkSecret({ name: 'ftp.pass' }),
      mkSecret({ name: 'ftp.user' }),
      mkSecret({ name: 'stripe.webhook.staging' }), // single item with dot -> folds into Other
      mkSecret({ name: 'anthropic' }), // no dot -> Other
      mkSecret({ name: '.env_local' }), // leading dot -> no namespace -> Other
    ]

    const groups = groupLocalSecrets(secrets)
    expect(groups.map((g) => g.label)).toEqual(['ftp.*', 'porkbun.*', 'Other'])
    expect(groups[0]!.secrets.map((s) => s.name)).toEqual(['ftp.host', 'ftp.pass', 'ftp.user'])
    expect(groups[1]!.secrets.map((s) => s.name)).toEqual(['porkbun.tunzip.api_key', 'porkbun.tunzip.secret_key'])
    expect(groups[2]!.isOther).toBe(true)
    expect(groups[2]!.secrets.map((s) => s.name)).toEqual(['.env_local', 'anthropic', 'stripe.webhook.staging'])
  })

  test('omits Other group when every namespace has >= 2 items', () => {
    const groups = groupLocalSecrets([
      mkSecret({ name: 'github.ci.token' }),
      mkSecret({ name: 'github.packages.pat' }),
    ])
    expect(groups.map((g) => g.label)).toEqual(['github.*'])
  })

  test('namespaceOf returns prefix before first dot or null', () => {
    expect(namespaceOf('github.ci.token')).toBe('github')
    expect(namespaceOf('openai')).toBeNull()
    expect(namespaceOf('.hidden')).toBeNull()
  })
})

describe('add-secret name validation', () => {
  test('accepts valid [A-Za-z0-9_.-] names up to 64 chars and flags existing names', () => {
    expect(validateSecretName('porkbun.dns-api_key')).toEqual({ ok: true, name: 'porkbun.dns-api_key', exists: false })
    expect(validateSecretName('  github.token  ', ['github.token'])).toEqual({ ok: true, name: 'github.token', exists: true })
    expect(validateSecretName('a'.repeat(64)).ok).toBe(true)
  })

  test('rejects empty, slash, over-64, and disallowed characters', () => {
    expect(validateSecretName('   ').ok).toBe(false)
    const slash = validateSecretName('app/db/pass')
    expect(slash.ok).toBe(false)
    if (!slash.ok) expect(slash.error).toContain('/')
    expect(validateSecretName('a'.repeat(65)).ok).toBe(false)
    expect(validateSecretName('my secret').ok).toBe(false)
    expect(validateSecretName('key$1').ok).toBe(false)
  })
})

describe('health, expiry, and recently changed helpers', () => {
  test('derives health strictly from expires data without inventing status', () => {
    expect(secretHealth({ expires: null }, NOW)).toBeNull()
    expect(secretHealth({ expires: new Date(NOW + 20 * DAY_MS).toISOString() }, NOW)).toBeNull()
    expect(secretHealth({ expires: new Date(NOW + 3 * DAY_MS).toISOString() }, NOW)).toBe('expiring')
    expect(secretHealth({ expires: new Date(NOW - 1000).toISOString() }, NOW)).toBe('expired')
  })

  test('hasExpiryData is false when no secret has expiry', () => {
    expect(hasExpiryData([mkSecret({ name: 'a' }), mkSecret({ name: 'b' })])).toBe(false)
    expect(hasExpiryData([mkSecret({ name: 'a' }), mkSecret({ name: 'b', expires: '2026-12-06T00:00:00Z' })])).toBe(true)
  })

  test('isRecentlyChanged checks 7-day window', () => {
    expect(isRecentlyChanged(new Date(NOW - 2 * DAY_MS).toISOString(), NOW)).toBe(true)
    expect(isRecentlyChanged(new Date(NOW - 10 * DAY_MS).toISOString(), NOW)).toBe(false)
  })
})

describe('search and filter chip logic', () => {
  const local = [
    mkSecret({ name: 'porkbun.api_key', note: 'DNS automation', updated: new Date(NOW - 2 * DAY_MS).toISOString() }),
    mkSecret({
      name: 'github.ci.token',
      note: 'Release PAT',
      updated: new Date(NOW - 20 * DAY_MS).toISOString(),
      expires: new Date(NOW + 4 * DAY_MS).toISOString(),
    }),
    mkSecret({
      name: 'stripe.webhook',
      note: 'Temporary staging key',
      updated: new Date(NOW - 1 * DAY_MS).toISOString(),
      expires: new Date(NOW - 60_000).toISOString(),
    }),
    mkSecret({ name: 'openai', note: 'Embeddings', updated: new Date(NOW - 45 * DAY_MS).toISOString() }),
  ]

  test('filters local secrets by chip', () => {
    expect(filterLocalSecrets(local, { kind: 'all' }, '', NOW)).toHaveLength(4)
    expect(filterLocalSecrets(local, { kind: 'local' }, '', NOW)).toHaveLength(4)
    expect(filterLocalSecrets(local, { kind: 'conn', conn: 'vw' }, '', NOW)).toHaveLength(0)
    expect(filterLocalSecrets(local, { kind: 'expiring' }, '', NOW).map((s) => s.name)).toEqual([
      'github.ci.token',
      'stripe.webhook',
    ])
    expect(filterLocalSecrets(local, { kind: 'recent' }, '', NOW).map((s) => s.name)).toEqual([
      'porkbun.api_key',
      'stripe.webhook',
    ])
  })

  test('searches local secrets by name, note, and namespace', () => {
    expect(filterLocalSecrets(local, { kind: 'all' }, 'dns', NOW).map((s) => s.name)).toEqual(['porkbun.api_key'])
    expect(filterLocalSecrets(local, { kind: 'all' }, 'github.*', NOW).map((s) => s.name)).toEqual(['github.ci.token'])
    expect(filterLocalSecrets(local, { kind: 'all' }, 'staging', NOW).map((s) => s.name)).toEqual(['stripe.webhook'])
  })

  test('filters connections and external entries', () => {
    const conns = [mkConn('vw', 'bw'), mkConn('prod', 'aws')]
    expect(filterConnections(conns, { kind: 'all' }).map((c) => c.conn)).toEqual(['vw', 'prod'])
    expect(filterConnections(conns, { kind: 'conn', conn: 'prod' }).map((c) => c.conn)).toEqual(['prod'])
    expect(filterConnections(conns, { kind: 'local' })).toEqual([])

    const entries: ExtEntry[] = [
      { ref: 'bw/vw/1', name: 'GitHub — Personal', kind: 'login', keys: ['username', 'password', 'totp'], location: 'Dev', recoverable_until: null, versions: [] },
      { ref: 'bw/vw/2', name: 'Fastmail', kind: 'login', keys: ['password'], location: 'Personal', recoverable_until: null, versions: [] },
    ]
    expect(filterExternalEntries(entries, 'github').map((e) => e.ref)).toEqual(['bw/vw/1'])
    expect(filterExternalEntries(entries, 'totp').map((e) => e.ref)).toEqual(['bw/vw/1'])
  })

  test('filters Sends and formats file vs text-as-file titles', () => {
    const sends: SendRecord[] = [
      {
        id: 's1', conn: 'vw', name: 'Shared from theuth', kind: 'file', file_name: '.env', file_bytes: null,
        source_ref: 'db_password', status: 'active', access_count: 0, max_access: 1, created_ms: 0,
        expiration_ms: NOW + 3_600_000, deletion_ms: NOW + 3_600_000, has_password: false, link_secret: null,
      },
      {
        id: 's2', conn: 'personal', name: 'dump', kind: 'file', file_name: 'dump.sql', file_bytes: 2048,
        source_ref: 'artifact:a1', status: 'active', access_count: 1, max_access: 3, created_ms: 0,
        expiration_ms: NOW + 7_200_000, deletion_ms: NOW + 7_200_000, has_password: true, link_secret: 'send-personal-1',
      },
    ]
    expect(filterSends(sends, { kind: 'conn', conn: 'vw' }, '').map((s) => s.id)).toEqual(['s1'])
    expect(filterSends(sends, { kind: 'all' }, 'dump').map((s) => s.id)).toEqual(['s2'])
    expect(filterSends(sends, { kind: 'local' }, '')).toEqual([])
    expect(sendDisplayTitle(sends[0]!)).toEqual({ title: '.env', size: null })
    expect(sendDisplayTitle(sends[1]!)).toEqual({ title: 'dump.sql', size: '2.0 KB' })
  })
})
