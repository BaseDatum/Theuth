import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider, notifyManager } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { Name } from '@/components/library/Tools'
import { useConnection } from '@/store/connection'
import type * as Rpc from '@/lib/rpc'
import type { ConnInfo, ExtEntry, ListPage, SecretInfo, SendRecord } from '@/rpc/bindings/method.secrets.output'
import { AddSecretModal } from './AddSecretModal'
import { ExternalSettingsPanel } from './ConnSettings'
import { REVEAL_MS } from './Reveal'
import { SendDialog } from './SendDialog'
import { CONN_DEFAULTS } from './types'
import { VaultDetailPane } from './VaultDetailPane'
import { VaultListPane } from './VaultListPane'
import { VaultView } from './VaultView'

vi.hoisted(() => vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined }))
const SECRET = 'hunter2-the-revealed-value'

const sampleEntry: ExtEntry = {
  ref: 'bw/personal/2f1c',
  name: 'GitHub',
  kind: 'login',
  keys: ['password', 'username'],
  location: 'Personal / Dev',
  recoverable_until: null,
  versions: [{ id: '2026-10-30T00:00:00Z', stages: [], changed: '2026-10-30T00:00:00Z' }],
}

const sampleLocal: SecretInfo = {
  name: 'github.ci.token',
  current: 2,
  note: 'Fine-grained PAT for releases',
  source: 'local',
  updated: '2026-12-01T10:00:00Z',
  expires: '2026-12-06T10:00:00Z',
  versions: [
    { v: 2, created: '2026-12-01T10:00:00Z', source: 'user' },
    { v: 1, created: '2026-11-10T10:00:00Z', source: 'cli' },
  ],
}

const sampleSend: SendRecord = {
  id: 'send-1',
  conn: 'personal',
  name: 'staging-handoff',
  kind: 'text',
  file_name: null,
  file_bytes: null,
  source_ref: 'github.ci.token',
  status: 'active',
  access_count: 1,
  max_access: 3,
  created_ms: Date.parse('2026-12-03T10:00:00Z'),
  expiration_ms: Date.parse('2026-12-04T10:00:00Z'),
  deletion_ms: Date.parse('2026-12-04T10:00:00Z'),
  has_password: true,
  link_secret: 'send-personal-abc123',
}

function info(allow_reveal = true): ConnInfo {
  return {
    conn: 'personal',
    backend: 'bw',
    login: 'api_key',
    status: { state: 'ready' },
    summary: 'me@example.org · vault.bitwarden.eu',
    ask: { read: true, write: true, delete: true, send: true },
    settings: { ...CONN_DEFAULTS, allow_reveal },
  }
}

const fake = {
  list_secrets: vi.fn(async () => ({ key_store: 'keychain', secrets: [sampleLocal] })),
  set_secret: vi.fn(async (name: string, _val: string, note: string | null) => ({ ...sampleLocal, name, note: note ?? '', current: 3 })),
  restore_secret: vi.fn(async (name: string) => ({ ...sampleLocal, name, current: 3 })),
  delete_secret: vi.fn(async () => null),
  list_external_secrets: vi.fn(
    async (): Promise<ListPage> => ({
      entries: [sampleEntry],
      next: null,
    }),
  ),
  reveal_external_secret: vi.fn(async () => SECRET),
  list_secret_connections: vi.fn(async (): Promise<ConnInfo[]> => [info()]),
  list_sends: vi.fn(async (): Promise<SendRecord[]> => [sampleSend]),
  revoke_send: vi.fn(async () => null),
  get_external_settings: vi.fn(async () => ({ copy_link_needs_press: true, timeout_secs: 20 })),
}
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => fake }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), success: vi.fn() }) }))
notifyManager.setScheduler(queueMicrotask)

let root: Root | undefined
let qc: QueryClient
beforeEach(() => {
  useConnection.setState({ discovery: { ...useConnection.getState().discovery, phase: 'legacy' } })
  vi.clearAllMocks()
})
afterEach(async () => {
  await act(async () => root?.unmount())
  root = undefined
  qc?.clear()
  document.body.innerHTML = ''
  vi.useRealTimers()
})
async function mount(element: ReactElement) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: Infinity }, mutations: { retry: false, gcTime: Infinity } } })
  const host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => root!.render(h(QueryClientProvider, { client: qc }, element)))
  return host
}
const button = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === text)
const click = (el: HTMLElement) => act(async () => el.click())

