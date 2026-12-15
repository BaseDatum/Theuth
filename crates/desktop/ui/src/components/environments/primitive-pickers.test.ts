// Pick-first environment primitive editor tests: all 9 primitive kinds, no-inventory fallback,
// editing existing primitives, and MachineScope RPC forwarding.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import {
  MachineScope,
  type SettingsMachines,
  SettingsMachinesProvider,
  aimedAt,
} from '@/components/settings/machine-target'
import type { Machine } from '@/lib/mesh-machines'
import { LOCAL } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import type { Project } from '@/rpc/bindings/method.agent.output'
import type { McpStatusResult } from '@/rpc/bindings/method.mcp_2dserver.output'
import type { ConnInfo, ListPage, SecretsList } from '@/rpc/bindings/method.secrets.output'
import { useConnection } from '@/store/connection'
import { EnvironmentEditor } from './PrimitiveEditor'
import {
  SCAN_MACHINE_HINT,
  buildFileEnvOptions,
  buildHostOptions,
  buildKeychainOptions,
  buildLoginTemplates,
  buildMcpOptions,
  buildPathOptions,
  buildSecretOptions,
  buildSocketOptions,
  buildVarKeyOptions,
  buildVarValueOptions,
  secretNameToEnvKey,
  togglePathRecursive,
} from './PrimitivePickers'
import { emptyEnvironment } from './helpers'
import type { Environment, MachineInventory, Primitive } from './types'

const dialogMocks = vi.hoisted(() => ({
  open: vi.fn<(...args: unknown[]) => Promise<string | string[] | null>>(async () => null),
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: (...args: unknown[]) => dialogMocks.open(...args),
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), {
    error: vi.fn(),
    info: vi.fn(),
    message: vi.fn(),
    success: vi.fn(),
  }),
}))

// jsdom lacks scrollIntoView (cmdk calls it on highlight).
if (typeof Element !== 'undefined' && !Element.prototype.scrollIntoView) {
  Element.prototype.scrollIntoView = function () {}
}

const SAMPLE_INVENTORY: MachineInventory = {
  engine: 'mac-local',
  scanned_at_ms: 1700000000000,
  items: [
    { kind: 'aws_profile', name: 'prod-admin', detail: 'us-east-1 · account 123456789012', paths: ['~/.aws/config'] },
    { kind: 'kube_context', name: 'eks-prod', detail: 'https://k8s.acme.internal:6443', paths: ['~/.kube/config'] },
    { kind: 'docker_auth', name: 'ghcr.io', detail: 'container registry', paths: ['~/.docker/config.json'] },
    { kind: 'git_host', name: 'github.com', detail: 'ssh + https', paths: [] },
    { kind: 'mcp_server', name: 'linear', detail: 'Linear issue tracker', paths: [] },
    { kind: 'socket', name: 'orbstack', detail: 'OrbStack Docker socket', paths: ['/Users/sky/.orbstack/run/docker.sock'] },
    { kind: 'keychain', name: 'com.acme.cli-token', detail: 'macOS Login Keychain metadata', paths: [] },
  ],
}

const SAMPLE_SECRETS: SecretsList = {
  secrets: [
    { name: 'github-token', note: 'Personal access token', current: 2, versions: [], updated: '2026-12-01T00:00:00Z', expires: null, source: 'local' },
    { name: 'prod.db.password', note: 'Primary Postgres password', current: 1, versions: [], updated: '2026-12-01T00:00:00Z', expires: null, source: 'local' },
  ],
  key_store: 'keychain',
}

const SAMPLE_CONNS: ConnInfo[] = [
  {
    backend: 'aws',
    conn: 'prod',
    summary: 'work-admin · us-east-1',
    status: { state: 'ready' },
    login: null,
    ask: { read: false, write: true, delete: true, send: null },
    settings: {} as ConnInfo['settings'],
  },
  {
    backend: 'bw',
    conn: 'personal',
    summary: 'me@example.com · vault.bitwarden.com',
    status: { state: 'ready' },
    login: 'password',
    ask: { read: false, write: true, delete: true, send: true },
    settings: {} as ConnInfo['settings'],
  },
]

