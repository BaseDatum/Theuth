import { ShapeType, type ImageAnnotation, type Rectangle } from '@annotorious/annotorious'
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  annotoriousToMediaNote,
  formatMediaFeedbackMessage,
  loadCardNotes,
  mediaNoteToAnnotorious,
  normalizePointsToSvgSelector,
  normalizeRectToSelector,
  parseNormalizedFragment,
  parseNormalizedSvgPoints,
  resetNotesTransport,
  saveCardNotes,
  selectorToAnnotoriousShape,
  sendMediaFeedbackToChat,
  setNotesTransport,
  type ChatSendDeps,
} from './notesAdapter'
import { extractImageMediaSpec, type MediaArtifact, type MediaNote } from './types'

afterEach(() => {
  resetNotesTransport(true)
})

describe('W3C selector normalization and parsing', () => {
  it('normalizes pixel rectangle into W3C percent FragmentSelector and clamps bounds', () => {
    const sel = normalizeRectToSelector({ x: 200, y: 100, w: 400, h: 250 }, 1000, 500)
    expect(sel).toEqual({
      type: 'FragmentSelector',
      conformsTo: 'http://www.w3.org/TR/media-frags/',
      value: 'xywh=percent:20,20,40,50',
    })

    // Clamps out-of-bounds rectangle
    const clamped = normalizeRectToSelector({ x: -50, y: 400, w: 1200, h: 300 }, 1000, 500)
    expect(clamped.value).toBe('xywh=percent:0,80,100,20')
  })

  it('parses percent, normalized, bare 0..1, and pixel FragmentSelectors', () => {
    expect(parseNormalizedFragment('xywh=percent:25,50,10,20')).toEqual({ x: 0.25, y: 0.5, w: 0.1, h: 0.2 })
    expect(parseNormalizedFragment('xywh=normalized:0.1,0.2,0.3,0.4')).toEqual({ x: 0.1, y: 0.2, w: 0.3, h: 0.4 })
    expect(parseNormalizedFragment('xywh=0.1,0.2,0.3,0.4')).toEqual({ x: 0.1, y: 0.2, w: 0.3, h: 0.4 })
    expect(parseNormalizedFragment('xywh=pixel:100,50,200,100', 1000, 500)).toEqual({ x: 0.1, y: 0.1, w: 0.2, h: 0.2 })
    expect(parseNormalizedFragment('invalid')).toBeNull()
  })

  it('normalizes polygon and freehand strokes into normalized 0..1 SvgSelector and parses back', () => {
    const poly = normalizePointsToSvgSelector(
      [
        [100, 50],
        [500, 50],
        [500, 250],
      ],
      1000,
      500,
      true,
    )
    expect(poly.type).toBe('SvgSelector')
    expect(poly.value).toBe('<svg viewBox="0 0 1 1"><polygon points="0.1,0.1 0.5,0.1 0.5,0.5" /></svg>')

    const parsedPoly = parseNormalizedSvgPoints(poly.value)
    expect(parsedPoly).toEqual({
      closed: true,
      points: [
        [0.1, 0.1],
        [0.5, 0.1],
        [0.5, 0.5],
      ],
    })

    const freehand = normalizePointsToSvgSelector(
      [
        [0, 0],
        [250, 250],
        [1000, 500],
      ],
      1000,
      500,
      false,
    )
    expect(freehand.value).toBe('<svg viewBox="0 0 1 1"><path d="M 0 0 L 0.25 0.5 L 1 1" fill="none" /></svg>')
    expect(parseNormalizedSvgPoints(freehand.value)).toEqual({
      closed: false,
      points: [
        [0, 0],
        [0.25, 0.5],
        [1, 1],
      ],
    })
  })

  it('parses SVG selectors with non-unit viewBox or rect elements', () => {
    const rectSvg = '<svg viewBox="0 0 200 100"><rect x="20" y="10" width="100" height="50" /></svg>'
    const parsed = parseNormalizedSvgPoints(rectSvg)
    expect(parsed?.isRect).toEqual({ x: 0.1, y: 0.1, w: 0.5, h: 0.5 })

    const shape = selectorToAnnotoriousShape({ type: 'SvgSelector', value: rectSvg }, 1000, 500)
    expect(shape?.type).toBe(ShapeType.RECTANGLE)
    if (shape?.type === ShapeType.RECTANGLE) {
      expect(shape.geometry).toMatchObject({ x: 100, y: 50, w: 500, h: 250 })
    }
  })
})

