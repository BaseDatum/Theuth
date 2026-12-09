import '@/components/settings/test-dom'
import { createElement, useState } from 'react'
import { afterEach, expect, test, vi } from 'vitest'
import type { GroupState } from '@/rpc/bindings/method.agent.input'
import { GroupStateControl } from './GroupStateControl'
import { click, key, radio, render, type Rendered } from './test-kit'

let mounted: Rendered | undefined
afterEach(async () => {
  await mounted?.unmount()
  mounted = undefined
})

function Harness({ onChange }: { onChange?: (s: GroupState) => void }) {
  const [value, setValue] = useState<GroupState>('on_request')
  return createElement(GroupStateControl, { group: 'web_search', value, onChange: (s) => (setValue(s), onChange?.(s)) })
}

test('is a radio group named after the group, each radio names group and state, exactly one checked', async () => {
  mounted = await render(createElement(Harness))
  const group = mounted.host.querySelector('[role=radiogroup]')!
  expect(group.getAttribute('aria-label')).toBe('Web search state')
  const radios = [...group.querySelectorAll('[role=radio]')]
  expect(radios.map((r) => r.getAttribute('aria-label'))).toEqual(['Web search: Included', 'Web search: On request', 'Web search: Off'])
  expect(radios.map((r) => r.getAttribute('aria-checked'))).toEqual(['false', 'true', 'false'])
  // One tab stop: only the checked radio is tabbable.
  expect(radios.map((r) => (r as HTMLElement).tabIndex)).toEqual([-1, 0, -1])
})

test('arrow keys move and select with wrap-around, Home/End jump, focus follows', async () => {
  const seen = vi.fn()
  mounted = await render(createElement(Harness, { onChange: seen }))
  const host = mounted.host
  await key(radio(host, 'web_search', 'on_request'), 'ArrowRight')
  expect(seen).toHaveBeenLastCalledWith('off')
  expect(document.activeElement).toBe(radio(host, 'web_search', 'off'))
  await key(radio(host, 'web_search', 'off'), 'ArrowRight')
  expect(seen).toHaveBeenLastCalledWith('included')
  await key(radio(host, 'web_search', 'included'), 'ArrowLeft')
  expect(seen).toHaveBeenLastCalledWith('off')
  await key(radio(host, 'web_search', 'off'), 'Home')
  expect(seen).toHaveBeenLastCalledWith('included')
  await key(radio(host, 'web_search', 'included'), 'End')
  expect(seen).toHaveBeenLastCalledWith('off')
  expect(radio(host, 'web_search', 'off').getAttribute('aria-checked')).toBe('true')
})

test('click selects; clicking the selected state is not a change; disabled blocks both', async () => {
  const seen = vi.fn()
  mounted = await render(createElement(Harness, { onChange: seen }))
  await click(radio(mounted.host, 'web_search', 'on_request'))
  expect(seen).not.toHaveBeenCalled()
  await click(radio(mounted.host, 'web_search', 'included'))
  expect(seen).toHaveBeenCalledWith('included')
  await mounted.rerender(createElement(GroupStateControl, { group: 'files', label: 'Files', value: 'off', onChange: seen, disabled: true }))
  expect(radio(mounted.host, 'files', 'included').disabled).toBe(true)
})

test('touch and width: segments are 44 px on a coarse pointer and share the row, so any width works', async () => {
  mounted = await render(createElement(Harness))
  const r = radio(mounted.host, 'web_search', 'off')
  expect(r.className).toContain('pointer-coarse:min-h-11')
  const group = mounted.host.querySelector('[role=radiogroup]')!
  expect(group.className).toContain('grid-cols-')
  expect(group.className).toContain('w-full')
})