function detailProps(overrides: Partial<Parameters<typeof VaultDetailPane>[0]> = {}): Parameters<typeof VaultDetailPane>[0] {
  return {
    selection: null,
    secrets: [sampleLocal],
    connections: [info(true)],
    keyStore: 'keychain',
    canConns: true,
    canSend: true,
    canSendFile: false,
    expandedConns: new Set<string>(),
    onToggleConnExpand: () => undefined,
    onSelect: () => undefined,
    onBack: () => undefined,
    onOpenAddSecret: () => undefined,
    onOpenAddConnection: () => undefined,
    onStartSend: () => undefined,
    ...overrides,
  }
}

test('D25: Reveal is absent on every value row when the connection turns allow_reveal off', async () => {
  const sel = { kind: 'external' as const, conn: 'personal', ref: sampleEntry.ref, deleted: false, entry: sampleEntry }
  await mount(h(VaultDetailPane, detailProps({ selection: sel, connections: [info(false)] })))
  expect(document.body.textContent).toContain('bw/personal/2f1c')
  expect(document.querySelector('[aria-label^="Reveal"]')).toBeNull()

  await act(async () =>
    root!.render(
      h(QueryClientProvider, { client: qc }, h(VaultDetailPane, detailProps({ selection: sel, connections: [info(true)] }))),
    ),
  )
  expect(document.querySelector('[aria-label="Reveal password"]')).not.toBeNull()
  expect(document.querySelector('[aria-label="Reveal username"]')).not.toBeNull()
})

test('D25: a revealed value is shown masked, never enters the query or mutation cache, and is dropped after 30 s', async () => {
  const sel = { kind: 'external' as const, conn: 'personal', ref: sampleEntry.ref, deleted: false, entry: sampleEntry }
  await mount(h(VaultDetailPane, detailProps({ selection: sel, connections: [info(true)] })))
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  await click(document.querySelector<HTMLButtonElement>('[aria-label="Reveal password"]')!)
  expect(fake.reveal_external_secret).toHaveBeenCalledWith('personal', 'bw/personal/2f1c#password')
  const field = document.querySelector<HTMLInputElement>('input[aria-label="value of password"]')!
  expect(field.value).toBe(SECRET)
  expect(field.type).toBe('password')

  const cached = JSON.stringify([...qc.getQueryCache().getAll().map((q) => q.state), ...qc.getMutationCache().getAll().map((m) => m.state)])
  expect(cached).not.toContain(SECRET)

  await act(async () => vi.advanceTimersByTime(REVEAL_MS))
  expect(document.querySelector('input[aria-label="value of password"]')).toBeNull()
  expect(document.body.innerHTML).not.toContain(SECRET)
})

test('SECURITY (no-value rule): detail pane and list pane never render any value-like field from a fixture', async () => {
  const LEAK_A = 'sk-live-SUPER_SECRET_NEVER_RENDER_12345'
  const LEAK_B = 'plaintext-secret-payload-98765'
  const taintedLocal = Object.assign({}, sampleLocal, {
    value: LEAK_A,
    plaintext: LEAK_B,
    secret: LEAK_A,
  }) as SecretInfo

  const taintedExternal = Object.assign({}, sampleEntry, {
    value: LEAK_A,
    password: LEAK_B,
  }) as ExtEntry

  await mount(
    h(
      'div',
      null,
      h(VaultListPane, {
        secrets: [taintedLocal],
        keyStore: 'keychain',
        connections: [info(true)],
        canConns: true,
        canSends: false,
        canSendFile: false,
        filter: { kind: 'all' },
        onFilterChange: () => undefined,
        query: '',
        onQueryChange: () => undefined,
        selection: { kind: 'local', name: taintedLocal.name },
        onSelect: () => undefined,
        expandedConns: new Set<string>(),
        onToggleConnExpand: () => undefined,
        onOpenAddSecret: () => undefined,
        onOpenAddConnection: () => undefined,
      }),
      h(VaultDetailPane, detailProps({ secrets: [taintedLocal], selection: { kind: 'local', name: taintedLocal.name } })),
      h(
        VaultDetailPane,
        detailProps({
          selection: { kind: 'external', conn: 'personal', ref: taintedExternal.ref, deleted: false, entry: taintedExternal },
        }),
      ),
    ),
  )

  expect(document.body.innerHTML).not.toContain(LEAK_A)
  expect(document.body.innerHTML).not.toContain(LEAK_B)
  expect(document.body.textContent).not.toContain(LEAK_A)
  expect(document.body.textContent).not.toContain(LEAK_B)
  expect(document.querySelector('[aria-label="Masked secret value"]')).not.toBeNull()
})

