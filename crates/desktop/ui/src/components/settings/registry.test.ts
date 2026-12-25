import { afterEach, expect, test, vi } from 'vitest'
// The registry imports every tab component; some stores read `localStorage` at import; no DOM in the runner.
vi.hoisted(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined })
})
import { categories, MOVED_TABS, TAB_IDS, bandTabs, deviceTabs, isTab, navCategories, navTabs, placeOf, shownCategories, shownTab, shownTabs, tabShown } from './registry'
import { CATEGORY_TABS } from './tab-meta'
import { type EngineCaps, engineCaps, notApplicable } from './scope'
import type { Discovery } from '@/rpc/discovery'

const tabs = categories().flatMap((category) => [...category.tabs])
const ids = tabs.map((tab) => tab.id)

// Each case sets every tab's `visible` itself: a real one (`hasLocal()`) reads the container, which node has not.
const original = new Map(tabs.map((tab) => [tab, tab.visible]))
const hide = (...hidden: string[]) => {
  for (const tab of tabs) tab.visible = () => !hidden.includes(tab.id)
}
afterEach(() => {
  for (const [tab, visible] of original) tab.visible = visible
})

test('tab ids are unique across categories, and TAB_IDS lists them in column order', () => {
  expect(new Set(ids).size).toBe(ids.length)
  expect(ids).toEqual([...TAB_IDS])
  expect(categories().map((c) => ({ id: c.id, tabs: c.tabs.map((t) => [t.id, t.visible]) }))).toEqual(
    CATEGORY_TABS.map((c) => ({ id: c.id, tabs: c.tabs.map((t) => [t.id, t.visible]) })),
  )
})

test('188: sixteen categories in column order (#3 Prompt after Agent, Compute after Network, 210 Sharing after Compute, 225 Security after Sharing, 255 Integrations after Channels, 216 Plugins last), each with 1 to 7 tabs', () => {
  expect(categories().map((category) => category.id)).toEqual(['general', 'models', 'agent', 'prompt', 'learning', 'voice', 'meetings', 'calendar', 'network', 'compute', 'sharing', 'security', 'channels', 'integrations', 'tools', 'plugins'])
  for (const category of categories()) {
    expect(category.tabs.length).toBeGreaterThanOrEqual(1)
    expect(category.tabs.length).toBeLessThanOrEqual(7)
  }
})

test('225 + 221 §8 + 232: Security holds Vault (at `vault`, twelve vault methods), Secrets (at `external-secrets`; `secrets` still redirects to the page), then Environments (at `environment-settings`; `environments` redirects to Vault)', () => {
  const security = categories().find((category) => category.id === 'security')!
  expect(security.tabs.map((tab) => [tab.id, tab.label])).toEqual([
    ['vault', 'Vault'],
    ['external-secrets', 'Secrets'],
    ['environment-settings', 'Environments'],
  ])
  expect(security.tabs[0].required?.methods).toHaveLength(12)
  expect(security.tabs[0].required?.methods).toContain('vault_unseal_requests')
  expect(isTab('secrets')).toBe(false)
  expect(isTab('environments')).toBe(false)
  expect(security.tabs.find((tab) => tab.id === 'external-secrets')?.required?.methods).toEqual(['get_external_settings', 'set_external_setting'])
})

test('every old id redirects to a tab and is no tab itself', () => {
  for (const [old, to] of Object.entries(MOVED_TABS)) {
    expect(isTab(to), `${old} → ${to}`).toBe(true)
    expect(isTab(old), old).toBe(false)
  }
})

test('Sky 2026-11-11: Tools opens on MCP (the servers theuth uses, at `tools`), then 206 Builtins; Serve over MCP keeps `mcp`; 209 Browser last', () => {
  const tools = categories().find((category) => category.id === 'tools')
  expect(tools?.tabs.map((tab) => [tab.id, tab.label])).toEqual([
    ['categories', 'Categories'],
    ['tools', 'MCP'],
    ['builtins', 'Builtins'],
    ['search', 'Web search'],
    ['mcp', 'Serve over MCP'],
    ['computer', 'Computer use'],
    ['browser', 'Browser'],
  ])
})

test('Prompt holds Prompts and System, and System declares the prompt section methods', () => {
  const prompt = categories().find((category) => category.id === 'prompt')!
  expect(prompt.tabs.map((tab) => [tab.id, tab.label])).toEqual([
    ['prompts', 'Prompts'],
    ['system', 'System'],
  ])
  const system = prompt.tabs.find((tab) => tab.id === 'system')!
  expect(system.required?.methods).toEqual([
    'list_prompt_sections',
    'set_prompt_section',
    'set_prompt_section_enabled',
    'reset_prompt_section',
  ])
})

