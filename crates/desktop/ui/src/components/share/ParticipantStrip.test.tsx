import '../settings/test-dom'
import { act, createElement as h } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import * as Y from 'yjs'
import { Awareness } from 'y-protocols/awareness'
import { ParticipantStrip, useParticipants } from './ParticipantStrip'

let root: Root
let el: HTMLDivElement

beforeEach(() => {
  el = document.createElement('div')
  document.body.append(el)
  root = createRoot(el)
})

afterEach(() => {
  act(() => root.unmount())
  el.remove()
})

describe('ParticipantStrip render isolation', () => {
  it('does not re-render on cursor-only awareness changes (typing keystrokes)', async () => {
    const doc = new Y.Doc()
    const awareness = new Awareness(doc)
    awareness.setLocalState({ user: { name: 'Mac', color: '#1d5f82' }, cursor: { anchor: 0, head: 0 } })
    const provider = { doc, awareness } as never

    let renders = 0
    function Probe() {
      renders++
      const list = useParticipants(provider)
      return h('div', null, `${list.length}`, h(ParticipantStrip, { provider }))
    }

    await act(async () => {
      root.render(h(Probe))
    })
    const baseline = renders

    // Simulate 5 keystrokes updating cursor position without changing users
    await act(async () => {
      for (let i = 1; i <= 5; i++) {
        awareness.setLocalStateField('cursor', { anchor: i, head: i })
      }
      await Promise.resolve()
    })
    expect(renders).toBe(baseline)

    // Changing user name DOES update
    await act(async () => {
      awareness.setLocalStateField('user', { name: 'iPad', color: '#1d5f82' })
      await Promise.resolve()
    })
    expect(renders).toBe(baseline + 1)
    expect(el.textContent).toContain('iPad (you)')
  })
})
