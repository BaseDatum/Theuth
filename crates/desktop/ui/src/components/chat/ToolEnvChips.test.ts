import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { createElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test, vi } from 'vitest'
import { queryKeys } from '@/lib/rpc'
import type { EnvironmentSummary } from '@/components/environments/types'
import { useToolRuns } from '@/lib/tool-runs'
import type { Entry } from '@/store/sessions'
import { MessageTool } from './MessageTool'
import { PtyViewCard } from './PtyViewCard'
import { extractToolCallEnvs } from './ToolEnvChips'
import { ToolRunCard } from './ToolRunCard'

vi.mock('@tanstack/react-router', () => ({
  Link: ({ children }: { children: ReactNode }) => children,
  useNavigate: () => vi.fn(),
}))

type Tool = Extract<Entry, { kind: 'tool' }>

const PROD_ENV: EnvironmentSummary = {
  name: 'acme-prod',
  title: 'Acme Prod',
  parent: 'machine',
  color: 'orange',
  status: 'approved',
  rules: 'ask_all',
  fence: 'standard',
  guard: 'sandboxed',
  auto_off: '30m',
  primitive_counts: { var: 1, secret: 1, file: 0, path: 0, host: 1, mcp: 0 },
  checks_passed: true,
  active_sessions: ['sess-1'],
}

const DEV_ENV: EnvironmentSummary = {
  name: 'dev-tools',
  title: 'Dev Tools',
  parent: 'machine',
  color: 'blue',
  status: 'approved',
  rules: 'normal',
  fence: 'open',
  guard: 'sandboxed',
  auto_off: null,
  primitive_counts: { var: 1, secret: 0, file: 0, path: 0, host: 0, mcp: 0 },
  checks_passed: true,
  active_sessions: ['sess-1'],
}

function makeTool(overrides: Partial<Tool> = {}): Tool {
  return {
    id: 't-1',
    kind: 'tool',
    callId: 'c-1',
    name: 'shell',
    args: { command: 'aws s3 ls' },
    pending: false,
    child: false,
    result: { output: 'ok', isError: false, files: [] },
    ...overrides,
  }
}

function renderWithEnvs(node: ReactNode, envs?: EnvironmentSummary[]) {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  if (envs) qc.setQueryData(queryKeys.environments, envs)
  return renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: node }))
}

describe('extractToolCallEnvs', () => {
  test('extracts env names from string or string array and ignores legacy env maps or absent env', () => {
    expect(extractToolCallEnvs({ command: 'aws s3 ls', env: ['acme-prod'] })).toEqual(['acme-prod'])
    expect(extractToolCallEnvs({ command: 'aws s3 ls', env: 'acme-prod' })).toEqual(['acme-prod'])
    expect(extractToolCallEnvs({ command: 'aws s3 ls', env: ['acme-prod', 'dev-tools', 'acme-prod'] })).toEqual([
      'acme-prod',
      'dev-tools',
    ])
    expect(extractToolCallEnvs({ command: 'ls' })).toEqual([])
    expect(extractToolCallEnvs({ command: 'ls', env: { AWS_PROFILE: 'prod' } })).toEqual([])
    expect(extractToolCallEnvs({ command: 'ls', env: '' })).toEqual([])
    expect(extractToolCallEnvs({ command: 'ls', env: [] })).toEqual([])
    expect(extractToolCallEnvs(null)).toEqual([])
  })
})

describe('tool-call header environment chips (232 §26)', () => {
  test('renders environment chip for env: ["acme-prod"] with orange ask_all styling when list is cached', () => {
    const tool = makeTool({ name: 'shell', args: { command: 'aws s3 ls', env: ['acme-prod'] } })
    const html = renderWithEnvs(createElement(MessageTool, { tool, session: 'sess-1' }), [PROD_ENV, DEV_ENV])
    expect(html).toContain('data-tool-env-chip="acme-prod"')
    expect(html).toContain('data-tool-env-ask-all="true"')
    expect(html).toContain('border-orange-600/70')
    expect(html).toContain('bg-orange-600')
    expect(html).toContain('>acme-prod<')
  })

  test('renders environment chip for string env: "acme-prod"', () => {
    const tool = makeTool({ name: 'start', args: { command: 'kubectl logs -f pod', env: 'acme-prod' } })
    const html = renderWithEnvs(createElement(MessageTool, { tool, session: 'sess-1' }), [PROD_ENV])
    expect(html).toContain('data-tool-env-chip="acme-prod"')
    expect(html).toContain('>acme-prod<')
  })

  test('uses neutral/non-orange styling for normal environments and renders multiple chips in order', () => {
    const tool = makeTool({
      name: 'shell',
      args: { command: 'deploy.sh', env: ['dev-tools', 'acme-prod'] },
    })
    const html = renderWithEnvs(createElement(MessageTool, { tool, session: 'sess-1' }), [PROD_ENV, DEV_ENV])
    expect(html).toContain('data-tool-env-chip="dev-tools"')
    expect(html).toContain('data-tool-env-chip="acme-prod"')
    expect(html).toContain('bg-blue-600')
    expect(html.indexOf('data-tool-env-chip="dev-tools"')).toBeLessThan(
      html.indexOf('data-tool-env-chip="acme-prod"'),
    )
  })

  test('renders no chip when args has no env or only a legacy env-var map', () => {
    const plain = makeTool({ name: 'shell', args: { command: 'echo hi' } })
    const legacy = makeTool({ name: 'shell', args: { command: 'echo hi', env: { FOO: 'bar' } } })
    for (const tool of [plain, legacy]) {
      const html = renderWithEnvs(createElement(MessageTool, { tool, session: 'sess-1' }), [PROD_ENV])
      expect(html).not.toContain('data-tool-env-chip')
    }
  })

  test('renders environment chip on PtyViewCard (show_pty) when env is set and none without', () => {
    const withEnv = makeTool({
      name: 'show_pty',
      args: { command: 'psql', title: 'Prod DB', env: ['acme-prod'] },
    })
    const withoutEnv = makeTool({
      name: 'show_pty',
      args: { command: 'bash', title: 'Local shell' },
    })
    const htmlWith = renderWithEnvs(createElement(PtyViewCard, { tool: withEnv, session: 'sess-1' }), [PROD_ENV])
    expect(htmlWith).toContain('data-tool-env-chip="acme-prod"')
    const htmlWithout = renderWithEnvs(createElement(PtyViewCard, { tool: withoutEnv, session: 'sess-1' }), [PROD_ENV])
    expect(htmlWithout).not.toContain('data-tool-env-chip')
  })

  test('shows deduplicated environment chips on a collapsed ToolRunCard header', () => {
    useToolRuns.setState({ disclosed: {} })
    const run: Tool[] = [
      makeTool({ id: 't1', callId: 'c1', args: { command: 'aws s3 ls', env: ['acme-prod'] } }),
      makeTool({ id: 't2', callId: 'c2', args: { command: 'kubectl get pods', env: 'dev-tools' } }),
    ]
    const html = renderWithEnvs(createElement(ToolRunCard, { run, prompts: null, session: 'sess-1' }), [
      PROD_ENV,
      DEV_ENV,
    ])
    expect(html).toContain('data-tool-env-chip="acme-prod"')
    expect(html).toContain('data-tool-env-chip="dev-tools"')
  })
})
