import { parse } from 'smol-toml'
import { expect, test } from 'vitest'
import {
  MCP_EDGE_CLIENTS,
  MCP_EDGE_CLIENT_LABEL,
  maskEdgeToken,
  mcpEdgeConfig,
  mcpEdgePreviewConfig,
} from './mcp-config'

const URL = 'https://mcp.sky.tun.zip/mcp'
const TOKEN = `thmcp_${'ab'.repeat(32)}`
const PREVIEW = 'thmcp_abab…'

test('237: edge clients list and labels match the contract order', () => {
  expect(MCP_EDGE_CLIENTS).toEqual(['claude-code', 'claude-desktop', 'cursor', 'codex'])
  expect(MCP_EDGE_CLIENTS.map((c) => MCP_EDGE_CLIENT_LABEL[c])).toEqual([
    'Claude Code',
    'Claude Desktop',
    'Cursor',
    'Codex',
  ])
})

test('237: maskEdgeToken formats preview as thmcp_a1b2•••• and handles missing preview', () => {
  expect(maskEdgeToken('thmcp_a1b2…')).toBe('thmcp_a1b2••••')
  expect(maskEdgeToken('thmcp_a1b2...')).toBe('thmcp_a1b2••••')
  expect(maskEdgeToken('thmcp_a1b2')).toBe('thmcp_a1b2••••')
  expect(maskEdgeToken(null)).toBe('thmcp_••••••••')
  expect(maskEdgeToken(undefined)).toBe('thmcp_••••••••')
})

test('237: claude-code snippet uses claude mcp add --transport http with Authorization Bearer header', () => {
  expect(mcpEdgeConfig('claude-code', URL, TOKEN)).toBe(
    `claude mcp add --transport http theuth ${URL} --header "Authorization: Bearer ${TOKEN}"`,
  )
  const preview = mcpEdgePreviewConfig('claude-code', URL, PREVIEW)
  expect(preview).toBe(
    `claude mcp add --transport http theuth ${URL} --header "Authorization: Bearer thmcp_abab••••"`,
  )
  expect(preview).not.toContain(TOKEN)
})

test('237: claude-desktop snippet is mcpServers JSON with type "http" and Authorization header', () => {
  const real = mcpEdgeConfig('claude-desktop', URL, TOKEN)
  expect(JSON.parse(real)).toEqual({
    mcpServers: {
      theuth: {
        type: 'http',
        url: URL,
        headers: { Authorization: `Bearer ${TOKEN}` },
      },
    },
  })
  const preview = mcpEdgePreviewConfig('claude-desktop', URL, PREVIEW)
  expect(JSON.parse(preview)).toEqual({
    mcpServers: {
      theuth: {
        type: 'http',
        url: URL,
        headers: { Authorization: 'Bearer thmcp_abab••••' },
      },
    },
  })
  expect(preview).not.toContain(TOKEN)
})

test('237: cursor snippet is mcpServers JSON with url + headers and NO type field', () => {
  const real = mcpEdgeConfig('cursor', URL, TOKEN)
  const parsed = JSON.parse(real)
  expect(parsed).toEqual({
    mcpServers: {
      theuth: {
        url: URL,
        headers: { Authorization: `Bearer ${TOKEN}` },
      },
    },
  })
  expect('type' in parsed.mcpServers.theuth).toBe(false)

  const preview = mcpEdgePreviewConfig('cursor', URL, PREVIEW)
  const parsedPreview = JSON.parse(preview)
  expect(parsedPreview).toEqual({
    mcpServers: {
      theuth: {
        url: URL,
        headers: { Authorization: 'Bearer thmcp_abab••••' },
      },
    },
  })
  expect('type' in parsedPreview.mcpServers.theuth).toBe(false)
  expect(preview).not.toContain(TOKEN)
})

test('237: codex snippet is valid TOML under [mcp_servers.theuth] with url and http_headers', () => {
  const real = mcpEdgeConfig('codex', URL, TOKEN)
  expect(real).toContain('[mcp_servers.theuth]')
  expect(real).toContain(`url = "${URL}"`)
  expect(real).toContain(`http_headers = { Authorization = "Bearer ${TOKEN}" }`)
  expect(parse(real)).toEqual({
    mcp_servers: {
      theuth: {
        url: URL,
        http_headers: { Authorization: `Bearer ${TOKEN}` },
      },
    },
  })

  const preview = mcpEdgePreviewConfig('codex', URL, PREVIEW)
  expect(parse(preview)).toEqual({
    mcp_servers: {
      theuth: {
        url: URL,
        http_headers: { Authorization: 'Bearer thmcp_abab••••' },
      },
    },
  })
  expect(preview).not.toContain(TOKEN)
})
