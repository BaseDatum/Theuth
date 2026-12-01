import '../settings/test-dom'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import { SLASH_KEYS, filterNoteSlashItems } from './Editor'
import {
  type BlockLike,
  type InsertableEditor,
  createNoteImageResolver,
  createNoteImageUploader,
  createNotePasteHandler,
  extractTransferFiles,
  handleNoteFileDrop,
  imageExtFor,
  insertNoteImages,
  isAttachmentPath,
  isImageFile,
} from './noteImages'

const pinMock = vi.hoisted(() => vi.fn())
const unpinMock = vi.hoisted(() => vi.fn())
vi.mock('@/lib/files', async (actual) => {
  const mod = await actual<typeof import('@/lib/files')>()
  return {
    ...mod,
    pin: pinMock,
    unpin: unpinMock,
  }
})

import { imageBlock } from './ImageBlock'

afterEach(() => {
  vi.restoreAllMocks()
  pinMock.mockReset()
  unpinMock.mockReset()
})

function makeFakeEditor(initial: BlockLike[] = [{ id: 'p1', type: 'paragraph', content: [] }]) {
  const blocks = [...initial]
  let seq = 1
  const editor: InsertableEditor & { blocks: BlockLike[] } = {
    blocks,
    isEditable: true,
    get document() {
      return blocks
    },
    getBlock(id: string) {
      return blocks.find((b) => b.id === id)
    },
    removeBlocks(ids: string[]) {
      for (const id of ids) {
        const i = blocks.findIndex((b) => b.id === id)
        if (i >= 0) blocks.splice(i, 1)
      }
    },
    getTextCursorPosition() {
      return { block: blocks[0]! }
    },
    insertBlocks(newBlocks, ref, placement = 'after') {
      const refId = typeof ref === 'string' ? ref : ref.id
      const idx = blocks.findIndex((b) => b.id === refId)
      const at = idx < 0 ? blocks.length : placement === 'before' ? idx : idx + 1
      const created = newBlocks.map((b) => ({
        id: `b${++seq}`,
        type: String(b.type ?? 'paragraph'),
        props: b.props as Record<string, unknown> | undefined,
        content: b.content,
      }))
      blocks.splice(at, 0, ...created)
      return created
    },
    updateBlock(block, update) {
      const id = typeof block === 'string' ? block : block.id
      const existing = blocks.find((b) => b.id === id)
      if (!existing) throw new Error(`Block ${id} not found`)
      Object.assign(existing, update, {
        props: { ...(existing as { props?: Record<string, unknown> }).props, ...(update.props as Record<string, unknown> | undefined) },
      })
      return existing
    },
  }
  return editor
}

