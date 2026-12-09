// Test-only: engine-shaped profile data and DOM drivers shared by the Profiles tests. Import `@/components/settings/test-dom` FIRST in the test file.
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactElement } from 'react'
import { createRoot } from 'react-dom/client'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import type { BuiltinCategory, ProfileSummary, SkillMeta } from '@/rpc/bindings/method.agent.output'

/** A realistic slice of the engine's canonical groups, in the order `list_builtins` returns them. */
export const GROUP_IDS = ['files', 'shell', 'web', 'browser', 'knowledge', 'subagents'] as const

export const INSTALLED_SKILLS = ['rust', 'k8s', 'writing']

export function summary(name: string, over: Partial<ProfileSummary> & { states?: Partial<Record<(typeof GROUP_IDS)[number], GroupState>> } = {}): ProfileSummary {
  const { states, ...rest } = over
  return {
    name,
    builtin: false,
    description: null,
    groups: Object.fromEntries(GROUP_IDS.map((id) => [id, states?.[id] ?? 'off'])),
    mcp: [],
    skills: [],
    tools: [],
    prompt_sections: ['core.header'],
    measured_bytes: 42_000,
    token_size: 10_500,
    token_model: 'claude-sonnet-4',
    ...rest,
  }
}

export const builtinCategories = (): BuiltinCategory[] =>
  GROUP_IDS.map((id) => ({ id, label: `${id[0]!.toUpperCase()}${id.slice(1)} tools`, description: `The ${id} group`, tools: [] }))

export const skillMetas = (): SkillMeta[] => INSTALLED_SKILLS.map((name) => ({ name, description: '', always: false, path: `/s/${name}.md`, repo: null }))

const setValue = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!

/** Type into a controlled input the way a browser does. */
export async function type(input: HTMLInputElement, value: string): Promise<void> {
  await act(async () => {
    setValue.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
}

export async function click(el: Element): Promise<void> {
  await act(async () => (el as HTMLElement).click())
}

export async function key(el: Element, k: string): Promise<void> {
  await act(async () => {
    el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true }))
  })
}

export const byLabel = <T extends HTMLElement = HTMLElement>(root: ParentNode, label: string): T => {
  const el = root.querySelector<T>(`[aria-label="${label}"]`)
  if (!el) throw new Error(`no element labelled "${label}"`)
  return el
}

/** The radio of `group` that shows `state`. */
export const radio = (root: ParentNode, group: string, state: string): HTMLButtonElement => root.querySelector<HTMLButtonElement>(`[data-group="${group}"] [data-state="${state}"]`)!

export const buttonByText = (root: ParentNode, text: string): HTMLButtonElement | undefined => [...root.querySelectorAll('button')].find((b) => b.textContent?.trim() === text)

export interface Rendered {
  host: HTMLDivElement
  rerender(next: ReactElement): Promise<void>
  unmount(): Promise<void>
}

/** Mount `element` under a fresh QueryClient (no retries). */
export async function render(element: ReactElement): Promise<Rendered> {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc }, element)))
  return {
    host,
    async rerender(next: ReactElement) {
      await act(async () => root.render(createElement(QueryClientProvider, { client: qc }, next)))
    },
    async unmount() {
      await act(async () => root.unmount())
      host.remove()
    },
  }
}

/** The form control a visible `<label>` with exactly this text points at. */
export function field<T extends HTMLElement = HTMLInputElement>(root: ParentNode, text: string): T {
  const label = [...root.querySelectorAll('label')].find((l) => l.textContent?.trim() === text)
  const el = label?.htmlFor ? root.querySelector<T>(`[id="${label.htmlFor}"]`) : null
  if (!el) throw new Error(`no field labelled "${text}"`)
  return el
}