test('216: Plugins is one tab, at `plugins`, needing the plugins methods and the `plugins.ui` topic', () => {
  const plugins = categories().find((category) => category.id === 'plugins')!
  expect(plugins.tabs.map((tab) => [tab.id, tab.label])).toEqual([['plugins', 'Plugins']])
  expect(plugins.tabs[0].required?.methods).toContain('plugin_approve')
  expect(plugins.tabs[0].required?.topics).toEqual(['plugins.ui@1'])
})

test('Agent holds the seven agent tabs without external-secrets (moved to Security)', () => {
  const agent = categories().find((category) => category.id === 'agent')!
  expect(agent.tabs.map((tab) => [tab.id, tab.label])).toEqual([
    ['loop', 'Loop'],
    ['memory', 'Context'],
    ['approvals', 'Approvals'],
    ['advisor', 'Advisor'],
    ['autoresearch', 'Autoresearch'],
    ['harnesses', 'Harnesses'],
    ['profiles', 'Profiles'],
  ])
})

test('S4: with every tab shown, every category is listed and every tab lands on itself', () => {
  hide()
  expect(shownCategories()).toEqual(categories())
  for (const id of ids) expect(shownTab(id)).toBe(id)
})

test('S4: a hidden tab leaves its band and lands on its category’s first shown tab (or Appearance when its category is empty)', () => {
  hide('machine', 'messaging', 'vms')
  const network = categories().find((category) => category.id === 'network')
  expect(network && shownTabs(network).map((tab) => tab.id)).toEqual(['mesh', 'devices'])
  expect(shownTab('machine')).toBe('mesh')
  expect(shownTab('messaging')).toBe('mesh')
  expect(shownTab('vms')).toBe('cloud-nodes')
  hide('vms', 'cloud-nodes', 'nodes', 'updates')
  expect(shownTab('vms')).toBe('appearance')
  expect(shownTab('contacts')).toBe('contacts')
})

test('213: Sharing holds the shared items in contract order; Network keeps the switches; Compute holds Sandbox VMs, Cloud nodes, Nodes and Updates', () => {
  const tabsOf = (id: string) => categories().find((category) => category.id === id)?.tabs.map((tab) => [tab.id, tab.label])
  expect(tabsOf('sharing')).toEqual([
    ['shared', 'Overview'],
    ['contacts', 'Contacts'],
    ['shared-chats', 'Chats and agents'],
    ['shared-notes', 'Notes and notebooks'],
    ['sharing', 'Public shares'],
    ['domains', 'Domains'],
    ['events', 'Events'],
  ])
  expect(tabsOf('network')?.map(([id]) => id)).toEqual(['machine', 'mesh', 'devices', 'messaging'])
  expect(tabsOf('network')?.find(([id]) => id === 'mesh')?.[1]).toBe('Mesh')
  expect(tabsOf('compute')).toEqual([
    ['vms', 'Sandbox VMs'],
    ['cloud-nodes', 'Cloud nodes'],
    ['nodes', 'Nodes'],
    ['updates', 'Updates'],
  ])
})

test('231: Sharing › Events declares the events_* methods', () => {
  const sharing = categories().find((category) => category.id === 'sharing')!
  const events = sharing.tabs.find((tab) => tab.id === 'events')!
  expect(events.label).toBe('Events')
  expect(events.required?.methods).toEqual([
    'events_dry_run',
    'events_endpoint_approve',
    'events_endpoint_set_enabled',
    'events_list',
    'events_log',
    'events_receiver_enable',
    'events_receiver_status',
    'events_replay',
    'events_secret_reveal',
  ])
})

test('213: an engine without sharing_list hides Overview and Notes; Contacts leads Sharing', () => {
  hide()
  const sharing = categories().find((category) => category.id === 'sharing')!
  const methods = [...new Set(sharing.tabs.flatMap((tab) => tab.required?.methods ?? []))]
  const engine = (without: string[]): Discovery => ({
    phase: 'ready',
    capabilities: null,
    unavailable: new Set(),
    document: { methods: methods.filter((m) => !without.includes(m)).map((name) => ({ name, params: [], result: { schema: {} } })), 'x-theuth': { events: [], subscriptions: [] } } as never,
  })
  expect(shownTabs(sharing, engine([])).map((tab) => tab.id)).toEqual(['shared', 'contacts', 'shared-chats', 'shared-notes', 'sharing', 'domains', 'events'])
  const old = engine(['sharing_list', 'sharing_revoke'])
  expect(shownTabs(sharing, old).map((tab) => tab.id)).toEqual(['contacts', 'shared-chats', 'sharing', 'domains', 'events'])
  expect(shownTab('shared', old)).toBe('contacts')
})