describe('Annotorious <-> MediaNote round-trip', () => {
  it('round-trips rectangle annotation with comment, tags, t_ms, and author', () => {
    const rectSelector: Rectangle = {
      type: ShapeType.RECTANGLE,
      geometry: {
        x: 100,
        y: 200,
        w: 300,
        h: 100,
        bounds: { minX: 100, minY: 200, maxX: 400, maxY: 300 },
      },
    }
    const anno: ImageAnnotation = {
      id: 'note-1',
      bodies: [
        { id: 'b1', annotation: 'note-1', purpose: 'commenting', value: 'Tighten kerning here' },
        { id: 'b2', annotation: 'note-1', purpose: 'tagging', value: 'typography' },
        { id: 'b3', annotation: 'note-1', purpose: 'tagging', value: 'header' },
      ],
      target: {
        annotation: 'note-1',
        selector: rectSelector,
        created: new Date('2026-12-04T12:00:00.000Z'),
      },
    }

    const note = annotoriousToMediaNote(anno, {
      card: 'call_img_1',
      naturalWidth: 1000,
      naturalHeight: 1000,
      tMs: 4250,
    })

    expect(note).toEqual({
      id: 'note-1',
      card: 'call_img_1',
      t_ms: 4250,
      target: {
        selector: {
          type: 'FragmentSelector',
          conformsTo: 'http://www.w3.org/TR/media-frags/',
          value: 'xywh=percent:10,20,30,10',
        },
      },
      body: {
        text: 'Tighten kerning here',
        tags: ['typography', 'header'],
      },
      author: 'user',
      created: '2026-12-04T12:00:00.000Z',
    })

    // Re-hydrate at a different display resolution (2000x1000) to confirm normalized scaling
    const hydrated = mediaNoteToAnnotorious(note, 2000, 1000)
    expect(hydrated).not.toBeNull()
    expect(hydrated!.target.selector.type).toBe(ShapeType.RECTANGLE)
    if (hydrated!.target.selector.type === ShapeType.RECTANGLE) {
      expect(hydrated!.target.selector.geometry).toMatchObject({ x: 200, y: 200, w: 600, h: 100 })
    }
    expect(hydrated!.bodies.filter((b) => b.purpose === 'tagging').map((b) => b.value)).toEqual([
      'typography',
      'header',
    ])
  })

  it('preserves agent authorship across round-trips', () => {
    const agentNote: MediaNote = {
      id: 'agent-pin-1',
      card: 'call_img_2',
      target: {
        selector: {
          type: 'SvgSelector',
          value: '<svg viewBox="0 0 1 1"><polygon points="0.2,0.2 0.4,0.2 0.4,0.4" /></svg>',
        },
      },
      body: { text: 'Suggested crop region', tags: ['crop'] },
      author: 'agent',
      created: '2026-12-04T12:05:00.000Z',
    }

    const hydrated = mediaNoteToAnnotorious(agentNote, 500, 500)!
    expect(hydrated.target.creator?.id).toBe('agent')

    const roundTripped = annotoriousToMediaNote(hydrated, {
      card: 'call_img_2',
      naturalWidth: 500,
      naturalHeight: 500,
    })
    expect(roundTripped.author).toBe('agent')
    expect(roundTripped.body).toEqual({ text: 'Suggested crop region', tags: ['crop'] })
  })
})

