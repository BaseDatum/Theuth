import { isRedirect } from '@tanstack/react-router'
import { afterEach, expect, test, vi } from 'vitest'
// The registry imports every tab component; some stores read `localStorage` at import; no DOM in the runner.
vi.hoisted(() => {
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => undefined })
})
import { Route as SettingsEnvDetailRoute } from '@/routes/settings.environments.$name'
import { Route as ToolsRoute } from '@/routes/tools'
import { CATEGORY_TABS } from './tab-meta'
import { routeTarget } from './route-target'

const tabs = CATEGORY_TABS.flatMap((category) => [...category.tabs])
const original = new Map(tabs.map((tab) => [tab, tab.visible]))
/** Every tab shown but `hidden`: a real `visible` (`hasLocal()`) reads the container, which node has not. */
const hide = (...hidden: string[]) => {
  for (const tab of tabs) tab.visible = () => !hidden.includes(tab.id)
}
afterEach(() => {
  for (const [tab, visible] of original) tab.visible = visible
})

test('a shown tab renders, whatever the search', () => {
  hide()
  expect(routeTarget('contacts', {})).toEqual({ kind: 'render' })
  expect(routeTarget('memory', { focus: 'spend' })).toEqual({ kind: 'render' })
  expect(routeTarget('messaging', { session: 's1' })).toEqual({ kind: 'render' })
  expect(routeTarget('tools', { session: 's1' })).toEqual({ kind: 'render' })
})

test('213: the Sharing hub tabs render; Contacts keeps its id and its access focus after moving out of Network', () => {
  hide()
  for (const tab of ['shared', 'shared-chats', 'shared-notes', 'sharing', 'domains', 'events']) expect(routeTarget(tab, {})).toEqual({ kind: 'render' })
  expect(routeTarget('contacts', { focus: 'access:bob' })).toEqual({ kind: 'render' })
})

test('1: tabs that became pages leave Settings, keeping a legacy session', () => {
  hide()
  expect(routeTarget('skills', { session: 's1', focus: 'x' })).toEqual({ kind: 'page', to: '/skills', search: { session: 's1' } })
  expect(routeTarget('secrets', {})).toEqual({ kind: 'page', to: '/secrets', search: {} })
  expect(routeTarget('environments', {})).toEqual({ kind: 'page', to: '/vault/environments', search: {} })
  expect(routeTarget('environments', { session: 's1' })).toEqual({ kind: 'page', to: '/vault/environments', search: { session: 's1' } })
  expect(routeTarget('schedules', {})).toEqual({ kind: 'page', to: '/routines', search: {} })
})

test('legacy /settings/environments/$name redirects (replace) to /vault/environments/$name', () => {
  let caught: unknown
  try {
    SettingsEnvDetailRoute.options.beforeLoad!({ params: { name: 'prod-aws' } } as never)
  } catch (e) {
    caught = e
  }
  expect(isRedirect(caught)).toBe(true)
  expect((caught as { options: unknown }).options).toMatchObject({
    to: '/vault/environments/$name',
    params: { name: 'prod-aws' },
    replace: true,
  })
})

/** Where `/tools?<raw>` sends the router: the redirect its `beforeLoad` throws for the validated search. */
function toolsLanding(raw: Record<string, unknown>) {
  const search = (ToolsRoute.options.validateSearch as (s: Record<string, unknown>) => { session?: string })(raw)
  try {
    ToolsRoute.options.beforeLoad!({ search } as never)
  } catch (e) {
    if (isRedirect(e)) return e.options
    throw e
  }
  throw new Error('/tools did not redirect')
}

test('Sky 2026-11-11: /tools?session=x lands on Settings › Tools › MCP with session=x, which renders there', () => {
  hide()
  const landing = toolsLanding({ session: 'x', focus: 'y' })
  expect(landing).toMatchObject({ to: '/settings/$tab', params: { tab: 'tools' }, replace: true })
  expect(landing.search).toEqual({ session: 'x' })
  expect(routeTarget('tools', { session: 'x' })).toEqual({ kind: 'render' })
  expect(toolsLanding({}).search).toEqual({})
})

test('2: an old communication link that names a chat opens that chat’s Messaging sheet, with its peer request', () => {
  hide()
  expect(routeTarget('communication', { session: 's1' })).toEqual({ kind: 'chat', session: 's1', search: { messaging: '1' } })
  expect(routeTarget('communication', { session: 's1', peer: 'm9' })).toEqual({ kind: 'chat', session: 's1', search: { messaging: '1', peer: 'm9' } })
})