test('S4: a category with no shown tab leaves the column, and its tabs land on Appearance', () => {
  hide('signal', 'slack', 'telegram', 'whatsapp', 'imessage', 'mail')
  expect(shownCategories().map((category) => category.id)).not.toContain('channels')
  expect(shownCategories()).toHaveLength(categories().length - 1)
  expect(shownTab('slack')).toBe('appearance')
})

// Per-machine Settings piece 1: the picker and "Set on all machines" read these; a new tab must say where it lives.
test('ratchet: every tab declares a scope, copyable, and only a machine tab copies; a machine tab that does not says why', () => {
  for (const tab of tabs) {
    expect(['machine', 'everywhere', 'hub', 'device'], tab.id).toContain(tab.scope)
    expect(typeof tab.copyable, tab.id).toBe('boolean')
    if (tab.copyable) expect(tab.scope, tab.id).toBe('machine')
    if (tab.scope === 'machine' && !tab.copyable) expect(tab.copyNote, tab.id).toBeTruthy()
    for (const need of tab.needs ?? []) expect(['display', 'user', 'mic'], tab.id).toContain(need)
  }
})

test('the scope of every tab, as the settings recon placed it', () => {
  const by = (scope: string, copyable?: boolean) => tabs.filter((t) => t.scope === scope && (copyable === undefined || t.copyable === copyable)).map((t) => t.id)
  expect(by('device')).toEqual(['appearance', 'shortcuts', 'notifications'])
  expect(by('everywhere')).toEqual(['widgets', 'prompts', 'mesh', 'devices', 'cloud-nodes', 'nodes', 'updates', 'shared', 'contacts', 'shared-chats', 'shared-notes', 'sharing', 'domains', 'tools', 'browser'])
  expect(by('hub')).toEqual(['dreaming', 'double', 'signal', 'slack', 'telegram', 'whatsapp', 'imessage'])
  expect(by('machine', true)).toEqual(['models', 'helpers', 'providers', 'loop', 'memory', 'approvals', 'advisor', 'autoresearch', 'system', 'voice-dictionary', 'templates', 'briefs', 'categories', 'builtins', 'search', 'plugins'])
  expect(by('machine', false)).toEqual(['app', 'harnesses', 'profiles', 'decision', 'voice', 'dictation', 'voice-key', 'voice-history', 'meetings', 'detection', 'live', 'speakers', 'calendar', 'upcoming', 'machine', 'messaging', 'vms', 'events', 'vault', 'external-secrets', 'environment-settings', 'mail', 'microsoft-365', 'mcp', 'computer'])
})

test('notApplicable: a headless engine dims the mic, display and user tabs only; the desktop daemon dims none', () => {
  const na = (caps: EngineCaps) => tabs.filter((t) => notApplicable(t, caps)).map((t) => t.id)
  expect(na({ display: false, user: false, mic: false })).toEqual(['voice', 'dictation', 'meetings', 'detection', 'live', 'computer'])
  expect(notApplicable(placeOf('voice')!.tab, { display: false, user: false, mic: false })).toEqual(['mic', 'user'])
  // A remote engine whose mic list came back empty: only the mic is known missing.
  expect(na(engineCaps({ local: false, inputDevices: [] }))).toEqual(['voice'])
  expect(na(engineCaps({ local: false }))).toEqual([])
  expect(na(engineCaps({ local: true, inputDevices: [] }))).toEqual([])
  // 227: the picked machine's `engine_caps` wins, even over `local`: a headless node dims the same tabs.
  const headless = { display: false, mic: false, interactive_user: false }
  expect(na(engineCaps({ local: true, host: headless }))).toEqual(['voice', 'dictation', 'meetings', 'detection', 'live', 'computer'])
  expect(na(engineCaps({ local: false, host: { display: true, mic: true, interactive_user: true } }))).toEqual([])
})

test('the nav: device tabs leave General for the "This <device>" group, whose band is the group; nothing else moves', () => {
  hide()
  expect(deviceTabs().map((t) => t.id)).toEqual(['appearance', 'shortcuts', 'notifications'])
  expect(navTabs(categories()[0]!).map((t) => t.id)).toEqual(['app', 'widgets'])
  expect(navCategories()).toEqual(categories())
  expect(bandTabs(placeOf('shortcuts')!).map((t) => t.id)).toEqual(['appearance', 'shortcuts', 'notifications'])
  expect(bandTabs(placeOf('app')!).map((t) => t.id)).toEqual(['app', 'widgets'])
  expect(navTabs(categories()[1]!).map((t) => t.id)).toEqual(['models', 'helpers', 'providers'])
  hide('app', 'widgets')
  expect(navCategories().map((c) => c.id)).not.toContain('general')
  expect(deviceTabs().map((t) => t.id)).toEqual(['appearance', 'shortcuts', 'notifications'])
})

