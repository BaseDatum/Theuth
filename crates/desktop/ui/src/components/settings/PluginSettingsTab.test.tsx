import './test-dom'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { grantedLines } from '@/components/plugins/GrantLines'
import { PLUGIN_SETTINGS_STRINGS, isPluginSecretRequest } from '@/components/settings/plugin-settings-contract'
import { PluginSettingsFallback, PluginSettingsTab } from '@/components/settings/PluginSettingsTab'
import { routeTarget } from '@/components/settings/route-target'
import type * as PluginsLib from '@/lib/plugins'
import type * as Rpc from '@/lib/rpc'
import type { Grants, PlacementInfo, PluginInfo, SurfaceSnapshot } from '@/rpc/bindings/method.plugins.output'
import { type SecretRequested, useSecretRequests } from '@/store/approvals'

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({}),
}))

vi.mock('@/lib/plugins', async (original) => ({
  ...(await original<typeof PluginsLib>()),
  usePluginSurface: vi.fn(() => ({ content: undefined, refresh: vi.fn() })),
}))

vi.mock('@/components/plugins/PluginSurface', () => ({
  PluginSurface: ({ plugin, placement }: { plugin: string; placement: string }) => (
    <div data-testid="mock-plugin-surface" data-plugin={plugin} data-placement={placement} />
  ),
}))

let cleanup: (() => void) | null = null

afterEach(() => {
  cleanup?.()
  cleanup = null
  useSecretRequests.getState().replace([])
  document.body.innerHTML = ''
})

const echoPlugin: PluginInfo = {
  name: 'echo-chat',
  version: '0.1.0',
  description: 'Echo chat channel plugin',
  state: 'running',
  error: null,
  enabled: true,
  needs_approval: false,
  card: null,
  placements: [],
  tools: [],
  dir: '/home/me/.theuth/plugins/echo-chat',
  log: '/home/me/.theuth/logs/plugins/echo-chat.log',
  approved_at: '2026-12-24T10:00:00Z',
  order: 0,
}

const echoPlacement: PlacementInfo = {
  id: 'settings',
  kind: 'settings',
  section: 'channels',
  label: 'Echo Chat',
  icon: 'message-square',
  status: true,
  open: null,
  size: null,
  format: 'openui',
  fallback: 'text',
  hidden: false,
  command: null,
}

const echoStatus: SurfaceSnapshot = {
  plugin: 'echo-chat',
  placement: 'settings',
  revision: 1,
  format: 'openui',
  dot: 'ok',
  badge: null,
  label: 'Echo Chat',
  tooltip: 'Connected',
}

function makeSecretRequest(over: Partial<SecretRequested> & Pick<SecretRequested, 'id' | 'name'>): SecretRequested {
  return {
    type: 'SecretRequested',
    session: 'plugin:echo-chat',
    note: '',
    current: null,
    title: null,
    fields: [],
    ...over,
  }
}

test('routeTarget admits plugin-<name> tabs and rejects malformed names', () => {
  expect(routeTarget('plugin-echo-chat', {})).toEqual({ kind: 'render' })
  expect(routeTarget('plugin-Bad_Name', {})).toEqual({ kind: 'tab', tab: 'appearance', search: {} })
})

test('isPluginSecretRequest filters strictly by plugin.<name>. prefix', () => {
  const matching = makeSecretRequest({
    id: 'req-match',
    name: 'plugin.echo-chat.account',
    fields: [
      { name: 'plugin.echo-chat.password', label: 'Password', masked: true, current: null },
    ],
  })
  const matchingViaFieldOnly = makeSecretRequest({
    id: 'req-field',
    name: 'account',
    fields: [
      { name: 'plugin.echo-chat.password', label: 'Password', masked: true, current: null },
    ],
  })
  const otherPlugin = makeSecretRequest({
    id: 'req-other',
    name: 'plugin.other.password',
    fields: [
      { name: 'plugin.other.password', label: 'Password', masked: true, current: null },
    ],
  })
  const nonPlugin = makeSecretRequest({
    id: 'req-global',
    name: 'openai.api_key',
    fields: [
      { name: 'openai.api_key', label: 'API key', masked: true, current: null },
    ],
  })

  expect(isPluginSecretRequest(matching, 'echo-chat')).toBe(true)
  expect(isPluginSecretRequest(matchingViaFieldOnly, 'echo-chat')).toBe(true)
  expect(isPluginSecretRequest(otherPlugin, 'echo-chat')).toBe(false)
  expect(isPluginSecretRequest(nonPlugin, 'echo-chat')).toBe(false)
})