describe('path and file predicates', () => {
  test('isAttachmentPath accepts only clean relative attachments/... paths', () => {
    expect(isAttachmentPath('attachments/a1b2c3d4e5f60708.png')).toBe(true)
    expect(isAttachmentPath('attachments/sub/file.webp')).toBe(true)
    expect(isAttachmentPath('')).toBe(false)
    expect(isAttachmentPath('attachments/')).toBe(false)
    expect(isAttachmentPath('attachments/../secret.png')).toBe(false)
    expect(isAttachmentPath('attachments/a\\b.png')).toBe(false)
    expect(isAttachmentPath('https://example.com/attachments/a.png')).toBe(false)
    expect(isAttachmentPath('theuth://attachments/a.png')).toBe(false)
    expect(isAttachmentPath('/Users/sky/.theuth/attachments/a.png')).toBe(false)
  })

  test('isImageFile matches image/* MIME types and extensionless-MIME image filenames', () => {
    expect(isImageFile(new File(['x'], 'shot.png', { type: 'image/png' }))).toBe(true)
    expect(isImageFile(new File(['x'], '', { type: 'image/webp' }))).toBe(true)
    expect(isImageFile(new File(['x'], 'photo.jpg', { type: '' }))).toBe(true)
    expect(isImageFile(new File(['x'], 'doc.pdf', { type: 'application/pdf' }))).toBe(false)
    expect(isImageFile(new File(['x'], 'notes.txt', { type: 'text/plain' }))).toBe(false)
    expect(isImageFile(new File(['x'], 'archive.zip', { type: '' }))).toBe(false)
  })

  test('imageExtFor produces safe alphanumeric extensions for named and unnamed images', () => {
    expect(imageExtFor(new File(['x'], 'shot.PNG', { type: 'image/png' }))).toBe('png')
    expect(imageExtFor(new File(['x'], 'image', { type: 'image/png' }))).toBe('png')
    expect(imageExtFor(new File(['x'], '', { type: 'image/jpeg' }))).toBe('jpg')
    expect(imageExtFor(new File(['x'], '', { type: 'image/svg+xml' }))).toBe('svg')
    expect(imageExtFor(new File(['x'], '', { type: 'image/webp' }))).toBe('webp')
  })

  test('extractTransferFiles prefers items over files and falls back to files', () => {
    const f1 = new File(['a'], 'a.png', { type: 'image/png' })
    const f2 = new File(['b'], 'b.png', { type: 'image/png' })
    expect(
      extractTransferFiles({
        items: [{ kind: 'file', getAsFile: () => f1 }, { kind: 'string', getAsFile: () => null }],
        files: [f2],
      }),
    ).toEqual([f1])
    expect(extractTransferFiles({ items: [], files: [f2] })).toEqual([f2])
    expect(extractTransferFiles(null)).toEqual([])
  })
})