test('42 §8.3: Notifications is a mobile-only device tab (hidden on desktop/web, visible on iOS and Android)', () => {
  const notif = placeOf('notifications')!
  expect(notif.category.id).toBe('general')
  expect(notif.tab.scope).toBe('device')
  expect(notif.tab.copyable).toBe(false)
  // Default test environment (web): hidden.
  expect(notif.tab.visible?.()).toBe(false)

  vi.stubGlobal('window', { __TAURI_INTERNALS__: {} })
  try {
    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_4 like Mac OS X) Mobile/15E148', maxTouchPoints: 5 })
    expect(notif.tab.visible?.()).toBe(true)

    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/130.0.0.0 Mobile Safari/537.36', maxTouchPoints: 5 })
    expect(notif.tab.visible?.()).toBe(true)

    vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 0 })
    expect(notif.tab.visible?.()).toBe(false)
  } finally {
    vi.unstubAllGlobals()
  }
})

function discoveryWith(methods: readonly string[], topics: readonly string[] = [], phase: Discovery['phase'] = 'ready'): Discovery {
  const allMethods = topics.length > 0 ? [...new Set([...methods, 'subscribe_topics', 'unsubscribe_topics'])] : [...methods]
  return {
    phase,
    capabilities: null,
    unavailable: new Set(),
    document:
      phase === 'ready'
        ? ({
            methods: allMethods.map((name) => ({ name, params: [], result: { schema: {} } })),
            'x-theuth': {
              events: topics.map((key) => {
                const [topic, version] = key.split('@')
                return { topic, version: Number(version) }
              }),
              subscriptions: topics.length > 0 ? [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }] : [],
            },
          } as never)
        : null,
  }
}

test('Network and Compute: hub discovery shows all tabs without a desktop-local gate; iOS-LOCAL shows only devices and hides Compute', () => {
  // Runs against the real registry (no `hide()`), verifying no desktop-local `visible` gate remains on Network or Compute tabs.
  const network = categories().find((category) => category.id === 'network')!
  const compute = categories().find((category) => category.id === 'compute')!
  const hubMethods = [...new Set([...network.tabs, ...compute.tabs].flatMap((tab) => tab.required?.methods ?? []))]
  const hubTopics = [...new Set([...network.tabs, ...compute.tabs].flatMap((tab) => tab.required?.topics ?? []))]
  const hubDiscovery = discoveryWith(hubMethods, hubTopics)
  const iosLocalDiscovery = discoveryWith([])

  expect(shownTabs(network, hubDiscovery).map((tab) => tab.id)).toEqual(['machine', 'mesh', 'devices', 'messaging'])
  expect(shownTabs(compute, hubDiscovery).map((tab) => tab.id)).toEqual(['vms', 'cloud-nodes', 'nodes', 'updates'])
  expect(shownTabs(network, iosLocalDiscovery).map((tab) => tab.id)).toEqual(['devices'])
  expect(shownTabs(compute, iosLocalDiscovery)).toEqual([])
  expect(shownTab('machine', iosLocalDiscovery)).toBe('devices')
  expect(shownTab('vms', iosLocalDiscovery)).toBe('appearance')
  expect(shownTab('cloud-nodes', iosLocalDiscovery)).toBe('appearance')
})