const SAMPLE_EXTERNAL_PAGES: Record<string, ListPage> = {
  prod: {
    entries: [
      {
        ref: 'aws/prod/app/db/main',
        name: 'app/db/main',
        kind: 'json',
        location: 'us-east-1',
        keys: ['password', 'host'],
        recoverable_until: null,
        versions: [],
      },
    ],
    next: null,
  },
  personal: {
    entries: [
      {
        ref: 'bw/personal/item-42',
        name: 'GitHub CI',
        kind: 'login',
        location: 'Personal / Dev',
        keys: ['username', 'password'],
        recoverable_until: null,
        versions: [],
      },
    ],
    next: null,
  },
}

const SAMPLE_MCP_STATUS: McpStatusResult = {
  type: 'McpProgress',
  connected: ['kubernetes', 'postgres'],
  connecting: ['sentry'],
  failed: ['pagerduty'],
  homes_problem: null,
}

const SAMPLE_PROJECTS: Project[] = [
  {
    name: 'acme-infra',
    key: 'AI',
    status: 'active',
    description: 'Terraform & Kubernetes',
    color: null,
    icon: null,
    created_ms: 1700000000000,
    implicit: false,
    metadata: { default_cwd: '/Users/sky/work/acme-infra' },
  },
]

function setupMockApi(overrides: {
  inventory?: MachineInventory
  secrets?: SecretsList
  conns?: ConnInfo[]
  externalPages?: Record<string, ListPage>
  mcpStatus?: McpStatusResult
  projects?: Project[]
} = {}) {
  const calls: Array<{ method: string; args: unknown[] }> = []
  const api = {
    list_environments: vi.fn(async () => []),
    get_machine_inventory: vi.fn(async () => {
      calls.push({ method: 'get_machine_inventory', args: [] })
      return overrides.inventory ?? SAMPLE_INVENTORY
    }),
    list_secrets: vi.fn(async () => {
      calls.push({ method: 'list_secrets', args: [] })
      return overrides.secrets ?? SAMPLE_SECRETS
    }),
    list_secret_connections: vi.fn(async () => {
      calls.push({ method: 'list_secret_connections', args: [] })
      return overrides.conns ?? SAMPLE_CONNS
    }),
    list_external_secrets: vi.fn(async (conn: string, q: unknown) => {
      calls.push({ method: 'list_external_secrets', args: [conn, q] })
      const pages = overrides.externalPages ?? SAMPLE_EXTERNAL_PAGES
      return pages[conn] ?? { entries: [], next: null }
    }),
    mcp_status: vi.fn(async () => {
      calls.push({ method: 'mcp_status', args: [] })
      return overrides.mcpStatus ?? SAMPLE_MCP_STATUS
    }),
    projects_list: vi.fn(async () => {
      calls.push({ method: 'projects_list', args: [] })
      return overrides.projects ?? SAMPLE_PROJECTS
    }),
    reveal_external_secret: vi.fn(async () => {
      throw new Error('SECURITY: reveal_external_secret must never be called by primitive pickers')
    }),
  }
  useConnection.setState({
    api: api as unknown as Api,
    client: null,
    discovery: { phase: 'legacy' } as never,
  })
  return { api, calls }
}

afterEach(() => {
  dialogMocks.open.mockReset()
  useConnection.setState({ client: null, api: null })
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__
  document.body.innerHTML = ''
})

async function flush(times = 3) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20))
    })
  }
}

async function mountEditor(
  initialDraft: Environment,
  onChange: (next: Environment) => void,
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
) {
  let current = initialDraft
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  const render = () => {
    root.render(
      createElement(
        QueryClientProvider,
        { client: qc },
        createElement(EnvironmentEditor, {
          draft: current,
          onChange: (next) => {
            current = next
            onChange(next)
            render()
          },
        }),
      ),
    )
  }
  await act(async () => {
    render()
  })
  await flush()
  return {
    container,
    getDraft: () => current,
    unmount: async () => {
      await act(async () => {
        root.unmount()
      })
      container.remove()
    },
  }
}

/** Switch the Radix Select for primitive kind using keyboard open + click in jsdom. */
async function selectPrimitiveKind(kindLabel: string) {
  const trigger = document.querySelector<HTMLButtonElement>('button[aria-label="Primitive kind"]')
  expect(trigger).not.toBeNull()
  await act(async () => {
    trigger!.focus()
    trigger!.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
  })
  await flush(2)
  const options = Array.from(document.querySelectorAll<HTMLElement>('[role="option"]'))
  const target = options.find((el) => el.textContent?.trim() === kindLabel)
  expect(target, `expected Select option "${kindLabel}"`).toBeDefined()
  await act(async () => {
    target!.click()
  })
  await flush(2)
}