describe('createNoteImageUploader', () => {
  test('uploads image/* via putAttachment, seeds cache with normalized path, and returns relative attachments/... path', async () => {
    const api = {} as Api
    const put = vi.fn(async () => '/Users/sky/.theuth/attachments/deadbeef12345678.png')
    const seed = vi.fn()
    const notifyError = vi.fn()
    const editor = makeFakeEditor()

    const upload = createNoteImageUploader({
      getApi: () => api,
      getEditor: () => editor,
      notifyError,
      put,
      seed,
    })

    const file = new File(['png'], 'screenshot.png', { type: 'image/png' })
    const url = await upload(file, 'p1')

    expect(url).toBe('attachments/deadbeef12345678.png')
    expect(put).toHaveBeenCalledWith(api, file, 'png')
    expect(seed).toHaveBeenCalledWith('attachments/deadbeef12345678.png', file)
    expect(notifyError).not.toHaveBeenCalled()
    expect(editor.getBlock('p1')).toBeDefined()
  })

  test('rejects non-image files, notifies error, and removes placeholder block', async () => {
    const notifyError = vi.fn()
    const put = vi.fn()
    const editor = makeFakeEditor([{ id: 'img1', type: 'image' }])

    const upload = createNoteImageUploader({
      getApi: () => ({}) as Api,
      getEditor: () => editor,
      notifyError,
      put,
    })

    const pdf = new File(['%PDF'], 'spec.pdf', { type: 'application/pdf' })
    await expect(upload(pdf, 'img1')).rejects.toThrow(/Only image files/)
    expect(put).not.toHaveBeenCalled()
    expect(notifyError).toHaveBeenCalledWith('Only image files can be inserted into notes')
    expect(editor.getBlock('img1')).toBeUndefined()
  })

  test('fails cleanly when offline (api is null), notifies error, and removes placeholder block', async () => {
    const notifyError = vi.fn()
    const editor = makeFakeEditor([{ id: 'img1', type: 'image' }])

    const upload = createNoteImageUploader({
      getApi: () => null,
      getEditor: () => editor,
      notifyError,
    })

    const file = new File(['png'], 'shot.png', { type: 'image/png' })
    await expect(upload(file, 'img1')).rejects.toThrow(/Not connected/)
    expect(notifyError).toHaveBeenCalledWith('Not connected — could not upload image')
    expect(editor.getBlock('img1')).toBeUndefined()
  })

  test('notifies error and removes empty placeholder block when putAttachment fails (e.g. >5 MiB cap)', async () => {
    const notifyError = vi.fn()
    const editor = makeFakeEditor([{ id: 'img1', type: 'image', props: { url: '' } }])
    const put = vi.fn(async () => {
      throw new Error('attachment is 6000000 bytes; the cap for .png is 5242880')
    })

    const upload = createNoteImageUploader({
      getApi: () => ({}) as Api,
      getEditor: () => editor,
      notifyError,
      put,
    })

    const file = new File(['big'], 'huge.png', { type: 'image/png' })
    await expect(upload(file, 'img1')).rejects.toThrow(/cap for \.png/)
    expect(notifyError).toHaveBeenCalledWith('attachment is 6000000 bytes; the cap for .png is 5242880')
    expect(editor.getBlock('img1')).toBeUndefined()
  })

  test('failed Replace upload notifies error and keeps existing populated image block intact', async () => {
    const notifyError = vi.fn()
    const editor = makeFakeEditor([{ id: 'img1', type: 'image', props: { url: 'attachments/existing12345678.png', name: 'old.png' } }])
    const put = vi.fn(async () => {
      throw new Error('attachment is 6000000 bytes; the cap for .png is 5242880')
    })

    const upload = createNoteImageUploader({
      getApi: () => ({}) as Api,
      getEditor: () => editor,
      notifyError,
      put,
    })

    const file = new File(['big'], 'replacement.png', { type: 'image/png' })
    await expect(upload(file, 'img1')).rejects.toThrow(/cap for \.png/)
    expect(notifyError).toHaveBeenCalledWith('attachment is 6000000 bytes; the cap for .png is 5242880')
    expect(editor.getBlock('img1')?.props?.url).toBe('attachments/existing12345678.png')
  })

  test('cancelled file picker (missing file) returns empty patch without error toast or block removal', async () => {
    const notifyError = vi.fn()
    const put = vi.fn()
    const editor = makeFakeEditor([
      { id: 'empty1', type: 'image', props: { url: '' } },
      { id: 'img1', type: 'image', props: { url: 'attachments/existing12345678.png' } },
    ])

    const upload = createNoteImageUploader({
      getApi: () => ({}) as Api,
      getEditor: () => editor,
      notifyError,
      put,
    })

    expect(await upload(undefined as unknown as File, 'empty1')).toEqual({})
    expect(await upload(undefined as unknown as File, 'img1')).toEqual({})
    expect(put).not.toHaveBeenCalled()
    expect(notifyError).not.toHaveBeenCalled()
    expect(editor.getBlock('empty1')).toBeDefined()
    expect(editor.getBlock('img1')?.props?.url).toBe('attachments/existing12345678.png')
  })
})

describe('createNoteImageResolver', () => {
  test('resolves attachments/... via resolveFile and passes http(s)/blob URLs through', async () => {
    const api = {} as Api
    const resolve = vi.fn(async () => 'blob:http://localhost/abc')
    const resolveUrl = createNoteImageResolver({
      getApi: () => api,
      getActive: () => 'local',
      resolve,
    })

    expect(await resolveUrl('attachments/abc123.png')).toBe('blob:http://localhost/abc')
    expect(resolve).toHaveBeenCalledWith(api, 'attachments/abc123.png', 'local')

    expect(await resolveUrl('https://example.com/a.png')).toBe('https://example.com/a.png')
    expect(await resolveUrl('http://example.com/a.png')).toBe('http://example.com/a.png')
    expect(await resolveUrl('blob:http://localhost/existing')).toBe('blob:http://localhost/existing')
    expect(await resolveUrl('')).toBe('')
    expect(resolve).toHaveBeenCalledTimes(1)
  })

  test('returns empty string without rejecting when offline or resolveFile fails', async () => {
    const offline = createNoteImageResolver({
      getApi: () => null,
      getActive: () => 'local',
    })
    expect(await offline('attachments/abc.png')).toBe('')

    const failing = createNoteImageResolver({
      getApi: () => ({}) as Api,
      getActive: () => 'remote',
      resolve: vi.fn(() => Promise.reject(new Error('not connected'))),
    })
    expect(await failing('attachments/abc.png')).toBe('')
  })
})

