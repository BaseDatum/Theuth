// 240 §6.1: `WindowViewCard` receipt parsing unit tests across all platform window ID grammars.

import { describe, expect, test } from 'vitest'
import type { Entry } from '@/store/sessions'
import { splitEnginePrefix, windowCall } from './WindowViewCard'

type Tool = Extract<Entry, { kind: 'tool' }>

const tool = (over: Partial<Tool>): Tool => ({
  id: 'e1',
  kind: 'tool',
  callId: 'c1',
  name: 'show_window',
  args: {},
  pending: false,
  child: false,
  ...over,
})

const result = (output: string, isError = false) => ({ output, isError, files: [] })

describe('windowCall receipt parser (§3.1, §4.1)', () => {
  test('parses local macOS receipt with app and interactive query params', () => {
    const out =
      'window view opened · Untitled.txt · tile window:w-42?app=TextEdit&interactive=true\nStreaming live window.'
    expect(windowCall(tool({ result: result(out) }))).toEqual({
      title: 'Untitled.txt',
      windowId: 'w-42',
      app: 'TextEdit',
      interactive: true,
    })
  })

  test('parses remote Windows receipt with urlencoded engine, app, and view-only interactive=false', () => {
    const out =
      'window view opened · Budget%202026 - Notepad · tile window:hwnd-1a04f2?engine=p50&app=Notepad%2B%2B&interactive=false'
    expect(windowCall(tool({ result: result(out) }))).toEqual({
      title: 'Budget%202026 - Notepad',
      windowId: 'hwnd-1a04f2',
      app: 'Notepad++',
      engine: 'p50',
      interactive: false,
    })
  })

  test('parses Linux X11 and Wayland (wl-12 / wl-pick) receipts and engine-prefixed window IDs', () => {
    const x11 = 'window view opened · Terminal · tile window:lab:x11-2400007?app=xfce4-terminal'
    expect(windowCall(tool({ result: result(x11) }))).toEqual({
      title: 'Terminal',
      windowId: 'x11-2400007',
      app: 'xfce4-terminal',
      engine: 'lab',
      interactive: true,
    })

    const wlPick = 'window view opened · Pick a window · tile window:wl-pick'
    expect(windowCall(tool({ result: result(wlPick) }))).toEqual({
      title: 'Pick a window',
      windowId: 'wl-pick',
      app: '',
      interactive: true,
    })
  })

  test('falls back to tool arguments while pending, failed, or malformed', () => {
    expect(
      windowCall(
        tool({
          pending: true,
          args: { app: 'TextEdit', title: 'Draft.txt', engine: 'studio', interactive: false },
        }),
      ),
    ).toEqual({
      title: 'Draft.txt',
      windowId: null,
      app: 'TextEdit',
      engine: 'studio',
      interactive: false,
    })

    expect(
      windowCall(
        tool({
          args: { window_id: 'w-99', app: 'Theuth' },
          result: result("refused: cannot open theuth's own window in a pane", true),
        }),
      ),
    ).toEqual({
      title: 'Theuth',
      windowId: null,
      app: 'Theuth',
      interactive: true,
    })
  })

  test('matches Rust split_engine_prefix so Wayland IDs with colons are not split as engine prefixes', () => {
    expect(splitEnginePrefix('wl-app:123')).toEqual({ windowId: 'wl-app:123' })
    expect(splitEnginePrefix('wl-kwin:abc:42')).toEqual({ windowId: 'wl-kwin:abc:42' })
    expect(splitEnginePrefix('lab:wl-app:123')).toEqual({ engine: 'lab', windowId: 'wl-app:123' })
    expect(splitEnginePrefix('mac:w-42')).toEqual({ engine: 'mac', windowId: 'w-42' })
    expect(splitEnginePrefix('p50:hwnd-1a04f2')).toEqual({ engine: 'p50', windowId: 'hwnd-1a04f2' })
    expect(splitEnginePrefix('lab:x11-2400007')).toEqual({ engine: 'lab', windowId: 'x11-2400007' })
    expect(splitEnginePrefix('desk:wl-pick')).toEqual({ engine: 'desk', windowId: 'wl-pick' })
    expect(splitEnginePrefix(':w-42')).toEqual({ windowId: ':w-42' })
    expect(splitEnginePrefix('foo:bar-123')).toEqual({ windowId: 'foo:bar-123' })

    const localColonWl = 'window view opened · Editor · tile window:wl-app:123?app=gedit&interactive=true'
    expect(windowCall(tool({ result: result(localColonWl) }))).toEqual({
      title: 'Editor',
      windowId: 'wl-app:123',
      app: 'gedit',
      interactive: true,
    })

    const remoteColonWl = 'window view opened · Editor · tile window:lab:wl-app:123?app=gedit'
    expect(windowCall(tool({ result: result(remoteColonWl) }))).toEqual({
      title: 'Editor',
      windowId: 'wl-app:123',
      app: 'gedit',
      engine: 'lab',
      interactive: true,
    })

    const explicitEngineOverride = 'window view opened · Term · tile window:lab:w-42?engine=studio&app=Terminal'
    expect(windowCall(tool({ result: result(explicitEngineOverride) }))).toEqual({
      title: 'Term',
      windowId: 'w-42',
      app: 'Terminal',
      engine: 'studio',
      interactive: true,
    })
  })
})