/** Open a SearchablePicker by testId and click an option whose text includes `needle`. */
async function pickComboboxOption(testId: string, needle: string): Promise<string[]> {
  const wrapper = document.querySelector<HTMLElement>(`[data-testid="${testId}"]`)
  expect(wrapper, `missing picker ${testId}`).not.toBeNull()
  const trigger = wrapper!.querySelector<HTMLButtonElement>('button[role="combobox"]')
  expect(trigger, `missing combobox trigger in ${testId}`).not.toBeNull()
  await act(async () => {
    trigger!.click()
  })
  await flush(2)
  const items = Array.from(document.querySelectorAll<HTMLElement>('[cmdk-item]'))
  const labels = items.map((i) => i.textContent ?? '')
  const match = items.find((i) => i.textContent?.includes(needle))
  expect(match, `expected option "${needle}" in ${testId}, got: ${labels.join(' | ')}`).toBeDefined()
  await act(async () => {
    match!.click()
  })
  await flush(2)
  return labels
}

async function clickButtonByText(text: string) {
  const btn = Array.from(document.querySelectorAll<HTMLButtonElement>('button')).find((b) =>
    b.textContent?.includes(text),
  )
  expect(btn, `missing button "${text}"`).toBeDefined()
  await act(async () => {
    btn!.click()
  })
  await flush(2)
}

function setInputValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
  const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set
  setter?.call(el, value)
  el.dispatchEvent(new Event('input', { bubbles: true }))
  el.dispatchEvent(new Event('change', { bubbles: true }))
}

describe('PrimitivePickers pure builders', () => {
  test('secretNameToEnvKey uppercases and replaces non [A-Z0-9_] with underscore', () => {
    expect(secretNameToEnvKey('github-token')).toBe('GITHUB_TOKEN')
    expect(secretNameToEnvKey('prod.db.password')).toBe('PROD_DB_PASSWORD')
    expect(secretNameToEnvKey('{{secret:aws/prod/app/db/main#password}}')).toBe('APP_DB_MAIN_PASSWORD')
  })

  test('buildSecretOptions formats vault and external refs using double-brace grammar without values', () => {
    const opts = buildSecretOptions(SAMPLE_SECRETS.secrets, [
      { conn: SAMPLE_CONNS[0]!, entries: SAMPLE_EXTERNAL_PAGES.prod!.entries },
      { conn: SAMPLE_CONNS[1]!, entries: SAMPLE_EXTERNAL_PAGES.personal!.entries },
    ])
    const vals = opts.map((o) => o.value)
    expect(vals).toContain('{{secret:github-token}}')
    expect(vals).toContain('{{secret:prod.db.password}}')
    expect(vals).toContain('{{secret:aws/prod/app/db/main}}')
    expect(vals).toContain('{{secret:aws/prod/app/db/main#password}}')
    expect(vals).toContain('{{secret:bw/personal/item-42#password}}')
  })

  test('togglePathRecursive appends and strips /** cleanly', () => {
    expect(togglePathRecursive('/Users/sky/work/acme', true)).toBe('/Users/sky/work/acme/**')
    expect(togglePathRecursive('/Users/sky/work/acme/', true)).toBe('/Users/sky/work/acme/**')
    expect(togglePathRecursive('/Users/sky/work/acme/**', false)).toBe('/Users/sky/work/acme')
  })

  test('buildHostOptions derives suggestions from env primitives and inventory', () => {
    const primitives: Primitive[] = [
      { kind: 'var', key: 'AWS_PROFILE', value: 'prod-admin' },
      { kind: 'var', key: 'AWS_REGION', value: 'us-east-1' },
    ]
    const opts = buildHostOptions(SAMPLE_INVENTORY.items, primitives)
    const rules = opts.map((o) => o.value)
    expect(rules).toContain('*.amazonaws.com:443')
    expect(rules).toContain('sts.us-east-1.amazonaws.com:443')
    expect(rules).toContain('k8s.acme.internal:6443')
    expect(rules).toContain('ghcr.io:443')
    expect(rules).toContain('github.com:443')
  })

  test('static builders stay populated with empty inventory', () => {
    expect(buildVarKeyOptions([]).map((o) => o.value)).toContain('AWS_PROFILE')
    expect(buildVarValueOptions('AWS_REGION', []).map((o) => o.value)).toContain('us-east-1')
    expect(buildFileEnvOptions([]).map((o) => o.value)).toContain('KUBECONFIG')
    expect(buildPathOptions([], []).length).toBe(0)
    expect(buildMcpOptions(null, []).length).toBe(0)
    expect(buildLoginTemplates([]).map((t) => t.slug)).toEqual(
      expect.arrayContaining(['aws-sso', 'gcloud-auth', 'az-login', 'kubectl-oidc', 'gh-auth', 'docker-login', 'vault-login']),
    )
    expect(buildSocketOptions([]).map((o) => o.value)).toEqual(
      expect.arrayContaining([
        '$SSH_AUTH_SOCK',
        '/var/run/docker.sock',
        '~/.colima/default/docker.sock',
        '~/.orbstack/run/docker.sock',
      ]),
    )
    expect(buildKeychainOptions([])).toEqual([])
  })
})