describe('pasteHandler and drop handler', () => {
  test('text/HTML/markdown paste delegates to defaultPasteHandler unchanged', () => {
    const paste = createNotePasteHandler()
    const editor = makeFakeEditor()
    editor.uploadFile = vi.fn(async () => 'attachments/a.png')
    const defaultPasteHandler = vi.fn(() => true)

    const handled = paste({
      event: { clipboardData: { types: ['text/plain', 'text/html'], files: [], items: [] } },
      editor,
      defaultPasteHandler,
    })

    expect(handled).toBe(true)
    expect(defaultPasteHandler).toHaveBeenCalledTimes(1)
  })

  test('non-image clipboard files are ignored without crashing or calling defaultPasteHandler', () => {
    const paste = createNotePasteHandler()
    const editor = makeFakeEditor()
    editor.uploadFile = vi.fn(async () => 'attachments/a.png')
    const defaultPasteHandler = vi.fn(() => true)
    const pdf = new File(['%PDF'], 'report.pdf', { type: 'application/pdf' })

    const handled = paste({
      event: { clipboardData: { types: ['Files'], files: [pdf] } },
      editor,
      defaultPasteHandler,
    })

    expect(handled).toBe(true)
    expect(defaultPasteHandler).not.toHaveBeenCalled()
    expect(editor.uploadFile).not.toHaveBeenCalled()
    expect(editor.blocks).toHaveLength(1)
    expect(editor.blocks[0]!.type).toBe('paragraph')
  })

  test('mixed image and non-image paste inserts only images and ignores non-images', async () => {
    const editor = makeFakeEditor([{ id: 'p1', type: 'paragraph', content: [{ type: 'text', text: 'hello' }] }])
    const upload = vi.fn(async () => 'attachments/a1b2c3d4e5f60708.png')
    editor.uploadFile = upload

    const png = new File(['png'], 'clip.png', { type: 'image/png' })
    const pdf = new File(['pdf'], 'ignore.pdf', { type: 'application/pdf' })
    await insertNoteImages(editor, [pdf, png])

    expect(upload).toHaveBeenCalledTimes(1)
    expect(upload).toHaveBeenCalledWith(png, 'b2')
    expect(editor.blocks.map((b) => b.type)).toEqual(['paragraph', 'image'])
    expect((editor.blocks[1] as { props?: Record<string, unknown> }).props).toEqual({
      name: 'clip.png',
      url: 'attachments/a1b2c3d4e5f60708.png',
    })
  })

  test('failed upload during insertNoteImages leaves no placeholder block and does not reject', async () => {
    const editor = makeFakeEditor([{ id: 'p1', type: 'paragraph', content: [{ type: 'text', text: 'keep' }] }])
    const notifyError = vi.fn()
    editor.uploadFile = createNoteImageUploader({
      getApi: () => ({}) as Api,
      getEditor: () => editor,
      notifyError,
      put: vi.fn(async () => {
        throw new Error('too big')
      }),
    })

    await expect(insertNoteImages(editor, [new File(['big'], 'big.png', { type: 'image/png' })])).resolves.toBeUndefined()
    expect(notifyError).toHaveBeenCalledWith('too big')
    expect(editor.blocks.map((b) => b.id)).toEqual(['p1'])
  })

  test('handleNoteFileDrop ignores non-file drags and blocks non-image file drops cleanly', () => {
    const editor = makeFakeEditor()
    editor.uploadFile = vi.fn(async () => 'attachments/a.png')

    const nonFileEvent = {
      dataTransfer: { types: ['text/plain'], files: [] },
      clientX: 0,
      clientY: 0,
      preventDefault: vi.fn(),
      stopPropagation: vi.fn(),
    }
    expect(handleNoteFileDrop(nonFileEvent, editor)).toBe(false)
    expect(nonFileEvent.preventDefault).not.toHaveBeenCalled()

    const pdfEvent = {
      dataTransfer: { types: ['Files'], files: [new File(['pdf'], 'a.pdf', { type: 'application/pdf' })] },
      clientX: 0,
      clientY: 0,
      preventDefault: vi.fn(),
      stopPropagation: vi.fn(),
    }
    expect(handleNoteFileDrop(pdfEvent, editor)).toBe(true)
    expect(pdfEvent.preventDefault).toHaveBeenCalledTimes(1)
    expect(pdfEvent.stopPropagation).toHaveBeenCalledTimes(1)
    expect(editor.uploadFile).not.toHaveBeenCalled()
  })
})