test('detail pane renders empty, local, external, connection, and send views by selection kind', async () => {
  // 1. Empty state
  await mount(h(VaultDetailPane, detailProps({ selection: null })))
  expect(document.body.textContent).toContain('Keychain Vault')
  expect(document.body.textContent).toContain('1 local secret')
  expect(document.body.textContent).toContain('Add secret')

  // 2. Local secret with version timeline + Restore on v1
  await act(async () =>
    root!.render(
      h(QueryClientProvider, { client: qc }, h(VaultDetailPane, detailProps({ selection: { kind: 'local', name: sampleLocal.name } }))),
    ),
  )
  expect(document.body.textContent).toContain('github.ci.token')
  expect(document.body.textContent).toContain('github.*')
  expect(document.body.textContent).toContain('Fine-grained PAT for releases')
  expect(document.body.textContent).toContain('Danger zone')
  await click(button('v1')!)
  expect(button('Restore v1')).toBeDefined()
  await click(button('Restore v1')!)
  expect(fake.restore_secret).toHaveBeenCalledWith('github.ci.token', 1)

  // 3. External item
  await act(async () =>
    root!.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(
          VaultDetailPane,
          detailProps({
            selection: { kind: 'external', conn: 'personal', ref: sampleEntry.ref, deleted: false, entry: sampleEntry },
          }),
        ),
      ),
    ),
  )
  expect(document.body.textContent).toContain('GitHub')
  expect(document.body.textContent).toContain('#password')
  expect(document.body.textContent).toContain('#username')
  expect(document.body.textContent).toContain('Import to vault')

  // 4. Connection detail (tidy cards, Ask switches, Browse items)
  await act(async () =>
    root!.render(
      h(QueryClientProvider, { client: qc }, h(VaultDetailPane, detailProps({ selection: { kind: 'connection', conn: 'personal' } }))),
    ),
  )
  expect(document.body.textContent).toContain('Approval prompts')
  expect(document.body.textContent).toContain('Access & Deletion')
  expect(document.body.textContent).toContain('Session & Vault Lock')
  expect(button('Browse items')).toBeDefined()

  // 5. Send detail
  await act(async () =>
    root!.render(
      h(QueryClientProvider, { client: qc }, h(VaultDetailPane, detailProps({ selection: { kind: 'send', conn: 'personal', id: 'send-1' } }))),
    ),
  )
  expect(document.body.textContent).toContain('staging-handoff')
  expect(document.body.textContent).toContain('1 of 3')
  expect(button('Revoke Send')).toBeDefined()
})

test('VaultView supports narrow-pane back navigation and lazy-loads external items only on expand', async () => {
  await mount(h(VaultView))
  expect(fake.list_external_secrets).not.toHaveBeenCalled()

  // Selecting local secret shows Back to Vault button for narrow viewports
  const localBtn = document.querySelector<HTMLButtonElement>('[data-vault-row="local"]')!
  await click(localBtn)
  const backBtn = document.querySelector<HTMLButtonElement>('[aria-label="Back to Vault list"]')!
  expect(backBtn).not.toBeNull()
  await click(backBtn)
  expect(document.querySelector('[aria-label="Back to Vault list"]')).toBeNull()

  // Expanding external connection lazy-loads items
  const expandBtn = document.querySelector<HTMLButtonElement>('[aria-label="Expand personal"]')!
  await click(expandBtn)
  expect(fake.list_external_secrets).toHaveBeenCalledWith('personal', expect.objectContaining({ deleted: false }))
})

test('VaultListPane virtualizes large local secret lists (>150 rows) so DOM stays bounded', async () => {
  const many: SecretInfo[] = Array.from({ length: 220 }, (_, i) => ({
    name: `svc${String(i % 10)}.key_${String(i).padStart(3, '0')}`,
    current: 1,
    note: '',
    source: 'local',
    updated: '2026-12-01T00:00:00Z',
    expires: null,
    versions: [{ v: 1, created: '2026-12-01T00:00:00Z', source: 'user' }],
  }))
  await mount(
    h(VaultListPane, {
      secrets: many,
      keyStore: 'keychain',
      connections: [],
      canConns: false,
      canSends: false,
      canSendFile: false,
      filter: { kind: 'all' },
      onFilterChange: () => undefined,
      query: '',
      onQueryChange: () => undefined,
      selection: null,
      onSelect: () => undefined,
      expandedConns: new Set<string>(),
      onToggleConnExpand: () => undefined,
      onOpenAddSecret: () => undefined,
      onOpenAddConnection: () => undefined,
    }),
  )
  expect(document.querySelector('[data-vault-virtualized="true"]')).not.toBeNull()
  const renderedRows = document.querySelectorAll('[data-vault-row="local"]').length
  expect(renderedRows).toBeGreaterThan(0)
  expect(renderedRows).toBeLessThan(60)
})