describe('PrimitiveEditor pick-first inputs (all 9 kinds)', () => {
  test('1. var: picks key from inventory/common and value from inventory profiles', async () => {
    setupMockApi()
    const updates: Environment[] = []
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), (e) => updates.push(e))
    try {
      await pickComboboxOption('var-key-picker', 'AWS_PROFILE')
      await pickComboboxOption('var-value-picker', 'prod-admin')
      await clickButtonByText('Add var')

      const added = mounted.getDraft().primitives
      expect(added).toEqual([{ kind: 'var', key: 'AWS_PROFILE', value: 'prod-admin' }])
    } finally {
      await mounted.unmount()
    }
  })

  test('2. secret: picks vault + external secrets, prefills ENV_KEY, stores {{secret:...}} ref, never fetches values', async () => {
    const { api } = setupMockApi()
    const updates: Environment[] = []
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), (e) => updates.push(e))
    try {
      await selectPrimitiveKind('Secrets')
      const labels = await pickComboboxOption('secret-ref-picker', 'github-token')
      // External manager entries are also listed alongside vault secrets.
      expect(labels.some((l) => l.includes('app/db/main'))).toBe(true)
      expect(labels.some((l) => l.includes('GitHub CI'))).toBe(true)

      const envKeyInput = document.querySelector<HTMLInputElement>('input[aria-label="Secret environment variable name"]')
      expect(envKeyInput?.value).toBe('GITHUB_TOKEN')

      await clickButtonByText('Add secret')
      expect(mounted.getDraft().primitives).toEqual([
        { kind: 'secret', key: 'GITHUB_TOKEN', ref: '{{secret:github-token}}' },
      ])
      expect(api.reveal_external_secret).not.toHaveBeenCalled()
    } finally {
      await mounted.unmount()
    }
  })

  test('3. file: chooses a real file, picks env var, inserts secret at cursor, and commits file primitive', async () => {
    setupMockApi()
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('Files')

      // Load file via hidden file input triggered by "Choose file…"
      const fileInput = document.querySelector<HTMLInputElement>('input[type="file"]')
      expect(fileInput).not.toBeNull()
      const fakeFile = {
        name: 'kubeconfig',
        size: 32,
        text: async () => 'apiVersion: v1\ntoken: ',
      } as unknown as File
      Object.defineProperty(fileInput!, 'files', { value: [fakeFile], configurable: true })
      await act(async () => {
        fileInput!.dispatchEvent(new Event('change', { bubbles: true }))
      })
      await flush()

      const nameInput = document.querySelector<HTMLInputElement>('input[aria-label="Filename"]')
      expect(nameInput?.value).toBe('kubeconfig')

      // Env var picker offers standard config env vars (and already guessed KUBECONFIG).
      await pickComboboxOption('file-env-picker', 'KUBECONFIG')

      // Place cursor at end of textarea and click "Insert secret…"
      const textarea = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="File content"]')
      expect(textarea).not.toBeNull()
      textarea!.setSelectionRange(textarea!.value.length, textarea!.value.length)
      await clickButtonByText('Insert secret…')
      const secretItem = Array.from(document.querySelectorAll<HTMLElement>('[cmdk-item]')).find((el) =>
        el.textContent?.includes('github-token'),
      )
      expect(secretItem).toBeDefined()
      await act(async () => {
        secretItem!.click()
      })
      await flush()

      await clickButtonByText('Add file')
      expect(mounted.getDraft().primitives).toEqual([
        {
          kind: 'file',
          filename: 'kubeconfig',
          content: 'apiVersion: v1\ntoken: {{secret:github-token}}',
          env: 'KUBECONFIG',
        },
      ])
    } finally {
      await mounted.unmount()
    }
  })

  test('4. path: chooses folder via Tauri dialog, toggles /** recursively, and suggests project roots', async () => {
    ;(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {}
    dialogMocks.open.mockResolvedValueOnce('/Users/sky/work/acme-infra')
    setupMockApi()
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('Paths')

      // Project root from projects_list appears in picker options
      const labels = await pickComboboxOption('path-glob-picker', '/Users/sky/work/acme-infra')
      expect(labels.some((l) => l.includes('acme-infra'))).toBe(true)

      // Choose folder via Tauri dialog
      await clickButtonByText('Choose folder…')
      expect(dialogMocks.open).toHaveBeenCalledWith({ directory: true, multiple: false })

      // Toggle "Include everything inside" OFF then ON
      const toggle = document.querySelector<HTMLButtonElement>('button[aria-label="Include everything inside"]')
      expect(toggle).not.toBeNull()
      expect(toggle!.getAttribute('aria-checked')).toBe('true')
      await act(async () => {
        toggle!.click()
      })
      await flush(1)
      expect(toggle!.getAttribute('aria-checked')).toBe('false')
      await act(async () => {
        toggle!.click()
      })
      await flush(1)
      expect(toggle!.getAttribute('aria-checked')).toBe('true')

      await clickButtonByText('Add path')
      expect(mounted.getDraft().primitives).toEqual([
        { kind: 'path', glob: '/Users/sky/work/acme-infra/**', access: 'read' },
      ])
    } finally {
      await mounted.unmount()
    }
  })

  test('5. host: suggests hosts implied by other primitives & inventory and supports deny toggle', async () => {
    setupMockApi()
    const seed = emptyEnvironment('aws-prod', 'AWS Prod', {
      primitives: [{ kind: 'var', key: 'AWS_PROFILE', value: 'prod-admin' }],
    })
    const mounted = await mountEditor(seed, () => {})
    try {
      await selectPrimitiveKind('Hosts')
      await pickComboboxOption('host-rule-picker', '*.amazonaws.com:443')
      await clickButtonByText('Deny (!)')
      await clickButtonByText('Add host')

      expect(mounted.getDraft().primitives[1]).toEqual({
        kind: 'host',
        rule: '!*.amazonaws.com:443',
      })
    } finally {
      await mounted.unmount()
    }
  })

  test('6. mcp: picks installed server from mcp_status and edits env overrides as key/value rows', async () => {
    setupMockApi()
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('MCP servers')
      // Must NOT render a free textarea for MCP env overrides
      expect(mounted.container.querySelector('textarea')).toBeNull()

      await pickComboboxOption('mcp-server-picker', 'kubernetes')
      await clickButtonByText('Add env row')

      const keyInput = document.querySelector<HTMLInputElement>('input[aria-label="MCP override key"]')
      const valInput = document.querySelector<HTMLInputElement>('input[aria-label="MCP override value"]')
      expect(keyInput).not.toBeNull()
      expect(valInput).not.toBeNull()
      await act(async () => {
        setInputValue(keyInput!, 'KUBE_NAMESPACE')
        setInputValue(valInput!, 'payments')
      })

      await clickButtonByText('Add MCP')
      expect(mounted.getDraft().primitives).toEqual([
        { kind: 'mcp', server: 'kubernetes', env: { KUBE_NAMESPACE: 'payments' } },
      ])
    } finally {
      await mounted.unmount()
    }
  })

  test('7. login: picks CLI/inventory template, prefills editable fields, commits login primitive', async () => {
    setupMockApi()
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('Sign-ins')
      await pickComboboxOption('login-template-picker', 'AWS SSO · prod-admin')

      const slugInput = document.querySelector<HTMLInputElement>('input[aria-label="Login slug"]')
      const cmdInput = document.querySelector<HTMLInputElement>('input[aria-label="Login command"]')
      const checkInput = document.querySelector<HTMLInputElement>('input[aria-label="Login check command"]')
      expect(slugInput?.value).toBe('aws-prod-admin')
      expect(cmdInput?.value).toBe('aws sso login --profile prod-admin')
      expect(checkInput?.value).toBe('aws sts get-caller-identity --profile prod-admin')

      await clickButtonByText('Add sign-in')
      expect(mounted.getDraft().primitives).toEqual([
        {
          kind: 'login',
          name: 'aws-prod-admin',
          command: 'aws sso login --profile prod-admin',
          check: 'aws sts get-caller-identity --profile prod-admin',
          device_code: false,
          interactive: true,
          grants: [],
        },
      ])
    } finally {
      await mounted.unmount()
    }
  })

  test('8. socket: picks detected socket from inventory or common socket', async () => {
    setupMockApi()
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('Sockets')
      const labels = await pickComboboxOption('socket-path-picker', '$SSH_AUTH_SOCK')
      expect(labels.some((l) => l.includes('/Users/sky/.orbstack/run/docker.sock'))).toBe(true)
      expect(labels.some((l) => l.includes('/var/run/docker.sock'))).toBe(true)

      await clickButtonByText('Add socket')
      expect(mounted.getDraft().primitives).toEqual([{ kind: 'socket', path: '$SSH_AUTH_SOCK' }])
    } finally {
      await mounted.unmount()
    }
  })

  test('9. keychain: shows inventory keychain metadata (never reads contents) and writes exact engine shape', async () => {
    setupMockApi()
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('Keychain')
      await pickComboboxOption('keychain-item-picker', 'com.acme.cli-token')
      await clickButtonByText('Add keychain')

      expect(mounted.getDraft().primitives).toEqual([{ kind: 'keychain' }])
    } finally {
      await mounted.unmount()
    }
  })
})

