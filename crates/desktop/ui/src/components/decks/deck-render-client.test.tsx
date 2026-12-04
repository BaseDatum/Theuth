import '../settings/test-dom'
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { dispatch } from '@/store/sessions'
import { DECK_BRIDGE_CHANNEL } from './deck-html-bridge'
import {
  DECK_RENDER_REQUESTED_TOPIC,
  DECK_RENDER_RESOLVED_TOPIC,
  installDeckRender,
  loadDeckRenderers,
  MAX_RENDER_SECTIONS,
  renderDeckOffscreen,
  type DeckRenderAnswer,
  type DeckRenderRequestedEvent,
  type DeckRenderSectionInput,
  type SectionCaptureFn,
} from './deck-render-client'
import type { DeckRuntimeStatus } from './types'

const SAMPLE_PNG_B64 =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC'

function sampleRuntime(overrides: Partial<DeckRuntimeStatus> = {}): DeckRuntimeStatus {
  return {
    deck_id: 'deck-render-1',
    session_id: 'sess-render-1',
    state: 'streaming',
    run_epoch: 1,
    active_rev: 1,
    pending_rev: null,
    stale: false,
    last_ok_snapshot_id: 'snap-1',
    last_ok_at: '2026-11-30T11:00:00Z',
    last_error: null,
    last_error_at: null,
    consecutive_failures: 0,
    step_count: 2,
    checkout_alive: true,
    trusted: false,
    pending_approval: null,
    mesh: null,
    ...overrides,
  }
}

function makeRequest(
  sections: DeckRenderSectionInput[],
  overrides: Partial<DeckRenderRequestedEvent> = {},
): DeckRenderRequestedEvent {
  return {
    type: 'DeckRenderRequested',
    id: 'req-1',
    session: 'sess-agent-1',
    deck_id: 'deck-render-1',
    title: 'Ops Dashboard',
    width: 960,
    appearance: 'dark',
    frame: {
      total: 42,
      kpis: [{ label: 'Active Users', value: '1,204' }],
    },
    last_frame_at: '2026-11-30T11:00:00Z',
    runtime: sampleRuntime(),
    active_script: null,
    sections,
    ...overrides,
  }
}