test('§8: Settings › Approvals labels a secret: always-ask key by connection, backend and direction', () => {
  expect(renderToStaticMarkup(h(Name, { name: 'secret:bw/personal:read' }))).toBe('<span title="secret:bw/personal:read">personal (Bitwarden) · read</span>')
  expect(renderToStaticMarkup(h(Name, { name: 'secret:aws/prod:delete' }))).toContain('prod (AWS) · delete')
  // Anything else keeps its plain, wrap-at-underscore rendering.
  expect(renderToStaticMarkup(h(Name, { name: 'secret_delete' }))).toBe('secret_<wbr/>delete')
  expect(renderToStaticMarkup(h(Name, { name: 'secret:bw/Personal:read' }))).not.toContain('Bitwarden')
})

test('§12.5: the Send dialog does not cap file size client-side and notes Bitwarden’s 500 MB limit', async () => {
  const MB = 1024 * 1024
  await mount(h(SendDialog, { open: true, onOpenChange: () => undefined, initial: { kind: 'file', file: 'artifact:a1', label: 'artifact dump.sql', bytes: 200 * MB } }))
  const file = () => [...document.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === 'File')!
  expect(file().disabled).toBe(false)
  expect(button('Create Send')?.disabled).toBe(false)
  expect(document.body.textContent).toContain('Bitwarden accepts files up to 500 MB')
})

test('AddSecretModal validates secret name (rejects "/") and submits masked value to set_secret', async () => {
  const onCreated = vi.fn()
  const onOpenChange = vi.fn()
  await mount(
    h(AddSecretModal, {
      open: true,
      onOpenChange,
      existingNames: [sampleLocal.name],
      keyStore: 'keychain',
      onCreated,
    }),
  )
  const nameInput = document.querySelector<HTMLInputElement>('input[aria-label="Secret name"]')!
  const valInput = document.querySelector<HTMLInputElement>('input[aria-label="Secret value"]')!
  const noteInput = document.querySelector<HTMLInputElement>('input[aria-label="Note"]')!
  expect(valInput.type).toBe('password')

  const setInput = (el: HTMLInputElement, val: string) =>
    act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(el, val)
      el.dispatchEvent(new Event('input', { bubbles: true }))
    })

  await setInput(nameInput, 'bad/name')
  expect(document.querySelector('[role="alert"]')?.textContent).toContain('/')
  expect(button('Store in OS Keychain')?.disabled).toBe(true)

  await setInput(nameInput, 'porkbun.api_key')
  await setInput(valInput, 's3cr3t-val')
  await setInput(noteInput, 'DNS key')
  const submit = button('Store in OS Keychain')!
  expect(submit.disabled).toBe(false)
  await click(submit)
  expect(fake.set_secret).toHaveBeenCalledWith('porkbun.api_key', 's3cr3t-val', 'DNS key')
  expect(onCreated).toHaveBeenCalledWith('porkbun.api_key')
})

test('VaultListPane renders External connections before Local vault secrets and Bitwarden Sends', async () => {
  await mount(
    h(VaultListPane, {
      secrets: [sampleLocal],
      keyStore: 'keychain',
      connections: [info(true)],
      canConns: true,
      canSends: true,
      canSendFile: false,
      filter: { kind: 'all' },
      onFilterChange: () => undefined,
      query: '',
      onQueryChange: () => undefined,
      selection: null,
      onSelect: () => undefined,
      expandedConns: new Set<string>(['personal']),
      onToggleConnExpand: () => undefined,
      onOpenAddSecret: () => undefined,
      onOpenAddConnection: () => undefined,
    }),
  )

  const sections = [...document.querySelectorAll<HTMLElement>('aside[aria-label="Vault items"] section[aria-label]')].map((s) =>
    s.getAttribute('aria-label'),
  )
  expect(sections).toEqual(['External connections', 'Local vault secrets', 'Bitwarden Sends'])

  const rows = [...document.querySelectorAll<HTMLElement>('[data-vault-row]')].map((el) => el.dataset.vaultRow)
  expect(rows).toEqual(['connection', 'external', 'local', 'send'])
})

test('§8: ExternalSettingsPanel omits the removed Send file size row and keeps Copy link press setting', async () => {
  await mount(h(ExternalSettingsPanel))
  expect(document.body.textContent).toContain('Copying a Send link needs your press')
  expect(document.body.textContent).not.toContain('Send file size')
})
