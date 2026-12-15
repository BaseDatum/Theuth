import type { Spec } from '@json-render/core'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { describe, expect, test } from 'vitest'
import { COMPONENT_NAMES } from '@/components/chat/surface/catalog'
import { McpJsonRenderView } from './McpJsonRenderApp'
import { extractResultText, parseCompletePayload, parsePartialToolInput } from './payload'
import { getMcpRegistry, MCP_COMPONENT_NAMES, MCP_EXCLUDED_COMPONENTS } from './registry-mcp'

describe('MCP App json-render catalog & registry (design 246 §5)', () => {
  test('exposes exactly 57 components and excludes the 5 desktop/deck-only components', () => {
    expect(MCP_EXCLUDED_COMPONENTS).toEqual([
      'Model3D',
      'Scene3D',
      'ActionButton',
      'StreamControls',
      'ResultBanner',
    ])
    expect(MCP_COMPONENT_NAMES.length).toBe(57)
    expect(COMPONENT_NAMES.length - MCP_EXCLUDED_COMPONENTS.length).toBe(57)
    const registry = getMcpRegistry()
    expect(Object.keys(registry).length).toBe(57)
    for (const excluded of MCP_EXCLUDED_COMPONENTS) {
      expect(MCP_COMPONENT_NAMES).not.toContain(excluded)
      expect(excluded in registry).toBe(false)
    }
    for (const required of ['Card', 'Graph', 'StateMachine', 'Entities', 'Swimlane', 'GraphDelta', 'BarChart', 'Sankey', 'Fishbone', 'Excerpt']) {
      expect(MCP_COMPONENT_NAMES).toContain(required)
      expect(required in registry).toBe(true)
    }
  })

  test('streams partial render_ui tool input progressively and keeps last good spec', () => {
    const partial1 = parsePartialToolInput(
      {
        title: 'Live Metrics',
        spec: '{"root":"c","elements":{"c":{"type":"Card","props":{"title":"API"},"children":["m"]},"m":{"type":"Metric","props":{"label":"RPS","value":"1.2k"',
      },
      null,
    )
    expect(partial1.title).toBe('Live Metrics')
    expect(partial1.spec).not.toBeNull()
    expect(partial1.spec?.root).toBe('c')
    expect(Object.keys(partial1.spec?.elements ?? {})).toContain('m')

    // Unparseable garbage retains the previous valid spec.
    const partial2 = parsePartialToolInput({ spec: '{{{invalid' }, partial1.spec)
    expect(partial2.spec).toEqual(partial1.spec)

    // Excluded component in partial input is stripped.
    const partialExcluded = parsePartialToolInput(
      {
        spec: {
          root: 'c',
          elements: {
            c: { type: 'Card', props: {}, children: ['bad', 'good'] },
            bad: { type: 'Model3D', props: { artifact: 'x.glb' }, children: [] },
            good: { type: 'Text', props: { text: 'ok' }, children: [] },
          },
        },
      },
      null,
    )
    expect(partialExcluded.spec?.elements.bad).toBeUndefined()
    expect(partialExcluded.spec?.elements.c?.children).toEqual(['good'])
  })

  test('validates complete payloads and rejects excluded components', () => {
    const good = parseCompletePayload({
      title: 'Status',
      spec: {
        root: 'c',
        elements: {
          c: { type: 'Card', props: { title: 'System', description: null }, children: ['t'] },
          t: { type: 'Text', props: { text: 'All green', variant: null }, children: [] },
        },
      },
    })
    expect(good.ok).toBe(true)
    if (good.ok) {
      expect(good.title).toBe('Status')
      expect(good.spec.root).toBe('c')
    }

    const bad = parseCompletePayload({
      spec: { root: 'missing', elements: {} },
    })
    expect(bad.ok).toBe(false)

    for (const [name, props] of [
      ['Model3D', { artifact: 'a.glb' }],
      ['Scene3D', { spec: {} }],
      ['ActionButton', { label: 'Go', action: 'run' }],
      ['StreamControls', { title: 'Ctrl' }],
      ['ResultBanner', { title: 'Res' }],
    ] as const) {
      const rejected = parseCompletePayload({
        spec: { root: 'x', elements: { x: { type: name, props, children: [] } } },
      })
      expect(rejected.ok).toBe(false)
      if (!rejected.ok) {
        expect(rejected.error).toContain(name)
      }
    }
  })

  test('renders core components, plain-monospace Excerpt, and enforces zero-egress Image policy', () => {
    const spec: Spec = {
      root: 'root',
      elements: {
        root: { type: 'Card', props: { title: 'Security & UI Check' }, children: ['ex', 'imgOk', 'imgExt', 'links'] },
        ex: {
          type: 'Excerpt',
          props: { path: 'src/main.rs', text: 'fn main() {\n  println!("hi");\n}', start: 10, lang: 'rust', mark: [[11, 11]] },
          children: [],
        },
        imgOk: {
          type: 'Image',
          props: { src: 'data:image/png;base64,iVBORw0KGgo=', alt: 'inline-ok' },
          children: [],
        },
        imgExt: {
          type: 'Image',
          props: { src: 'https://evil.example/pixel.png', alt: 'tracker' },
          children: [],
        },
        links: {
          type: 'LinkList',
          props: {
            items: [
              { title: 'Docs', url: 'https://example.com/docs' },
              { title: 'Unsafe', url: 'javascript:alert(1)' },
            ],
          },
          children: [],
        },
      },
    }

    const html = renderToStaticMarkup(
      createElement(McpJsonRenderView, {
        spec,
        title: 'Audit Card',
        streaming: false,
        error: null,
        cancelled: null,
      }),
    )

    expect(html).toContain('Audit Card')
    expect(html).toContain('src/main.rs:10-12')
    expect(html).toContain('<code ')
    // Inline data:image/ renders an <img>
    expect(html).toContain('src="data:image/png;base64,iVBORw0KGgo="')
    // Security: external https:// image MUST NOT render an <img> tag under zero-egress CSP
    expect(html).not.toContain('src="https://evil.example/pixel.png"')
    expect(html).toContain('data-mcp-image-blocked="true"')
    // Safe https link renders <a>, javascript: link is neutralized (no href="javascript:")
    expect(html).toContain('href="https://example.com/docs"')
    expect(html).not.toContain('javascript:alert(1)')
  })

  test('renders error, cancelled, and waiting states and extracts text content', () => {
    const errHtml = renderToStaticMarkup(
      createElement(McpJsonRenderView, {
        spec: null,
        title: null,
        streaming: false,
        error: '/root: missing',
        cancelled: null,
      }),
    )
    expect(errHtml).toContain('data-mcp-state="error"')
    expect(errHtml).toContain('/root: missing')

    const cancelHtml = renderToStaticMarkup(
      createElement(McpJsonRenderView, {
        spec: null,
        title: null,
        streaming: false,
        error: null,
        cancelled: 'user aborted',
      }),
    )
    expect(cancelHtml).toContain('data-mcp-state="cancelled"')
    expect(cancelHtml).toContain('user aborted')

    const waitHtml = renderToStaticMarkup(
      createElement(McpJsonRenderView, {
        spec: null,
        title: null,
        streaming: false,
        error: null,
        cancelled: null,
      }),
    )
    expect(waitHtml).toContain('data-mcp-state="waiting"')

    expect(
      extractResultText([
        { type: 'text', text: 'line 1' },
        { type: 'image', data: 'abc' },
        { type: 'text', text: 'line 2' },
      ]),
    ).toBe('line 1\nline 2')
  })
})