const prevActEnv = (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT

beforeAll(async () => {
  // Preload the lazily-imported section renderers (OpenUI, json-render, Streamdown, HTML) before per-test 5s timeouts.
  await loadDeckRenderers()
}, 30_000)

beforeEach(() => {
  // Offscreen renderer manages its own real React roots and async settle timers.
  ;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = false
})

afterEach(() => {
  ;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = prevActEnv
  document.body.innerHTML = ''
  vi.restoreAllMocks()
})

describe('deck-render-client', () => {
  it('mounts json_render, note, openui, and html sections offscreen and returns exact answer shape', async () => {
    const seenDomBySection = new Map<string, { text: string; width: number; hasIframe: boolean }>()
    const captureSection: SectionCaptureFn = vi.fn(async (el, meta) => {
      seenDomBySection.set(meta.section.section_id, {
        text: el.textContent ?? '',
        width: meta.width,
        hasIframe: el.querySelector('iframe') !== null,
      })
      return SAMPLE_PNG_B64
    })

    const req = makeRequest([
      {
        section_id: 'sec-jr',
        alias: 's1',
        title: 'KPIs',
        kind: 'json_render',
        content: JSON.stringify({
          root: 'kpis',
          elements: {
            kpis: {
              type: 'MetricGrid',
              bind: 'kpis',
              props: { items: [] },
            },
          },
        }),
        data_key: null,
        height: null,
        bind_status: 'bound',
      },
      {
        section_id: 'sec-note',
        alias: 's2',
        title: 'Summary Note',
        kind: 'note',
        content: 'Live total is **{{total}}**.',
        data_key: null,
        height: null,
        bind_status: 'bound',
      },
      {
        section_id: 'sec-openui',
        alias: 's3',
        title: 'OpenUI Status',
        kind: 'openui',
        content: '$deck_data = {}\nroot = Card([Header("Status", "Live")])',
        data_key: null,
        height: null,
        bind_status: 'bound',
      },
      {
        section_id: 'sec-html',
        alias: 's4',
        title: 'Custom HTML',
        kind: 'html',
        content: '<div>Hello Deck</div>',
        data_key: null,
        height: 400,
        bind_status: 'static',
      },
    ])

    const answer = await renderDeckOffscreen(req, {
      captureSection,
      client: 'desktop',
      htmlSettleMs: 60,
      htmlPostHeightGraceMs: 10,
      htmlSnapshotTimeoutMs: 40,
      frameFallbackMs: 20,
      asyncSectionSettleMs: 60,
    })

    expect(answer.kind).toBe('done')
    if (answer.kind !== 'done') return
    expect(answer.client).toBe('desktop')
    expect(answer.sections).toHaveLength(4)

    expect(captureSection).toHaveBeenCalledTimes(4)
    expect(seenDomBySection.get('sec-jr')?.width).toBe(960)
    expect(seenDomBySection.get('sec-jr')?.text).toContain('1,204')
    expect(seenDomBySection.get('sec-note')?.text).toContain('42')
    expect(seenDomBySection.get('sec-html')?.hasIframe).toBe(true)

    for (const sec of answer.sections) {
      expect(sec).toEqual(
        expect.objectContaining({
          section_id: expect.any(String),
          title: expect.any(String),
          kind: expect.any(String),
          height: expect.any(Number),
          png_base64: SAMPLE_PNG_B64,
          errors: expect.any(Array),
          bind_status: expect.any(String),
        }),
      )
    }

    expect(answer.sections[0]).toMatchObject({
      section_id: 'sec-jr',
      title: 'KPIs',
      kind: 'json_render',
      bind_status: 'bound',
      errors: [],
    })
    expect(answer.sections[1]).toMatchObject({
      section_id: 'sec-note',
      title: 'Summary Note',
      kind: 'note',
      bind_status: 'bound',
      errors: [],
    })
    expect(answer.sections[3]).toMatchObject({
      section_id: 'sec-html',
      title: 'Custom HTML',
      kind: 'html',
      bind_status: 'static',
    })
  })

  it('collects json-render validation errors, openui validation errors, and html kind:"error" + height messages', async () => {
    const captureSection: SectionCaptureFn = vi.fn(async () => SAMPLE_PNG_B64)

    const req = makeRequest([
      {
        section_id: 'sec-bad-jr',
        alias: 's1',
        title: 'Broken Surface',
        kind: 'json_render',
        content: '{"not_a_valid_spec": true}',
        data_key: null,
        height: null,
        bind_status: 'static',
      },
      {
        section_id: 'sec-bad-openui',
        alias: 's2',
        title: 'Forbidden OpenUI',
        kind: 'openui',
        // Calling an undeclared tool must fail static OpenUI validation cleanly.
        content: 'q = Query("shell", {})\nroot = Card([TextContent(q.data)])',
        data_key: null,
        height: null,
        bind_status: 'static',
      },
      {
        section_id: 'sec-err-html',
        alias: 's3',
        title: 'Errored HTML',
        kind: 'html',
        content: '<script>throw new Error("boom")</script>',
        data_key: null,
        height: 600,
        bind_status: 'bound',
      },
    ])

    // Simulate the sandboxed HTML iframe posting `kind: "error"` and `kind: "height"` once mounted.
    const observer = new MutationObserver(() => {
      const iframe = document.querySelector<HTMLIFrameElement>(
        '[data-deck-render-section="sec-err-html"] iframe',
      )
      if (!iframe) return
      observer.disconnect()
      window.setTimeout(() => {
        window.dispatchEvent(
          new MessageEvent('message', {
            data: {
              channel: DECK_BRIDGE_CHANNEL,
              kind: 'error',
              message: 'ReferenceError: missingMetric is not defined',
              line: 7,
            },
          }),
        )
        window.dispatchEvent(
          new MessageEvent('message', {
            data: {
              channel: DECK_BRIDGE_CHANNEL,
              kind: 'height',
              px: 345,
            },
          }),
        )
      }, 10)
    })
    observer.observe(document.body, { childList: true, subtree: true })

    const answer = await renderDeckOffscreen(req, {
      captureSection,
      client: 'web',
      htmlSettleMs: 1200,
      htmlPostHeightGraceMs: 20,
      htmlSnapshotTimeoutMs: 40,
      frameFallbackMs: 20,
      asyncSectionSettleMs: 60,
    })
    observer.disconnect()

    expect(answer.kind).toBe('done')
    if (answer.kind !== 'done') return

    const [jr, openui, html] = answer.sections
    expect(jr!.errors.length).toBeGreaterThan(0)
    expect(openui!.errors.length).toBeGreaterThan(0)
    expect(html!.height).toBe(345)
    expect(html!.errors.some((e) => e.includes('Line 7: ReferenceError: missingMetric is not defined'))).toBe(true)
  })

  it('installDeckRender sends started then done on DeckRenderRequested and cancels on DeckRenderResolved', async () => {
    const answers: Array<{ id: string; reply: DeckRenderAnswer; session: string }> = []
    const captureGate: { release: (() => void) | null } = { release: null }

    const captureSection: SectionCaptureFn = vi.fn(
      () =>
        new Promise<string | null>((resolve) => {
          captureGate.release = () => resolve(SAMPLE_PNG_B64)
        }),
    )

    const off = installDeckRender({
      client: 'desktop',
      captureSection,
      htmlSettleMs: 50,
      frameFallbackMs: 15,
      asyncSectionSettleMs: 50,
      answer: (id, reply, session) => {
        answers.push({ id, reply, session })
      },
    })

    try {
      const req1 = makeRequest(
        [
          {
            section_id: 'sec-1',
            alias: 's1',
            title: 'Note',
            kind: 'note',
            content: 'Hello {{total}}',
            data_key: null,
            height: null,
            bind_status: 'bound',
          },
        ],
        { id: 'wire-req-1' },
      )

      dispatch([{ key: DECK_RENDER_REQUESTED_TOPIC, event: req1 } as never])
      // Duplicate event for the same in-flight id must be ignored.
      dispatch([{ key: DECK_RENDER_REQUESTED_TOPIC, event: req1 } as never])

      expect(answers).toHaveLength(1)
      expect(answers[0]).toEqual({
        id: 'wire-req-1',
        reply: { kind: 'started', client: 'desktop' },
        session: 'sess-agent-1',
      })

      // Wait until captureSection has been invoked, then release it.
      await vi.waitFor(() => {
        expect(captureGate.release).not.toBeNull()
      })
      captureGate.release!()

      await vi.waitFor(() => {
        expect(answers).toHaveLength(2)
      })
      expect(answers[1]!.id).toBe('wire-req-1')
      expect(answers[1]!.reply.kind).toBe('done')
      if (answers[1]!.reply.kind === 'done') {
        expect(answers[1]!.reply.sections).toHaveLength(1)
        expect(answers[1]!.reply.sections[0]!.png_base64).toBe(SAMPLE_PNG_B64)
      }

      // Now test cancellation via DeckRenderResolved before capture finishes.
      captureGate.release = null
      const req2 = makeRequest(
        [
          {
            section_id: 'sec-2',
            alias: 's2',
            title: 'Cancelled Note',
            kind: 'note',
            content: 'Will cancel',
            data_key: null,
            height: null,
            bind_status: 'static',
          },
        ],
        { id: 'wire-req-2' },
      )
      dispatch([{ key: DECK_RENDER_REQUESTED_TOPIC, event: req2 } as never])
      expect(answers).toHaveLength(3)
      expect(answers[2]!.reply).toEqual({ kind: 'started', client: 'desktop' })

      dispatch([
        {
          key: DECK_RENDER_RESOLVED_TOPIC,
          event: { type: 'DeckRenderResolved', id: 'wire-req-2' },
        } as never,
      ])

      // Even if the pending capture later resolves, no late `done` answer is sent.
      ;(captureGate.release as (() => void) | null)?.()
      await new Promise((r) => setTimeout(r, 40))
      expect(answers).toHaveLength(3)
    } finally {
      off()
    }
  })

  it('caps rendered sections at MAX_RENDER_SECTIONS (12)', async () => {
    const captureSection: SectionCaptureFn = vi.fn(async () => SAMPLE_PNG_B64)
    const manySections: DeckRenderSectionInput[] = Array.from({ length: 15 }, (_, idx) => ({
      section_id: `sec-${idx + 1}`,
      alias: `s${idx + 1}`,
      title: `Section ${idx + 1}`,
      kind: 'note',
      content: `Item ${idx + 1}`,
      data_key: null,
      height: null,
      bind_status: 'static',
    }))

    const answer = await renderDeckOffscreen(makeRequest(manySections), {
      captureSection,
      client: 'desktop',
      frameFallbackMs: 10,
      asyncSectionSettleMs: 20,
    })

    expect(answer.kind).toBe('done')
    if (answer.kind !== 'done') return
    expect(answer.sections).toHaveLength(MAX_RENDER_SECTIONS)
    expect(captureSection).toHaveBeenCalledTimes(MAX_RENDER_SECTIONS)
  })

  it('uses bridge-assisted HTML self-snapshot instead of host captureSection when iframe replies', async () => {
    const HTML_FRAME_PNG = 'SFRNTF9GUkFNRV9QTkc='
    const captureSection: SectionCaptureFn = vi.fn(async () => SAMPLE_PNG_B64)

    const req = makeRequest([
      {
        section_id: 'sec-html-live',
        alias: 's1',
        title: 'Canvas Chart',
        kind: 'html',
        content: '<canvas id="c" width="400" height="200"></canvas>',
        data_key: null,
        height: 400,
        bind_status: 'bound',
      },
    ])

    const observer = new MutationObserver(() => {
      const iframe = document.querySelector<HTMLIFrameElement>(
        '[data-deck-render-section="sec-html-live"] iframe',
      )
      if (!iframe) return
      observer.disconnect()

      const srcDoc = iframe.getAttribute('srcdoc') ?? ''
      const nonce = /var NONCE = "([^"]+)"/.exec(srcDoc)![1]!
      const fakeWin = {
        postMessage: (msg: Record<string, unknown>) => {
          if (msg.channel === DECK_BRIDGE_CHANNEL && msg.kind === 'snapshot') {
            queueMicrotask(() => {
              const ev = new MessageEvent('message', {
                origin: 'null',
                data: {
                  channel: DECK_BRIDGE_CHANNEL,
                  nonce,
                  kind: 'snapshot',
                  id: msg.id,
                  png_base64: HTML_FRAME_PNG,
                  width: 936,
                  height: 260,
                },
              })
              Object.defineProperty(ev, 'source', { value: fakeWin, configurable: true })
              window.dispatchEvent(ev)
            })
          }
        },
      }
      Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true })

      // Simulate iframe ready + height posts
      window.setTimeout(() => {
        const readyEv = new MessageEvent('message', {
          origin: 'null',
          data: { channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'ready' },
        })
        Object.defineProperty(readyEv, 'source', { value: fakeWin, configurable: true })
        window.dispatchEvent(readyEv)

        const heightEv = new MessageEvent('message', {
          origin: 'null',
          data: { channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'height', px: 260 },
        })
        Object.defineProperty(heightEv, 'source', { value: fakeWin, configurable: true })
        window.dispatchEvent(heightEv)
      }, 10)
    })
    observer.observe(document.body, { childList: true, subtree: true })

    const answer = await renderDeckOffscreen(req, {
      captureSection,
      client: 'desktop',
      htmlSettleMs: 500,
      htmlPostHeightGraceMs: 15,
      htmlSnapshotTimeoutMs: 500,
      frameFallbackMs: 20,
    })
    observer.disconnect()

    expect(answer.kind).toBe('done')
    if (answer.kind !== 'done') return
    expect(captureSection).not.toHaveBeenCalled()
    expect(answer.sections[0]).toMatchObject({
      section_id: 'sec-html-live',
      kind: 'html',
      height: 260,
      png_base64: HTML_FRAME_PNG,
      errors: [],
    })
  })

  it('composites host-side error banner above HTML frame snapshot when guest errors render', async () => {
    const HTML_FRAME_PNG = 'SFRNTF9GUkFNRV9QTkc='
    const BANNER_PNG = 'QkFOTkVSX1BORw=='
    const COMPOSITED_PNG = 'Q09NUE9TSVRFRF9QTkc='
    const capturedSelectors: string[] = []
    const captureSection: SectionCaptureFn = vi.fn(async (el) => {
      capturedSelectors.push(el.hasAttribute('data-deck-html-error') ? 'banner' : 'wrapper')
      return BANNER_PNG
    })

    // Mock Image + canvas so compositeVerticalPngs produces COMPOSITED_PNG in jsdom.
    const OriginalImage = globalThis.Image
    class MockImage {
      onload: (() => void) | null = null
      onerror: (() => void) | null = null
      naturalWidth = 400
      naturalHeight = 60
      set src(_v: string) {
        queueMicrotask(() => this.onload?.())
      }
    }
    ;(globalThis as unknown as { Image: typeof Image }).Image = MockImage as unknown as typeof Image
    const origCreateElement = document.createElement.bind(document)
    const drawImageSpy = vi.fn()
    vi.spyOn(document, 'createElement').mockImplementation(((tagName: string) => {
      const node = origCreateElement(tagName)
      if (tagName.toLowerCase() === 'canvas') {
        const c = node as HTMLCanvasElement
        c.getContext = vi.fn(
          () => ({ fillStyle: '', fillRect: vi.fn(), drawImage: drawImageSpy }) as unknown as CanvasRenderingContext2D,
        ) as unknown as typeof c.getContext
        c.toDataURL = vi.fn(() => `data:image/png;base64,${COMPOSITED_PNG}`)
      }
      return node
    }) as typeof document.createElement)

    const req = makeRequest([
      {
        section_id: 'sec-html-banner',
        alias: 's1',
        title: 'Errored Chart',
        kind: 'html',
        content: '<div>partial</div>',
        data_key: null,
        height: 400,
        bind_status: 'bound',
      },
    ])

    const observer = new MutationObserver(() => {
      const iframe = document.querySelector<HTMLIFrameElement>(
        '[data-deck-render-section="sec-html-banner"] iframe',
      )
      if (!iframe) return
      observer.disconnect()

      const srcDoc = iframe.getAttribute('srcdoc') ?? ''
      const nonce = /var NONCE = "([^"]+)"/.exec(srcDoc)![1]!
      const fakeWin = {
        postMessage: (msg: Record<string, unknown>) => {
          if (msg.channel === DECK_BRIDGE_CHANNEL && msg.kind === 'snapshot') {
            queueMicrotask(() => {
              const ev = new MessageEvent('message', {
                origin: 'null',
                data: {
                  channel: DECK_BRIDGE_CHANNEL,
                  nonce,
                  kind: 'snapshot',
                  id: msg.id,
                  png_base64: HTML_FRAME_PNG,
                  width: 936,
                  height: 200,
                },
              })
              Object.defineProperty(ev, 'source', { value: fakeWin, configurable: true })
              window.dispatchEvent(ev)
            })
          }
        },
      }
      Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true })

      window.setTimeout(() => {
        const errEv = new MessageEvent('message', {
          origin: 'null',
          data: {
            channel: DECK_BRIDGE_CHANNEL,
            nonce,
            kind: 'error',
            message: 'TypeError: bad data',
            line: 3,
          },
        })
        Object.defineProperty(errEv, 'source', { value: fakeWin, configurable: true })
        window.dispatchEvent(errEv)

        const heightEv = new MessageEvent('message', {
          origin: 'null',
          data: { channel: DECK_BRIDGE_CHANNEL, nonce, kind: 'height', px: 200 },
        })
        Object.defineProperty(heightEv, 'source', { value: fakeWin, configurable: true })
        window.dispatchEvent(heightEv)
      }, 10)
    })
    observer.observe(document.body, { childList: true, subtree: true })

    try {
      const answer = await renderDeckOffscreen(req, {
        captureSection,
        client: 'desktop',
        htmlSettleMs: 500,
        htmlPostHeightGraceMs: 20,
        htmlSnapshotTimeoutMs: 500,
        frameFallbackMs: 20,
      })

      expect(answer.kind).toBe('done')
      if (answer.kind !== 'done') return
      expect(capturedSelectors).toEqual(['banner'])
      expect(drawImageSpy).toHaveBeenCalledTimes(2)
      expect(answer.sections[0]!.png_base64).toBe(COMPOSITED_PNG)
      expect(answer.sections[0]!.errors.some((e) => e.includes('TypeError: bad data'))).toBe(true)
    } finally {
      observer.disconnect()
      ;(globalThis as unknown as { Image: typeof Image }).Image = OriginalImage
    }
  })

  it('falls back to host captureSection with "html snapshot unavailable: <reason>" on timeout and error', async () => {
    const captureSection: SectionCaptureFn = vi.fn(async () => SAMPLE_PNG_B64)

    // 1. Timeout fallback
    const timeoutAnswer = await renderDeckOffscreen(
      makeRequest([
        {
          section_id: 'sec-html-timeout',
          alias: 's1',
          title: 'Stuck HTML',
          kind: 'html',
          content: '<div>never replies</div>',
          data_key: null,
          height: 300,
          bind_status: 'static',
        },
      ]),
      {
        captureSection,
        client: 'desktop',
        htmlSettleMs: 30,
        htmlPostHeightGraceMs: 10,
        htmlSnapshotTimeoutMs: 40,
        frameFallbackMs: 15,
      },
    )

    expect(timeoutAnswer.kind).toBe('done')
    if (timeoutAnswer.kind !== 'done') return
    expect(timeoutAnswer.sections[0]!.png_base64).toBe(SAMPLE_PNG_B64)
    expect(timeoutAnswer.sections[0]!.errors).toContain(
      'html snapshot unavailable: snapshot timed out',
    )

    // 2. Explicit iframe snapshot error fallback
    const observer = new MutationObserver(() => {
      const iframe = document.querySelector<HTMLIFrameElement>(
        '[data-deck-render-section="sec-html-fail"] iframe',
      )
      if (!iframe) return
      observer.disconnect()

      const srcDoc = iframe.getAttribute('srcdoc') ?? ''
      const nonce = /var NONCE = "([^"]+)"/.exec(srcDoc)![1]!
      const fakeWin = {
        postMessage: (msg: Record<string, unknown>) => {
          if (msg.channel === DECK_BRIDGE_CHANNEL && msg.kind === 'snapshot') {
            queueMicrotask(() => {
              const ev = new MessageEvent('message', {
                origin: 'null',
                data: {
                  channel: DECK_BRIDGE_CHANNEL,
                  nonce,
                  kind: 'snapshot',
                  id: msg.id,
                  error: 'snapshot PNG exceeds size limit',
                },
              })
              Object.defineProperty(ev, 'source', { value: fakeWin, configurable: true })
              window.dispatchEvent(ev)
            })
          }
        },
      }
      Object.defineProperty(iframe, 'contentWindow', { value: fakeWin, configurable: true })
    })
    observer.observe(document.body, { childList: true, subtree: true })

    const errAnswer = await renderDeckOffscreen(
      makeRequest([
        {
          section_id: 'sec-html-fail',
          alias: 's1',
          title: 'Oversize HTML',
          kind: 'html',
          content: '<div>too big</div>',
          data_key: null,
          height: 300,
          bind_status: 'static',
        },
      ]),
      {
        captureSection,
        client: 'desktop',
        htmlSettleMs: 30,
        htmlPostHeightGraceMs: 10,
        htmlSnapshotTimeoutMs: 400,
        frameFallbackMs: 15,
      },
    )
    observer.disconnect()

    expect(errAnswer.kind).toBe('done')
    if (errAnswer.kind !== 'done') return
    expect(errAnswer.sections[0]!.png_base64).toBe(SAMPLE_PNG_B64)
    expect(errAnswer.sections[0]!.errors).toContain(
      'html snapshot unavailable: snapshot PNG exceeds size limit',
    )
  })
})