describe('imageBlock LRU pinning', () => {
  test('pins attachments/... while mounted and unpins on destroy; skips pinning for http URLs and guest mode', () => {
    const makeBlock = (url: string) => ({
      id: 'img1',
      type: 'image' as const,
      props: {
        textAlignment: 'left' as const,
        backgroundColor: 'default',
        name: 'shot.png',
        url,
        caption: '',
        showPreview: true,
        previewWidth: 320,
      },
      content: undefined,
      children: [],
    })

    const ownerEditor = {
      resolveFileUrl: vi.fn(async () => 'blob:http://localhost/pinned'),
      isEditable: true,
      onUploadStart: () => () => {},
      dictionary: { file_blocks: { image: { add_button_text: 'Add image' } } },
    } as unknown as Parameters<typeof imageBlock.implementation.render>[1]

    const view = imageBlock.implementation.render.call(
      { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: imageBlock.config.propSchema } as never,
      makeBlock('attachments/abc123.png'),
      ownerEditor,
    )
    expect(pinMock).toHaveBeenCalledWith('attachments/abc123.png')
    expect(unpinMock).not.toHaveBeenCalled()
    view.destroy?.()
    expect(unpinMock).toHaveBeenCalledWith('attachments/abc123.png')

    pinMock.mockReset()
    unpinMock.mockReset()

    // External URL: never pinned.
    const httpView = imageBlock.implementation.render.call(
      { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: imageBlock.config.propSchema } as never,
      makeBlock('https://example.com/x.png'),
      ownerEditor,
    )
    httpView.destroy?.()
    expect(pinMock).not.toHaveBeenCalled()
    expect(unpinMock).not.toHaveBeenCalled()

    // Guest editor (no resolveFileUrl): never pinned.
    const guestEditor = { ...ownerEditor, resolveFileUrl: undefined } as unknown as Parameters<typeof imageBlock.implementation.render>[1]
    const guestView = imageBlock.implementation.render.call(
      { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: imageBlock.config.propSchema } as never,
      makeBlock('attachments/abc123.png'),
      guestEditor,
    )
    guestView.destroy?.()
    expect(pinMock).not.toHaveBeenCalled()
    expect(unpinMock).not.toHaveBeenCalled()
  })
})

describe('slash menu image item', () => {
  test('owner mode includes image in SLASH_KEYS and filtered slash menu; guest mode omits image', () => {
    expect(SLASH_KEYS.image).toBe(true)
    const defaults = [
      { key: 'paragraph' },
      { key: 'heading' },
      { key: 'image' },
      { key: 'video' },
      { key: 'audio' },
      { key: 'file' },
      { key: 'emoji' },
    ]
    expect(filterNoteSlashItems(defaults, true).map((i) => i.key)).toEqual(['paragraph', 'heading', 'image'])
    expect(filterNoteSlashItems(defaults, false).map((i) => i.key)).toEqual(['paragraph', 'heading'])
  })
})