describe('PrimitiveEditor fallbacks, editing existing values, and MachineScope routing', () => {
  test('unscanned inventory still offers static lists and shows scan hint', async () => {
    setupMockApi({
      inventory: { engine: 'fresh-mac', scanned_at_ms: 0, items: [] },
    })
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      expect(mounted.container.textContent).toContain(SCAN_MACHINE_HINT)
      // Static var keys still selectable
      await pickComboboxOption('var-key-picker', 'AWS_REGION')
      await pickComboboxOption('var-value-picker', 'us-east-1')
      await clickButtonByText('Add var')
      expect(mounted.getDraft().primitives).toEqual([{ kind: 'var', key: 'AWS_REGION', value: 'us-east-1' }])
    } finally {
      await mounted.unmount()
    }
  })

  test('editing an existing primitive shows its current value as selected and updates it in place', async () => {
    setupMockApi()
    const seed = emptyEnvironment('dev', 'Dev', {
      primitives: [{ kind: 'socket', path: '~/.colima/default/docker.sock' }],
    })
    const mounted = await mountEditor(seed, () => {})
    try {
      const editBtn = mounted.container.querySelector<HTMLButtonElement>('button[aria-label="Edit socket primitive"]')
      expect(editBtn).not.toBeNull()
      await act(async () => {
        editBtn!.click()
      })
      await flush(2)

      const trigger = document.querySelector<HTMLButtonElement>('[data-testid="socket-path-picker"] button[role="combobox"]')
      expect(trigger?.textContent).toContain('~/.colima/default/docker.sock')

      await pickComboboxOption('socket-path-picker', '$SSH_AUTH_SOCK')
      await clickButtonByText('Update socket')
      expect(mounted.getDraft().primitives).toEqual([{ kind: 'socket', path: '$SSH_AUTH_SOCK' }])
    } finally {
      await mounted.unmount()
    }
  })

  test('keychain falls back to clearly labelled typed field when inventory has no keychain items', async () => {
    setupMockApi({
      inventory: { engine: 'fresh-mac', scanned_at_ms: 0, items: [] },
    })
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('Keychain')
      expect(document.getElementById('keychain-reference-input')).not.toBeNull()
      expect(mounted.container.textContent).toContain('contents are never read')
      await clickButtonByText('Add keychain')
      expect(mounted.getDraft().primitives).toEqual([{ kind: 'keychain' }])
    } finally {
      await mounted.unmount()
    }
  })

  test('"Type it instead" escape hatch lets the user enter custom values not in any list', async () => {
    setupMockApi({
      inventory: { engine: 'fresh-mac', scanned_at_ms: 0, items: [] },
    })
    const mounted = await mountEditor(emptyEnvironment('dev', 'Dev'), () => {})
    try {
      await selectPrimitiveKind('Hosts')
      await clickButtonByText('Type it instead')
      const customInput = document.querySelector<HTMLInputElement>('input[aria-label="Host rule"]')
      expect(customInput).not.toBeNull()
      await act(async () => {
        setInputValue(customInput!, '!sts.gov-east-1.amazonaws.com')
      })
      await clickButtonByText('Add host')
      expect(mounted.getDraft().primitives).toEqual([
        { kind: 'host', rule: '!sts.gov-east-1.amazonaws.com' },
      ])
    } finally {
      await mounted.unmount()
    }
  })

  test('routes picker RPCs through MachineScope engine_call when editing on a remote machine', async () => {
    const forwarded: Array<{ engine: string; method: string }> = []
    const mac: Machine = {
      id: 'mac-1',
      name: 'Mac',
      kind: 'local',
      connected: true,
      client: LOCAL,
      forwarded: false,
      hub: true,
      online: true,
      sealed: false,
      path: null,
    }
    const p50: Machine = {
      id: 'p50-1',
      name: 'P50',
      kind: 'peer',
      connected: false,
      client: LOCAL,
      forwarded: true,
      hub: false,
      online: true,
      sealed: false,
      path: 'direct',
    }
    const hubApi = {
      list_environments: vi.fn(async () => []),
      get_machine_inventory: vi.fn(async () => ({ engine: 'mac-1', scanned_at_ms: 0, items: [] })),
      list_secrets: vi.fn(async () => ({ secrets: [], key_store: 'keychain' })),
      list_secret_connections: vi.fn(async () => []),
      mcp_status: vi.fn(async () => ({ type: 'McpProgress', connected: [], connecting: [], failed: [], homes_problem: null })),
      engine_call: vi.fn(async (engine: string, method: string) => {
        forwarded.push({ engine, method })
        if (method === 'info') return { name: 'P50', engine: 'p50-1' }
        if (method === 'get_machine_inventory') return { engine: 'p50-1', scanned_at_ms: 1700000000000, items: [] }
        if (method === 'list_secrets') return SAMPLE_SECRETS
        if (method === 'list_secret_connections') return []
        if (method === 'mcp_status') return SAMPLE_MCP_STATUS
        return null
      }),
    }
    useConnection.setState({
      api: hubApi as unknown as Api,
      discovery: { phase: 'legacy' } as never,
    })

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    const settings: SettingsMachines = {
      machines: [mac, p50],
      target: p50,
      connected: mac,
      api: hubApi as unknown as Api,
      local: hubApi as unknown as Api,
      meshClient: LOCAL,
      qc,
      tab: null,
      open: () => {},
    }

    const container = document.createElement('div')
    document.body.appendChild(container)
    const root = createRoot(container)
    await act(async () => {
      root.render(
        createElement(
          QueryClientProvider,
          { client: qc },
          createElement(
            SettingsMachinesProvider,
            { value: settings },
            createElement(MachineScope, {
              machine: aimedAt({ scope: 'machine' }, p50),
              children: createElement(EnvironmentEditor, {
                draft: emptyEnvironment('remote-dev', 'Remote Dev'),
                onChange: () => {},
              }),
            }),
          ),
        ),
      )
    })
    await flush(5)
    try {
      await selectPrimitiveKind('Secrets')
      await flush(3)
      await selectPrimitiveKind('MCP servers')
      await flush(3)

      const methodsForP50 = forwarded.filter((f) => f.engine === 'p50-1').map((f) => f.method)
      expect(methodsForP50).toContain('get_machine_inventory')
      expect(methodsForP50).toContain('list_secrets')
      expect(methodsForP50).toContain('mcp_status')
      // Direct local hub methods must NOT have been called when scoped to remote machine.
      expect(hubApi.get_machine_inventory).not.toHaveBeenCalled()
      expect(hubApi.list_secrets).not.toHaveBeenCalled()
      expect(hubApi.mcp_status).not.toHaveBeenCalled()
    } finally {
      await act(async () => {
        root.unmount()
      })
      container.remove()
    }
  })
})