test('Network and Compute paired-hub discovery: shows hub-supported Network and Compute tabs (and while connecting), leaves other categories and device tabs on active discovery', () => {
  const network = categories().find((category) => category.id === 'network')!
  const compute = categories().find((category) => category.id === 'compute')!
  const sharing = categories().find((category) => category.id === 'sharing')!
  const hubMethods = [...new Set([...network.tabs, ...compute.tabs, ...sharing.tabs].flatMap((tab) => tab.required?.methods ?? []))]
  const hubTopics = [...new Set([...network.tabs, ...compute.tabs, ...sharing.tabs].flatMap((tab) => tab.required?.topics ?? []))]
  const hubDiscovery = discoveryWith(hubMethods, hubTopics)
  const hubWithoutVms = discoveryWith(hubMethods.filter((m) => !m.startsWith('sandbox')), hubTopics)
  const hubWithoutVmsOrCloud = discoveryWith(
    hubMethods.filter((m) => !m.startsWith('sandbox') && !m.startsWith('cloud_')),
    hubTopics.filter((t) => !t.startsWith('cloudnodes.')),
  )
  // `mesh_status` is the Nodes and Updates tabs' and Sandbox VMs'; without it and the node/update calls nothing of Compute works.
  const hubWithoutCompute = discoveryWith(
    hubMethods.filter((m) => !m.startsWith('sandbox') && !m.startsWith('cloud_') && !['mesh_status', 'node_update_status_all', 'mesh_confirm_peer'].includes(m)),
    hubTopics.filter((t) => !t.startsWith('cloudnodes.')),
  )
  const hubConnecting = discoveryWith([], [], 'connecting')
  const hubDiscovering = discoveryWith([], [], 'discovering')
  const hubFailed = discoveryWith([], [], 'failed')
  const iosLocalDiscovery = discoveryWith([])

  // Paired phone with active = LOCAL and ready hub: all 4 Network tabs and Compute (Sandbox VMs, Cloud nodes, Nodes, Updates) show; Sharing stays filtered on active discovery.
  expect(navTabs(network, iosLocalDiscovery, hubDiscovery).map((t) => t.id)).toEqual(['machine', 'mesh', 'devices', 'messaging'])
  expect(bandTabs(placeOf('machine')!, iosLocalDiscovery, hubDiscovery).map((t) => t.id)).toEqual(['machine', 'mesh', 'devices', 'messaging'])
  expect(navTabs(compute, iosLocalDiscovery, hubDiscovery).map((t) => t.id)).toEqual(['vms', 'cloud-nodes', 'nodes', 'updates'])
  expect(bandTabs(placeOf('vms')!, iosLocalDiscovery, hubDiscovery).map((t) => t.id)).toEqual(['vms', 'cloud-nodes', 'nodes', 'updates'])
  expect(bandTabs(placeOf('updates')!, iosLocalDiscovery, hubDiscovery).map((t) => t.id)).toEqual(['vms', 'cloud-nodes', 'nodes', 'updates'])
  expect(navCategories(iosLocalDiscovery, hubDiscovery).map((c) => c.id)).toContain('compute')
  expect(navTabs(sharing, iosLocalDiscovery, hubDiscovery)).toEqual([])
  expect(deviceTabs(iosLocalDiscovery).map((t) => t.id)).toEqual(['appearance', 'shortcuts'])

  // Hub without sandbox_* keeps Compute visible for Cloud nodes, Nodes and Updates; a hub without sandbox_*, cloud_* or
  // the mesh's node and update calls hides Compute while showing what Network it can.
  expect(navTabs(network, iosLocalDiscovery, hubWithoutVms).map((t) => t.id)).toEqual(['machine', 'mesh', 'devices', 'messaging'])
  expect(navTabs(compute, iosLocalDiscovery, hubWithoutVms).map((t) => t.id)).toEqual(['cloud-nodes', 'nodes', 'updates'])
  expect(navCategories(iosLocalDiscovery, hubWithoutVms).map((c) => c.id)).toContain('compute')
  expect(navTabs(compute, iosLocalDiscovery, hubWithoutVmsOrCloud).map((t) => t.id)).toEqual(['nodes', 'updates'])
  expect(navTabs(compute, iosLocalDiscovery, hubWithoutCompute)).toEqual([])
  expect(navCategories(iosLocalDiscovery, hubWithoutCompute).map((c) => c.id)).not.toContain('compute')

  // While hub discovery is connecting or discovering, keep Network and Compute tabs visible so the body can show loading.
  expect(navTabs(network, iosLocalDiscovery, hubConnecting).map((t) => t.id)).toEqual(['machine', 'mesh', 'devices', 'messaging'])
  expect(navTabs(network, iosLocalDiscovery, hubDiscovering).map((t) => t.id)).toEqual(['machine', 'mesh', 'devices', 'messaging'])
  expect(navTabs(compute, iosLocalDiscovery, hubConnecting).map((t) => t.id)).toEqual(['vms', 'cloud-nodes', 'nodes', 'updates'])
  expect(navTabs(compute, iosLocalDiscovery, hubDiscovering).map((t) => t.id)).toEqual(['vms', 'cloud-nodes', 'nodes', 'updates'])
  expect(tabShown(sharing, sharing.tabs[0]!, iosLocalDiscovery, hubConnecting)).toBe(false)

  // Failed hub discovery falls back to active discovery (devices only on iOS-LOCAL; Compute hidden).
  expect(navTabs(network, iosLocalDiscovery, hubFailed).map((t) => t.id)).toEqual(['devices'])
  expect(navTabs(compute, iosLocalDiscovery, hubFailed)).toEqual([])
})
