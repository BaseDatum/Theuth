import '../settings/test-dom'
import { BlockNoteEditor } from '@blocknote/core'
import { BlockNoteView } from '@blocknote/shadcn'
import { links, schema } from '@theuth/documents/schema'
import { TextSelection } from 'prosemirror-state'
import { act, createElement } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'

const saveBlobMock = vi.hoisted(() => vi.fn())
const triggerDownloadMock = vi.hoisted(() => vi.fn())
const readBytesMock = vi.hoisted(() => vi.fn())
const isLocalMock = vi.hoisted(() => vi.fn(() => false))
const containerMock = vi.hoisted(() => vi.fn(() => 'web'))
const isMobileMock = vi.hoisted(() => vi.fn(() => false))
const openLinkMock = vi.hoisted(() => vi.fn())

vi.mock('@/lib/files', async (actual) => {
  const mod = await actual<typeof import('@/lib/files')>()
  return {
    ...mod,
    saveBlob: saveBlobMock,
    triggerDownload: triggerDownloadMock,
    readBytes: readBytesMock,
    isLocal: isLocalMock,
  }
})
vi.mock('@/lib/open-link', () => ({ openLink: openLinkMock }))
vi.mock('@/lib/platform', async (actual) => {
  const mod = await actual<typeof import('@/lib/platform')>()
  return {
    ...mod,
    container: containerMock,
    isMobile: isMobileMock,
  }
})

import type { Api } from '@/rpc/bindings/client'
import { createLinkPopoverTrigger } from './editorShortcuts'
import { NoteFormattingToolbar, copyImageToClipboard, downloadNoteBlockFile, normalizeLinkHref } from './NoteFormattingToolbar'

afterEach(() => {
  vi.unstubAllGlobals()
  vi.clearAllMocks()
  containerMock.mockReturnValue('web')
  isMobileMock.mockReturnValue(false)
  isLocalMock.mockReturnValue(false)
})

describe('normalizeLinkHref', () => {
  test('preserves https, http, theuth, mailto, and code links; prefixes bare domains; rejects javascript:', () => {
    expect(normalizeLinkHref('https://example.com/a_b')).toBe('https://example.com/a_b')
    expect(normalizeLinkHref('theuth://notes/abc123')).toBe('theuth://notes/abc123')
    expect(normalizeLinkHref('mailto:sky@example.com')).toBe('mailto:sky@example.com')
    expect(normalizeLinkHref('code:src/main.rs#L10')).toBe('code:src/main.rs#L10')
    expect(normalizeLinkHref('example.com/docs')).toBe('https://example.com/docs')
    expect(normalizeLinkHref('   ')).toBe('')
    expect(normalizeLinkHref('javascript:alert(1)')).toBe('')
  })
})

describe('copyImageToClipboard', () => {
  test('starts navigator.clipboard.write synchronously with a ClipboardItem promise before the image blob resolves', async () => {
    const events: string[] = []
    let resolveBlob!: (b: Blob) => void
    const deferred = new Promise<Blob>((r) => {
      resolveBlob = r
    })

    const receivedItems: Array<{ data: Record<string, Promise<Blob>> }> = []
    class FakeClipboardItem {
      data: Record<string, Promise<Blob>>
      constructor(data: Record<string, Promise<Blob>>) {
        this.data = data
        events.push('ClipboardItem')
      }
    }
    const write = vi.fn(async (items: FakeClipboardItem[]) => {
      events.push('clipboard.write')
      receivedItems.push(...items)
      await items[0]!.data['image/png']
    })

    vi.stubGlobal('ClipboardItem', FakeClipboardItem)
    vi.stubGlobal('navigator', { clipboard: { write } })

    const promise = copyImageToClipboard(() => {
      events.push('loadBlob')
      return deferred
    })

    // Synchronous order: loadBlob -> ClipboardItem -> clipboard.write ALL happened before deferred resolved!
    expect(events).toEqual(['loadBlob', 'ClipboardItem', 'clipboard.write'])
    expect(write).toHaveBeenCalledTimes(1)

    const png = new Blob([new Uint8Array([137, 80, 78, 71])], { type: 'image/png' })
    resolveBlob(png)
    await promise

    expect(await receivedItems[0]!.data['image/png']).toBe(png)
  })
})

