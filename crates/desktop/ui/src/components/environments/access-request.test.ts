import { describe, expect, it } from 'vitest'
import {
  accessItemKindLabel,
  accessRequestIdFromAttentionId,
  accessRequestStatusMeta,
  formatAccessPrimitiveSummary,
  formatWidensLine,
  parseAccessRequestToolResult,
} from './helpers'

describe('232 §24 AccessRequestCard & Attention helpers', () => {
  it('extracts request id from env_access: attention item ids', () => {
    expect(accessRequestIdFromAttentionId('env_access:ar-0196b4e2')).toBe('ar-0196b4e2')
    expect(accessRequestIdFromAttentionId('env_access:')).toBeNull()
    expect(accessRequestIdFromAttentionId('approval:1234')).toBeNull()
    expect(accessRequestIdFromAttentionId('secret:abcd')).toBeNull()
  })

  it('formats single-level and multi-level widens chains clearly', () => {
    expect(formatWidensLine('prod-readonly', [])).toBeNull()
    expect(formatWidensLine('prod-readonly', ['prod-readonly'])).toBe('Adds to prod-readonly')
    expect(formatWidensLine('prod-readonly', ['work-aws', 'prod-readonly'])).toBe(
      'Adds to work-aws and its child prod-readonly',
    )
    expect(formatWidensLine('prod-readonly', ['corp', 'work-aws', 'prod-readonly'])).toBe(
      'Widens corp -> work-aws -> prod-readonly',
    )
  })

  it('parses structured JSON receipts from env_request_access output', () => {
    const out = JSON.stringify({
      request_id: 'ar-123',
      status: 'pending',
      env: 'prod-readonly',
      items: [{ kind: 'mcp_server', name: 'github', detail: 'MCP server (8 tools)' }],
      adds: [{ kind: 'mcp', server: 'github', env: {} }],
      widens: ['work-aws', 'prod-readonly'],
      reason: 'Need PR diff metadata',
      scope: 'env',
      deduped: false,
    })
    const receipt = parseAccessRequestToolResult({}, out)
    expect(receipt.request_id).toBe('ar-123')
    expect(receipt.status).toBe('pending')
    expect(receipt.env).toBe('prod-readonly')
    expect(receipt.widens).toEqual(['work-aws', 'prod-readonly'])
    expect(receipt.items).toHaveLength(1)
    expect(receipt.adds).toHaveLength(1)
    expect(receipt.reason).toBe('Need PR diff metadata')
  })

  it('falls back to args while pending and parses plain-text denied receipts with note', () => {
    const pending = parseAccessRequestToolResult(
      {
        env: 'acme-staging',
        items: [{ kind: 'vault_secret', name: 'dd-api-key' }],
        reason: 'Query metrics',
        scope: 'session',
      },
      undefined,
    )
    expect(pending.request_id).toBe('')
    expect(pending.status).toBe('pending')
    expect(pending.env).toBe('acme-staging')
    expect(pending.scope).toBe('session')
    expect(pending.items).toEqual([{ kind: 'vault_secret', name: 'dd-api-key', detail: '' }])

    const denied = parseAccessRequestToolResult(
      { env: 'prod-readonly', items: [{ kind: 'host', name: 'billing.internal:443' }], reason: 'Check billing' },
      'access request ar-999 for `prod-readonly` was denied by the user: Use staging billing instead',
    )
    expect(denied.request_id).toBe('ar-999')
    expect(denied.status).toBe('denied')
    expect(denied.env).toBe('prod-readonly')
    expect(denied.note).toBe('Use staging billing instead')
  })

  it('maps status badges, kind labels, and metadata-only primitive summaries without secret values', () => {
    expect(accessRequestStatusMeta('pending')).toEqual({ label: 'awaiting decision', tone: 'pending' })
    expect(accessRequestStatusMeta('added')).toEqual({ label: 'added', tone: 'success' })
    expect(accessRequestStatusMeta('session')).toEqual({ label: 'this session only', tone: 'success' })
    expect(accessRequestStatusMeta('denied')).toEqual({ label: 'denied', tone: 'danger' })

    expect(accessItemKindLabel('vault_secret')).toBe('Vault secret')
    expect(accessItemKindLabel('aws_profile')).toBe('AWS profile')
    expect(accessItemKindLabel('mcp_server')).toBe('MCP server')
    expect(accessItemKindLabel('custom_kind')).toBe('custom_kind')

    expect(
      formatAccessPrimitiveSummary({
        kind: 'secret',
        key: 'DD_API_KEY',
        ref: '{{secret:dd-prod-key}}',
      }),
    ).toBe('secret DD_API_KEY = {{secret:dd-prod-key}}')
    expect(
      formatAccessPrimitiveSummary({
        kind: 'file',
        filename: 'aws-config',
        content: '[profile acme]\n',
        env: 'AWS_CONFIG_FILE',
      }),
    ).toBe('file aws-config (AWS_CONFIG_FILE)')
    expect(formatAccessPrimitiveSummary({ kind: 'mcp', server: 'github' })).toBe('mcp github')
    expect(formatAccessPrimitiveSummary({ kind: 'host', rule: '*.amazonaws.com:443' })).toBe(
      'host *.amazonaws.com:443',
    )
    expect(
      formatAccessPrimitiveSummary({ kind: 'path', glob: '~/work/**', access: 'readwrite' }),
    ).toBe('path ~/work/** (readwrite)')
  })
})