describe('Notes adapter transport and chat feedback', () => {
  it('supports swapping the notes IPC transport cleanly', async () => {
    const store = new Map<string, MediaNote[]>()
    setNotesTransport({
      load: async (card) => store.get(card) ?? [],
      save: async (card, notes) => {
        store.set(card, notes)
        return notes
      },
    })

    const sample: MediaNote = {
      id: 'n1',
      card: 'card-abc',
      target: {
        selector: {
          type: 'FragmentSelector',
          conformsTo: 'http://www.w3.org/TR/media-frags/',
          value: 'xywh=percent:10,10,20,20',
        },
      },
      body: { text: 'Fix shadow', tags: ['lighting'] },
      author: 'user',
      created: '2026-12-04T12:00:00.000Z',
    }

    await saveCardNotes('card-abc', [sample])
    const loaded = await loadCardNotes('card-abc')
    expect(loaded).toEqual([sample])
  })

  it('formats [media feedback <card> · N notes] with inline notes and sends via composer path', async () => {
    const notes: MediaNote[] = [
      {
        id: 'n1',
        card: 'call_99',
        target: {
          selector: {
            type: 'FragmentSelector',
            conformsTo: 'http://www.w3.org/TR/media-frags/',
            value: 'xywh=percent:10,20,30,40',
          },
        },
        body: { text: 'Brighten background', tags: ['color'] },
        author: 'user',
        created: '2026-12-04T12:00:00.000Z',
      },
    ]

    const msg = formatMediaFeedbackMessage('call_99', notes)
    expect(msg).toContain('[media feedback call_99 · 1 notes]')
    expect(msg).toContain('Brighten background')
    expect(msg).toContain('[color]')
    expect(msg).toContain('xywh=percent:10,20,30,40')

    // Idle session -> markSent + send_input
    const deps: ChatSendDeps = {
      send_input: vi.fn(async () => 'ok'),
      steer: vi.fn(async () => 'ok'),
      isRunning: vi.fn(() => false),
      markSent: vi.fn(),
      unmarkSent: vi.fn(),
      queueInput: vi.fn(),
      followBottom: vi.fn(),
    }

    await sendMediaFeedbackToChat('sess-1', 'call_99', notes, deps)
    expect(deps.followBottom).toHaveBeenCalledWith('sess-1')
    expect(deps.markSent).toHaveBeenCalledWith('sess-1', msg, [])
    expect(deps.send_input).toHaveBeenCalledWith('sess-1', msg, [], null, expect.any(String))
    expect(deps.steer).not.toHaveBeenCalled()

    // Running session -> queueInput + steer
    const runningDeps: ChatSendDeps = {
      ...deps,
      send_input: vi.fn(async () => 'ok'),
      steer: vi.fn(async () => 'ok'),
      isRunning: vi.fn(() => true),
      queueInput: vi.fn(),
    }
    await sendMediaFeedbackToChat('sess-1', 'call_99', notes, runningDeps)
    expect(runningDeps.queueInput).toHaveBeenCalledWith('sess-1', expect.any(String), msg)
    expect(runningDeps.steer).toHaveBeenCalledWith('sess-1', msg, expect.any(String), [])
    expect(runningDeps.send_input).not.toHaveBeenCalled()
  })
})

describe('extractImageMediaSpec', () => {
  const baseArtifact = (overrides: Partial<MediaArtifact> = {}): MediaArtifact => ({
    id: 'sha1',
    call_id: 'call_1',
    session: 's1',
    name: 'render.png',
    title: 'Render',
    kind: 'image',
    mime: 'image/png',
    bytes: 1024,
    path: '/tmp/render.png',
    origin: null,
    pages: null,
    preview: null,
    source: null,
    version: 1,
    created_at: 100,
    project: null,
    ...overrides,
  })

  it('detects compare mode from compare_to', () => {
    const spec = extractImageMediaSpec(baseArtifact(), { path: '/tmp/after.png', compare_to: '/tmp/before.png' })
    expect(spec.mode).toBe('compare')
    expect(spec.compareTo?.path).toBe('/tmp/before.png')
  })

  it('detects gallery mode from show{paths:[...]}', () => {
    const spec = extractImageMediaSpec(baseArtifact(), { paths: ['/a.png', '/b.png', '/c.png'] })
    expect(spec.mode).toBe('gallery')
    expect(spec.items.map((i) => i.path)).toEqual(['/a.png', '/b.png', '/c.png'])
  })

  it('detects gallery mode from Lane A MediaMeta.items', () => {
    const spec = extractImageMediaSpec(
      baseArtifact({
        media: {
          group: 'gallery-1',
          items: [
            { path: '/art/1.png', name: '1.png', mime: 'image/png', bytes: 100, width: 800, height: 600 },
            { path: '/art/2.png', name: '2.png', mime: 'image/png', bytes: 200, width: 800, height: 600 },
          ],
        },
      }),
    )
    expect(spec.mode).toBe('gallery')
    expect(spec.group).toBe('gallery-1')
    expect(spec.items.map((i) => i.path)).toEqual(['/art/1.png', '/art/2.png'])
  })

  it('detects gallery mode from MediaMeta.group across session artifacts', () => {
    const a1 = baseArtifact({ call_id: 'c1', path: '/g1.png', created_at: 10, media: { group: 'batch-1' } })
    const a2 = baseArtifact({ call_id: 'c2', path: '/g2.png', created_at: 20, media: { group: 'batch-1' } })
    const spec = extractImageMediaSpec(a2, undefined, [a1, a2])
    expect(spec.mode).toBe('gallery')
    expect(spec.items.map((i) => i.path)).toEqual(['/g1.png', '/g2.png'])
    expect(spec.initialIndex).toBe(1)
  })
})