test('PluginSettingsTab renders inline SecretRequestCard for matching plugin secrets only', async () => {
  const echoReq = makeSecretRequest({
    id: 'req-echo',
    name: 'plugin.echo-chat.password',
    title: 'Sign in to Echo Chat',
    note: 'Enter your Echo Chat password',
    fields: [
      { name: 'plugin.echo-chat.password', label: 'Password', masked: true, current: null },
    ],
  })
  const otherReq = makeSecretRequest({
    id: 'req-other',
    name: 'plugin.other.token',
    title: 'Sign in to Other Plugin',
    note: 'Enter your Other token',
    fields: [
      { name: 'plugin.other.token', label: 'Token', masked: true, current: null },
    ],
  })

  useSecretRequests.getState().replace([echoReq, otherReq])

  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  cleanup = () => {
    act(() => root.unmount())
    host.remove()
  }

  await act(async () => {
    root.render(<PluginSettingsTab plugin={echoPlugin} placement={echoPlacement} status={echoStatus} />)
  })

  expect(host.textContent).toContain(PLUGIN_SETTINGS_STRINGS.pendingSecretsHeading)
  expect(host.textContent).toContain('Sign in to Echo Chat')
  expect(host.querySelector('[aria-label="value of plugin.echo-chat.password"]')).not.toBeNull()
  expect(host.textContent).not.toContain('Sign in to Other Plugin')
  expect(host.querySelector('[aria-label="value of plugin.other.token"]')).toBeNull()
  expect(host.querySelector('[data-dot="ok"]')).not.toBeNull()
  expect(host.textContent).toContain('Connected')
  expect(host.querySelector('[data-testid="mock-plugin-surface"]')?.getAttribute('data-plugin')).toBe('echo-chat')
})

test('PluginSettingsFallback renders not-found guidance for disabled or missing plugins', async () => {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  cleanup = () => {
    act(() => root.unmount())
    host.remove()
  }

  await act(async () => {
    root.render(<PluginSettingsFallback pluginName="echo-chat" />)
  })

  expect(host.textContent).toContain('echo-chat')
  expect(host.textContent).toContain(PLUGIN_SETTINGS_STRINGS.notFound)
})

test('grantedLines renders channel and secrets_access capabilities', () => {
  const grants: Grants = {
    subscribe: [],
    emits: [],
    placements: [],
    tools: [],
    capabilities: {
      notify: false,
      input: false,
      call: null,
      channel: { name: 'echo-chat', label: 'Echo', icon: 'message-square' },
      secrets: { prefix: 'plugin.echo-chat.' },
    },
    secrets: [],
    run: ['echo-chat'],
    cwd: '.',
    env: {},
  }

  const lines = grantedLines(grants)
  const channelLine = lines.find((l) => l.key === 'channel')
  const secretsLine = lines.find((l) => l.key === 'secrets_access')

  expect(channelLine).toEqual({
    key: 'channel',
    text: 'Registers as user channel echo-chat (message_user via=echo-chat)',
    risk: 'mutating',
    new: false,
  })
  expect(secretsLine).toEqual({
    key: 'secrets_access',
    text: 'May request, read, store and delete vault secrets under plugin.echo-chat.*',
    risk: 'destructive',
    new: false,
  })
})