describe('downloadNoteBlockFile', () => {
  test('on web, resolves attachments/... via resolveFileUrl and calls triggerDownload with original filename', async () => {
    const resolveFileUrl = vi.fn(async () => 'blob:http://localhost/img-1')
    await downloadNoteBlockFile({
      url: 'attachments/abc123.png',
      name: 'diagram.png',
      kind: 'image',
      resolveFileUrl,
      api: null,
      active: 'local',
    })
    expect(resolveFileUrl).toHaveBeenCalledWith('attachments/abc123.png')
    expect(triggerDownloadMock).toHaveBeenCalledWith('blob:http://localhost/img-1', 'diagram.png')
    expect(saveBlobMock).not.toHaveBeenCalled()
  })

  test('on desktop Tauri with local daemon, reads bytes and saves via saveBlob (never window.open)', async () => {
    containerMock.mockReturnValue('macos')
    isLocalMock.mockReturnValue(true)
    const api = {} as Api
    readBytesMock.mockResolvedValue(new Uint8Array([1, 2, 3]))
    const openSpy = vi.fn()
    vi.stubGlobal('open', openSpy)

    await downloadNoteBlockFile({
      url: 'attachments/deadbeef.pdf',
      name: 'Spec Final.pdf',
      kind: 'file',
      api,
      active: 'local',
    })

    expect(readBytesMock).toHaveBeenCalledWith(api, 'attachments/deadbeef.pdf')
    expect(saveBlobMock).toHaveBeenCalledTimes(1)
    expect(saveBlobMock.mock.calls[0]?.[0]).toBe(api)
    expect(saveBlobMock.mock.calls[0]?.[2]).toBe('Spec Final')
    expect(saveBlobMock.mock.calls[0]?.[3]).toBe('pdf')
    expect(openSpy).not.toHaveBeenCalled()
  })

  test('on web, falls back to the system browser (openLink forceSystem) when CORS blocks fetching an external http URL', async () => {
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new TypeError('CORS')))
    await downloadNoteBlockFile({
      url: 'https://cdn.example.com/photo.png',
      name: 'photo.png',
      kind: 'image',
      api: null,
      active: 'local',
    })
    expect(openLinkMock).toHaveBeenCalledWith('https://cdn.example.com/photo.png', { forceSystem: true })
  })
})

describe('NoteFormattingToolbar component', () => {
  test('renders inline code button, shortcut-hinted aria-labels, and opens link popover via linkTrigger', async () => {
    const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
    Object.defineProperty(navigator, 'platform', { configurable: true, value: 'MacIntel' })
    const trigger = createLinkPopoverTrigger()
    const editor = BlockNoteEditor.create({
      schema,
      links,
      initialContent: [{ type: 'paragraph', content: 'hello world' }],
    })
    const host = document.createElement('div')
    document.body.appendChild(host)
    const root = createRoot(host)

    try {
      await act(async () => {
        root.render(
          createElement(
            BlockNoteView,
            { editor: editor as never, formattingToolbar: false, slashMenu: false, sideMenu: false, linkToolbar: false, tableHandles: false },
            createElement(NoteFormattingToolbar, { linkTrigger: trigger }),
          ),
        )
      })

      let textStart = -1
      editor.prosemirrorState.doc.descendants((node, pos) => {
        if (textStart === -1 && node.isText) textStart = pos
      })
      await act(async () => {
        editor.prosemirrorView.dispatch(
          editor.prosemirrorState.tr.setSelection(TextSelection.create(editor.prosemirrorState.doc, textStart, textStart + 5)),
        )
      })

      const boldBtn = host.querySelector<HTMLButtonElement>('[data-test="bold"]')!
      const strikeBtn = host.querySelector<HTMLButtonElement>('[data-test="strike"]')!
      const codeBtn = host.querySelector<HTMLButtonElement>('[data-test="code"]')!
      const linkBtn = host.querySelector<HTMLButtonElement>('[data-test="createLink"]')!

      expect(boldBtn.getAttribute('aria-label')).toBe('Bold ⌘B')
      expect(strikeBtn.getAttribute('aria-label')).toBe('Strikethrough ⇧⌘X')
      expect(codeBtn.getAttribute('aria-label')).toBe('Inline code ⌘E')
      expect(linkBtn.getAttribute('aria-label')).toBe('Create link ⌘K')

      // Clicking the inline code button toggles code style on the selection
      await act(async () => {
        codeBtn.click()
      })
      expect(editor.getActiveStyles().code).toBe(true)

      // Triggering linkTrigger opens the link popover input
      await act(async () => {
        trigger.requestOpen()
      })
      const urlInput = document.body.querySelector<HTMLInputElement>('input[name="url"]')
      expect(urlInput).toBeTruthy()
    } finally {
      await act(async () => root.unmount())
      host.remove()
      if (origPlatform) Object.defineProperty(Navigator.prototype, 'platform', origPlatform)
    }
  })

  test('renders Copy image and Download image buttons when an image block is selected', async () => {
    const editor = BlockNoteEditor.create({
      schema,
      links,
      initialContent: [{ type: 'image', props: { url: 'https://example.com/cat.png', name: 'cat.png' } }],
    })
    const host = document.createElement('div')
    document.body.appendChild(host)
    const root = createRoot(host)

    try {
      await act(async () => {
        root.render(
          createElement(
            BlockNoteView,
            { editor: editor as never, formattingToolbar: false, slashMenu: false, sideMenu: false, linkToolbar: false, tableHandles: false },
            createElement(NoteFormattingToolbar, {}),
          ),
        )
      })

      expect(host.querySelector('[data-test="copyImage"]')?.getAttribute('aria-label')).toBe('Copy image')
      expect(host.querySelector('[data-test="downloadFile"]')?.getAttribute('aria-label')).toBe('Download image')
    } finally {
      await act(async () => root.unmount())
      host.remove()
    }
  })
})
