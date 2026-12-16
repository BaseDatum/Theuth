// 240 §6.1: `WindowViewCard` receipt parsing unit tests across all platform window ID grammars.

import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test, vi } from 'vitest'
import type { EnvironmentSummary } from '@/components/environments/types'
import { TooltipProvider } from '@/components/ui/tooltip'
import { queryKeys } from '@/lib/rpc'
import type { Entry } from '@/store/sessions'
import { MessageTool } from './MessageTool'
import { splitEnginePrefix, windowCall } from './WindowViewCard'

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children: ReactNode }) => children,
  useNavigate: () => vi.fn(),
}))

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

describe('MessageTool dispatch for show_pty and show_window', () => {
  const renderCard = (entry: Tool, session: string, envs: EnvironmentSummary[] = []) => {
    const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
    qc.setQueryData(queryKeys.environments, envs)
    return renderToStaticMarkup(
      createElement(
        QueryClientProvider,
        { client: qc },
        createElement(TooltipProvider, null, createElement(MessageTool, { tool: entry, session })),
      ),
    )
  }

  test('renders WindowViewCard for show_window tool calls', () => {
    const html = renderCard(
      tool({
        name: 'show_window',
        args: { app: 'TextEdit', title: 'Untitled.txt' },
        result: result(
          'window view opened · Untitled.txt · tile window:w-42?engine=studio&app=TextEdit&interactive=false',
        ),
      }),
      'sess-1',
    )
    expect(html).toContain('data-window-card="studio:w-42"')
    expect(html).toContain('data-window-engine="studio"')
    expect(html).toContain('Untitled.txt')
    expect(html).toContain('TextEdit · w-42')
    expect(html).toContain('view-only')
  })

  test('renders PtyViewCard with session forwarded for show_pty tool calls', () => {
    const prodEnv: EnvironmentSummary = {
      name: 'acme-prod',
      title: 'Acme Prod',
      parent: 'machine',
      color: 'orange',
      status: 'approved',
      rules: 'ask_all',
      fence: 'standard',
      guard: 'sandboxed',
      auto_off: '30m',
      primitive_counts: { var: 1, secret: 0, file: 0, path: 0, host: 0, mcp: 0 },
      checks_passed: true,
      active_sessions: ['sess-1'],
    }
    const html = renderCard(
      tool({
        name: 'show_pty',
        args: { command: 'psql', title: 'Prod DB', env: ['acme-prod'] },
        result: result('pty view opened · Prod DB · tile pty:sess-1/j9'),
      }),
      'sess-1',
      [prodEnv],
    )
    expect(html).toContain('data-pty-card="sess-1/j9"')
    expect(html).toContain('Prod DB')
    expect(html).toContain('data-tool-env-chip="acme-prod"')
  })

  test('parses and renders WindowViewCard for show_desktop tool calls', () => {
    expect(splitEnginePrefix('studio:display-2')).toEqual({ engine: 'studio', windowId: 'display-2' })
    const parsed = windowCall(
      tool({
        name: 'show_desktop',
        args: { engine: 'studio', display: 2 },
        result: result(
          'desktop view opened · studio · Studio Display · tile window:display-2?engine=studio&app=Desktop&interactive=true',
        ),
      }),
    )
    expect(parsed).toEqual({
      title: 'studio · Studio Display',
      windowId: 'display-2',
      app: 'Desktop',
      engine: 'studio',
      interactive: true,
    })

    const html = renderCard(
      tool({
        name: 'show_desktop',
        args: { engine: 'studio' },
        result: result(
          'desktop view opened · studio Desktop · tile window:display-1?engine=studio&app=Desktop&interactive=true',
        ),
      }),
      'sess-1',
    )
    expect(html).toContain('data-window-card="studio:display-1"')
    expect(html).toContain('data-window-engine="studio"')
    expect(html).toContain('studio Desktop')
  })
})