test('3: old ids land on the tab that holds their settings, keeping focus; without a chat, communication is Messaging', () => {
  hide()
  expect(routeTarget('communication', { peer: 'm9' })).toEqual({ kind: 'tab', tab: 'messaging', search: {} })
  expect(routeTarget('general', {})).toEqual({ kind: 'tab', tab: 'appearance', search: {} })
  expect(routeTarget('machines', {})).toEqual({ kind: 'tab', tab: 'nodes', search: {} })
  expect(routeTarget('network', { focus: 'f' })).toEqual({ kind: 'tab', tab: 'machine', search: { focus: 'f' } })
  expect(routeTarget('labs', {})).toEqual({ kind: 'tab', tab: 'decision', search: {} })
})

test('3 + S4: an old id whose new tab is hidden lands on the next shown tab of that category', () => {
  hide('machine')
  expect(routeTarget('network', {})).toEqual({ kind: 'tab', tab: 'mesh', search: {} })
})

test('4: an unknown id lands on Appearance; prototype keys are unknown too', () => {
  hide()
  expect(routeTarget('nonsense', {})).toEqual({ kind: 'tab', tab: 'appearance', search: {} })
  expect(routeTarget('constructor', {})).toEqual({ kind: 'tab', tab: 'appearance', search: {} })
  expect(routeTarget('__proto__', { focus: 'f' })).toEqual({ kind: 'tab', tab: 'appearance', search: { focus: 'f' } })
})

test('S4: a hidden tab lands on its category’s first shown tab, else Appearance', () => {
  hide('messaging', 'machine')
  expect(routeTarget('messaging', {})).toEqual({ kind: 'tab', tab: 'mesh', search: {} })
  hide('vms')
  expect(routeTarget('vms', {})).toEqual({ kind: 'tab', tab: 'cloud-nodes', search: {} })
  hide('vms', 'cloud-nodes', 'nodes', 'updates')
  expect(routeTarget('vms', {})).toEqual({ kind: 'tab', tab: 'appearance', search: {} })
  hide('signal', 'slack', 'telegram', 'whatsapp', 'imessage', 'mail')
  expect(routeTarget('telegram', {})).toEqual({ kind: 'tab', tab: 'appearance', search: {} })
})

test('Network and Compute tabs have no desktop-local visible gate: routeTarget without discovery renders them, Security › Secrets keeps external-secrets, and aliases network/machines', () => {
  // Runs against the real registry (no `hide()`), matching `beforeLoad` in `routes/settings.$tab.tsx` even on non-desktop clients.
  expect(routeTarget('machine', {})).toEqual({ kind: 'render' })
  expect(routeTarget('mesh', {})).toEqual({ kind: 'render' })
  expect(routeTarget('machines', {})).toEqual({ kind: 'tab', tab: 'nodes', search: {} })
  expect(routeTarget('nodes', {})).toEqual({ kind: 'render' })
  expect(routeTarget('updates', {})).toEqual({ kind: 'render' })
  expect(routeTarget('messaging', {})).toEqual({ kind: 'render' })
  expect(routeTarget('vms', {})).toEqual({ kind: 'render' })
  expect(routeTarget('cloud-nodes', {})).toEqual({ kind: 'render' })
  expect(routeTarget('cloud-nodes', { progress: 'alpha-cloud' })).toEqual({ kind: 'render' })
  expect(routeTarget('mesh', { progress: 'alpha-cloud' })).toEqual({ kind: 'tab', tab: 'cloud-nodes', search: { progress: 'alpha-cloud' } })
  expect(routeTarget('machines', { progress: 'alpha-cloud' })).toEqual({ kind: 'tab', tab: 'cloud-nodes', search: { progress: 'alpha-cloud' } })
  expect(routeTarget('devices', {})).toEqual({ kind: 'render' })
  expect(routeTarget('external-secrets', {})).toEqual({ kind: 'render' })
  expect(routeTarget('environment-settings', {})).toEqual({ kind: 'render' })
  expect(routeTarget('network', {})).toEqual({ kind: 'tab', tab: 'machine', search: {} })
})

test('2026-12-17: the Mesh tab’s machine list and Updates moved to Compute › Nodes and Updates; old section links follow, the Mesh tab still renders', () => {
  hide()
  expect(routeTarget('mesh', {})).toEqual({ kind: 'render' })
  expect(routeTarget('mesh', { focus: 'updates' })).toEqual({ kind: 'tab', tab: 'updates', search: {} })
  expect(routeTarget('mesh', { focus: 'machines' })).toEqual({ kind: 'tab', tab: 'nodes', search: {} })
  expect(routeTarget('mesh', { focus: 'nodes' })).toEqual({ kind: 'tab', tab: 'nodes', search: {} })
  expect(routeTarget('mesh', { focus: 'constructor' })).toEqual({ kind: 'render' })
  expect(routeTarget('machines', { focus: 'f' })).toEqual({ kind: 'tab', tab: 'nodes', search: { focus: 'f' } })
  // A hidden Nodes tab gives way to the next shown Compute tab, as every moved id does.
  hide('nodes')
  expect(routeTarget('mesh', { focus: 'machines' })).toEqual({ kind: 'tab', tab: 'vms', search: {} })
})
