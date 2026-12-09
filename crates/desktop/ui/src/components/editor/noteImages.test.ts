import '../settings/test-dom'
import { BlockNoteEditor } from '@blocknote/core'
import { links, schema } from '@theuth/documents/schema'
import { TextSelection } from 'prosemirror-state'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type { Api } from '@/rpc/bindings/client'
import { SLASH_KEYS, filterNoteSlashItems } from './Editor'
import {
  type BlockLike,
  type InsertableEditor,
  MAX_AUDIO_BYTES,
  MAX_FILE_BYTES,
  MAX_IMAGE_BYTES,
  MAX_PDF_BYTES,
  createNoteImageResolver,
  createNoteImageUploader,
  createNotePasteHandler,
  extractTransferFiles,
  fileExtFor,
  handleNoteFileDrop,
  hasMeaningfulHtml,
  imageExtFor,
  insertNoteFiles,
  insertNoteImages,
  isAttachmentPath,
  isImageFile,
  maxBytesForFile,
  parseSingleBareUrl,
  sanitizeExt,
} from './noteImages'

const pinMock = vi.hoisted(() => vi.fn())
const unpinMock = vi.hoisted(() => vi.fn())
const fileSizeMock = vi.hoisted(() => vi.fn<(path: string) => number | undefined>(() => undefined))
const triggerDownloadMock = vi.hoisted(() => vi.fn())
const openLinkMock = vi.hoisted(() => vi.fn())
vi.mock('@/lib/files', async (actual) => {
  const mod = await actual<typeof import('@/lib/files')>()
  return {
    ...mod,
    pin: pinMock,
    unpin: unpinMock,
    fileSize: fileSizeMock,
    triggerDownload: triggerDownloadMock,
  }
})
vi.mock('@/lib/open-link', () => ({ openLink: openLinkMock }))
vi.mock('@/lib/platform', async (actual) => {
  const mod = await actual<typeof import('@/lib/platform')>()
  return {
    ...mod,
  }
})

import { fileBlock } from './FileBlock'
import { imageBlock } from './ImageBlock'

afterEach(() => {
  vi.restoreAllMocks()
  pinMock.mockReset()
  unpinMock.mockReset()
  fileSizeMock.mockReset()
  fileSizeMock.mockReturnValue(undefined)
  triggerDownloadMock.mockReset()
  openLinkMock.mockReset()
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

  test('sanitizeExt and fileExtFor enforce ASCII alphanumeric <=16 chars or empty', () => {
    expect(sanitizeExt('PDF')).toBe('pdf')
    expect(sanitizeExt('a-b!_1')).toBe('ab1')
    expect(sanitizeExt('---')).toBe('')
    expect(sanitizeExt('a'.repeat(16))).toBe('a'.repeat(16))
    expect(sanitizeExt('a'.repeat(17))).toBe('')

    expect(fileExtFor(new File(['x'], 'report.PDF', { type: 'application/pdf' }))).toBe('pdf')
    expect(fileExtFor(new File(['x'], 'archive.tar.gz', { type: 'application/gzip' }))).toBe('gz')
    expect(fileExtFor(new File(['x'], 'Makefile', { type: '' }))).toBe('')
    expect(fileExtFor(new File(['x'], 'LICENSE', { type: 'text/plain' }))).toBe('')
    expect(fileExtFor(new File(['x'], 'weird.a-b!', { type: '' }))).toBe('ab')
    expect(fileExtFor(new File(['x'], 'weird.---', { type: '' }))).toBe('')
    expect(fileExtFor(new File(['x'], 'doc.superlongextension12345', { type: '' }))).toBe('')
    expect(fileExtFor(new File(['x'], '', { type: 'application/pdf' }))).toBe('pdf')
    expect(fileExtFor(new File(['x'], '', { type: 'application/octet-stream' }))).toBe('')
    expect(fileExtFor(new File(['x'], '', { type: 'audio/mp4' }))).toBe('m4a')
    expect(fileExtFor(new File(['x'], '', { type: 'video/mp4' }))).toBe('mp4')
  })

  test('maxBytesForFile matches server caps per kind', () => {
    expect(maxBytesForFile(new File(['x'], 'a.png', { type: 'image/png' }), 'png').maxBytes).toBe(MAX_IMAGE_BYTES)
    expect(maxBytesForFile(new File(['x'], 'a.pdf', { type: 'application/pdf' }), 'pdf').maxBytes).toBe(MAX_PDF_BYTES)
    expect(maxBytesForFile(new File(['x'], 'a.mp3', { type: 'audio/mpeg' }), 'mp3').maxBytes).toBe(MAX_AUDIO_BYTES)
    expect(maxBytesForFile(new File(['x'], 'a.mp4', { type: 'video/mp4' }), 'mp4').maxBytes).toBe(MAX_AUDIO_BYTES)
    expect(maxBytesForFile(new File(['x'], 'a.zip', { type: 'application/zip' }), 'zip').maxBytes).toBe(MAX_FILE_BYTES)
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

  test('routes non-image files to file block preserving original name', async () => {
    const api = {} as Api
    const notifyError = vi.fn()
    const put = vi.fn(async () => '/Users/sky/.theuth/attachments/cafebabe12345678.pdf')
    const seed = vi.fn()
    const editor = makeFakeEditor([{ id: 'f1', type: 'file' }])

    const upload = createNoteImageUploader({
      getApi: () => api,
      getEditor: () => editor,
      notifyError,
      put,
      seed,
    })

    const pdf = new File(['%PDF'], 'Quarterly Spec (Final).pdf', { type: 'application/pdf' })
    const result = await upload(pdf, 'f1')
    expect(result).toEqual({
      type: 'file',
      props: { name: 'Quarterly Spec (Final).pdf', url: 'attachments/cafebabe12345678.pdf' },
    })
    expect(put).toHaveBeenCalledWith(api, pdf, 'pdf')
    expect(seed).toHaveBeenCalledWith('attachments/cafebabe12345678.pdf', pdf)
    expect(notifyError).not.toHaveBeenCalled()
    expect(editor.getBlock('f1')).toBeDefined()
  })

  test('routes image uploaded on a file block placeholder to an image block', async () => {
    const api = {} as Api
    const put = vi.fn(async () => '/Users/sky/.theuth/attachments/feedface12345678.png')
    const seed = vi.fn()
    const editor = makeFakeEditor([{ id: 'f1', type: 'file', props: { url: '' } }])

    const upload = createNoteImageUploader({
      getApi: () => api,
      getEditor: () => editor,
      notifyError: vi.fn(),
      put,
      seed,
    })

    const img = new File(['png'], 'diagram.png', { type: 'image/png' })
    expect(await upload(img, 'f1')).toEqual({
      type: 'image',
      props: { name: 'diagram.png', url: 'attachments/feedface12345678.png' },
    })
  })

  test('enforces client-side size caps before calling putAttachment and cleans up empty placeholders', async () => {
    const makeSized = (name: string, type: string, size: number) => {
      const f = new File(['x'], name, { type })
      Object.defineProperty(f, 'size', { value: size })
      return f
    }

    const cases = [
      { file: makeSized('huge.png', 'image/png', MAX_IMAGE_BYTES + 1), expected: /5 MiB/ },
      { file: makeSized('long.mp3', 'audio/mpeg', MAX_AUDIO_BYTES + 1), expected: /16 MiB/ },
      { file: makeSized('giant.pdf', 'application/pdf', MAX_PDF_BYTES + 1), expected: /32 MiB/ },
      { file: makeSized('archive.zip', 'application/zip', MAX_FILE_BYTES + 1), expected: /32 MiB/ },
    ]

    for (const { file, expected } of cases) {
      const notifyError = vi.fn()
      const put = vi.fn()
      const editor = makeFakeEditor([{ id: 'tmp1', type: 'file', props: { url: '' } }])
      const upload = createNoteImageUploader({
        getApi: () => ({}) as Api,
        getEditor: () => editor,
        notifyError,
        put,
      })

      await expect(upload(file, 'tmp1')).rejects.toThrow(expected)
      expect(put).not.toHaveBeenCalled()
      expect(notifyError).toHaveBeenCalledWith(expect.stringMatching(expected))
      expect(editor.getBlock('tmp1')).toBeUndefined()
    }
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

  test('pasting a PDF or zip creates a file block and uploads it instead of ignoring it', async () => {
    const paste = createNotePasteHandler()
    const editor = makeFakeEditor()
    editor.uploadFile = vi.fn(async (file: File) => ({
      type: 'file',
      props: { name: file.name, url: `attachments/hash.${fileExtFor(file)}` },
    }))
    const defaultPasteHandler = vi.fn(() => true)
    const pdf = new File(['%PDF'], 'report.pdf', { type: 'application/pdf' })
    const zip = new File(['PK'], 'bundle.zip', { type: 'application/zip' })

    const handled = paste({
      event: { clipboardData: { types: ['Files'], files: [pdf, zip] } },
      editor,
      defaultPasteHandler,
    })

    expect(handled).toBe(true)
    expect(defaultPasteHandler).not.toHaveBeenCalled()
    await vi.waitFor(() => {
      expect(editor.uploadFile).toHaveBeenCalledTimes(2)
    })
    expect(editor.blocks.map((b) => b.type)).toEqual(['file', 'file'])
    expect(editor.blocks.map((b) => b.props)).toEqual([
      { name: 'report.pdf', url: 'attachments/hash.pdf' },
      { name: 'bundle.zip', url: 'attachments/hash.zip' },
    ])
  })

  test('mixed image and non-image insertion inserts images as image blocks and non-images as file blocks', async () => {
    const editor = makeFakeEditor([{ id: 'p1', type: 'paragraph', content: [{ type: 'text', text: 'hello' }] }])
    const upload = vi.fn(async (file: File) =>
      isImageFile(file)
        ? 'attachments/a1b2c3d4e5f60708.png'
        : { type: 'file', props: { name: file.name, url: `attachments/1122334455667788.${fileExtFor(file)}` } },
    )
    editor.uploadFile = upload

    const png = new File(['png'], 'clip.png', { type: 'image/png' })
    const pdf = new File(['pdf'], 'spec.pdf', { type: 'application/pdf' })
    const mp3 = new File(['mp3'], 'voice.mp3', { type: 'audio/mpeg' })
    await insertNoteFiles(editor, [pdf, png, mp3])

    expect(upload).toHaveBeenCalledTimes(3)
    expect(editor.blocks.map((b) => b.type)).toEqual(['paragraph', 'file', 'image', 'file'])
    expect(editor.blocks[1]?.props).toEqual({
      name: 'spec.pdf',
      url: 'attachments/1122334455667788.pdf',
    })
    expect(editor.blocks[2]?.props).toEqual({
      name: 'clip.png',
      url: 'attachments/a1b2c3d4e5f60708.png',
    })
    expect(editor.blocks[3]?.props).toEqual({
      name: 'voice.mp3',
      url: 'attachments/1122334455667788.mp3',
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

  test('handleNoteFileDrop ignores non-file drags and inserts mixed image + non-image dropped files', async () => {
    const editor = makeFakeEditor([{ id: 'p1', type: 'paragraph', content: [{ type: 'text', text: 'drop here' }] }])
    editor.uploadFile = vi.fn(async (file: File) =>
      isImageFile(file)
        ? 'attachments/img123.png'
        : { type: 'file', props: { name: file.name, url: 'attachments/doc456.pdf' } },
    )

    const nonFileEvent = {
      dataTransfer: { types: ['text/plain'], files: [] },
      clientX: 0,
      clientY: 0,
      preventDefault: vi.fn(),
      stopPropagation: vi.fn(),
    }
    expect(handleNoteFileDrop(nonFileEvent, editor)).toBe(false)
    expect(nonFileEvent.preventDefault).not.toHaveBeenCalled()

    const mixedEvent = {
      dataTransfer: {
        types: ['Files'],
        files: [
          new File(['pdf'], 'a.pdf', { type: 'application/pdf' }),
          new File(['png'], 'b.png', { type: 'image/png' }),
        ],
      },
      clientX: 0,
      clientY: 0,
      preventDefault: vi.fn(),
      stopPropagation: vi.fn(),
    }
    expect(handleNoteFileDrop(mixedEvent, editor)).toBe(true)
    expect(mixedEvent.preventDefault).toHaveBeenCalledTimes(1)
    expect(mixedEvent.stopPropagation).toHaveBeenCalledTimes(1)
    await vi.waitFor(() => {
      expect(editor.uploadFile).toHaveBeenCalledTimes(2)
    })
    expect(editor.blocks.map((b) => b.type)).toEqual(['paragraph', 'file', 'image'])
    expect(editor.blocks[1]?.props).toEqual({ name: 'a.pdf', url: 'attachments/doc456.pdf' })
    expect(editor.blocks[2]?.props).toEqual({ name: 'b.png', url: 'attachments/img123.png' })
  })

  test('hasMeaningfulHtml distinguishes image-only wrappers from rich document HTML', () => {
    expect(hasMeaningfulHtml('')).toBe(false)
    expect(hasMeaningfulHtml('   ')).toBe(false)
    expect(hasMeaningfulHtml('<meta charset="utf-8"><img src="https://example.com/a.png" alt="photo"/>')).toBe(false)
    expect(hasMeaningfulHtml('<html><body><!--StartFragment--><a href="https://example.com"><img src="a.png"></a><!--EndFragment--></body></html>')).toBe(false)
    expect(hasMeaningfulHtml('<figure><picture><source srcset="a.webp"><img src="a.png"></picture></figure>')).toBe(false)
    expect(hasMeaningfulHtml('<p>Hello <b>world</b></p>')).toBe(true)
    expect(hasMeaningfulHtml('<div><img src="a.png"> Caption text</div>')).toBe(true)
    expect(hasMeaningfulHtml('<table><tr><td></td></tr></table>')).toBe(true)
    expect(hasMeaningfulHtml('<hr>')).toBe(true)
  })

  test('parseSingleBareUrl accepts single URLs with underscores/asterisks and rejects prose or multiple URLs', () => {
    expect(parseSingleBareUrl('https://example.com/a_b_c?foo_bar=1&x=*y*')).toBe('https://example.com/a_b_c?foo_bar=1&x=*y*')
    expect(parseSingleBareUrl('  http://localhost:3000/a_b_c  ')).toBe('http://localhost:3000/a_b_c')
    expect(parseSingleBareUrl('theuth://notes/note_123')).toBe('theuth://notes/note_123')
    expect(parseSingleBareUrl('mailto:sky@example.com')).toBe('mailto:sky@example.com')
    expect(parseSingleBareUrl('https://a.com https://b.com')).toBeNull()
    expect(parseSingleBareUrl('Check https://example.com')).toBeNull()
    expect(parseSingleBareUrl('plain_text_not_url')).toBeNull()
    expect(parseSingleBareUrl('https://')).toBeNull()
  })

  test('Word-like paste with HTML + preview PNG keeps text and does NOT upload the preview PNG', () => {
    const paste = createNotePasteHandler()
    const editor = makeFakeEditor()
    editor.uploadFile = vi.fn(async () => 'attachments/preview.png')
    const defaultPasteHandler = vi.fn(() => true)
    const previewPng = new File(['png'], 'image.png', { type: 'image/png' })

    const handled = paste({
      event: {
        clipboardData: {
          types: ['text/plain', 'text/html', 'Files'],
          files: [previewPng],
          getData: (type: string) =>
            type === 'text/html'
              ? '<html><body><p>Quarterly <b>summary</b></p></body></html>'
              : type === 'text/plain'
                ? 'Quarterly summary'
                : '',
        },
      },
      editor,
      defaultPasteHandler,
    })

    expect(handled).toBe(true)
    expect(defaultPasteHandler).toHaveBeenCalledTimes(1)
    expect(editor.uploadFile).not.toHaveBeenCalled()
  })

  test('browser Copy Image (<img>-only HTML wrapper + PNG file, no plain text) uploads the image', async () => {
    const paste = createNotePasteHandler()
    const editor = makeFakeEditor()
    editor.uploadFile = vi.fn(async () => 'attachments/copied1234567890.png')
    const defaultPasteHandler = vi.fn(() => true)
    const copiedPng = new File(['png'], 'image.png', { type: 'image/png' })

    const handled = paste({
      event: {
        clipboardData: {
          types: ['text/html', 'Files'],
          files: [copiedPng],
          getData: (type: string) =>
            type === 'text/html' ? '<meta charset="utf-8"><img src="https://example.com/pic.png" alt="pic"/>' : '',
        },
      },
      editor,
      defaultPasteHandler,
    })

    expect(handled).toBe(true)
    expect(defaultPasteHandler).not.toHaveBeenCalled()
    await vi.waitFor(() => {
      expect(editor.uploadFile).toHaveBeenCalledTimes(1)
    })
    expect(editor.blocks[0]?.type).toBe('image')
    expect(editor.blocks[0]?.props?.url).toBe('attachments/copied1234567890.png')
  })

  test('bare URL with underscores inserts intact as a link without markdown mangling (real BlockNoteEditor)', () => {
    const url = 'https://example.com/a_b_c/foo_bar?x_y=*z*'
    const paste = createNotePasteHandler()
    const editor = BlockNoteEditor.create({
      schema,
      links,
      initialContent: [{ type: 'paragraph', content: '' }],
      pasteHandler: paste,
    })
    const host = document.createElement('div')
    document.body.appendChild(host)
    editor.mount(host)
    try {
      const defaultPasteHandler = vi.fn(() => true)
      const handled = paste({
        event: {
          clipboardData: {
            types: ['text/plain'],
            files: [],
            getData: (type: string) => (type === 'text/plain' ? url : ''),
          },
        },
        editor,
        defaultPasteHandler,
      })

      expect(handled).toBe(true)
      expect(defaultPasteHandler).not.toHaveBeenCalled()
      const block = editor.document[0]!
      expect(block.content).toEqual([
        {
          type: 'link',
          href: url,
          content: [{ type: 'text', text: url, styles: {} }],
        },
      ])
    } finally {
      editor.unmount()
      host.remove()
    }
  })

  test('bare URL pasted over a non-empty selection links the selected text (real BlockNoteEditor)', () => {
    const url = 'https://example.com/docs/my_guide_v2'
    const paste = createNotePasteHandler()
    const editor = BlockNoteEditor.create({
      schema,
      links,
      initialContent: [{ type: 'paragraph', content: 'read the guide now' }],
      pasteHandler: paste,
    })
    const host = document.createElement('div')
    document.body.appendChild(host)
    editor.mount(host)
    try {
      let textStart = -1
      editor.prosemirrorState.doc.descendants((node, pos) => {
        if (textStart === -1 && node.isText) textStart = pos
      })
      // Select "guide" (offset 9..14)
      editor.prosemirrorView.dispatch(
        editor.prosemirrorState.tr.setSelection(TextSelection.create(editor.prosemirrorState.doc, textStart + 9, textStart + 14)),
      )

      const defaultPasteHandler = vi.fn(() => true)
      const handled = paste({
        event: {
          clipboardData: {
            types: ['text/plain'],
            files: [],
            getData: (type: string) => (type === 'text/plain' ? url : ''),
          },
        },
        editor,
        defaultPasteHandler,
      })

      expect(handled).toBe(true)
      expect(defaultPasteHandler).not.toHaveBeenCalled()
      expect(editor.document[0]?.content).toEqual([
        { type: 'text', text: 'read the ', styles: {} },
        { type: 'link', href: url, content: [{ type: 'text', text: 'guide', styles: {} }] },
        { type: 'text', text: ' now', styles: {} },
      ])
    } finally {
      editor.unmount()
      host.remove()
    }
  })

  test('plain paste (Shift+Mod+V flag) inserts markdown/HTML text literally without parsing (real BlockNoteEditor)', () => {
    let plainArmed = true
    const paste = createNotePasteHandler({
      consumePlainPaste: () => {
        const was = plainArmed
        plainArmed = false
        return was
      },
    })
    const editor = BlockNoteEditor.create({
      schema,
      links,
      initialContent: [{ type: 'paragraph', content: '' }],
      pasteHandler: paste,
    })
    const host = document.createElement('div')
    document.body.appendChild(host)
    editor.mount(host)
    try {
      const raw = '**not bold** and a_b_c'
      const defaultPasteHandler = vi.fn(() => true)
      const handled = paste({
        event: {
          clipboardData: {
            types: ['text/plain', 'text/html'],
            files: [],
            getData: (type: string) =>
              type === 'text/plain' ? raw : type === 'text/html' ? '<p><b>HTML bold</b></p>' : '',
          },
        },
        editor,
        defaultPasteHandler,
      })

      expect(handled).toBe(true)
      expect(defaultPasteHandler).not.toHaveBeenCalled()
      expect(editor.document[0]?.content).toEqual([{ type: 'text', text: raw, styles: {} }])
    } finally {
      editor.unmount()
      host.remove()
    }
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

describe('fileBlock LRU pinning, size display, and click download', () => {
  test('pins attachments/... while mounted, shows size when known, downloads with original name on click, and skips in guest mode', async () => {
    const makeBlock = (url: string, name = 'Q3 Report.pdf') => ({
      id: 'file1',
      type: 'file' as const,
      props: {
        backgroundColor: 'default',
        name,
        url,
        caption: '',
      },
      content: undefined,
      children: [],
    })

    fileSizeMock.mockReturnValue(420_000)
    const resolveFileUrl = vi.fn(async () => 'blob:http://localhost/pinned-pdf')
    const ownerEditor = {
      resolveFileUrl,
      isEditable: true,
      onUploadStart: () => () => {},
      dictionary: { file_blocks: { file: { add_button_text: 'Add file' } } },
    } as unknown as Parameters<typeof fileBlock.implementation.render>[1]

    const view = fileBlock.implementation.render.call(
      { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: fileBlock.config.propSchema } as never,
      makeBlock('attachments/abc123.pdf'),
      ownerEditor,
    )

    expect(pinMock).toHaveBeenCalledWith('attachments/abc123.pdf')
    expect(unpinMock).not.toHaveBeenCalled()
    expect(view.dom.querySelector('.bn-file-name')?.textContent).toBe('Q3 Report.pdf')
    expect(view.dom.querySelector('.bn-file-size')?.textContent).toBe('420 kB')

    const row = view.dom.querySelector<HTMLElement>('.bn-file-name-with-icon')!
    row.click()
    await vi.waitFor(() => {
      expect(triggerDownloadMock).toHaveBeenCalledWith('blob:http://localhost/pinned-pdf', 'Q3 Report.pdf')
    })

    view.destroy?.()
    expect(unpinMock).toHaveBeenCalledWith('attachments/abc123.pdf')

    pinMock.mockReset()
    unpinMock.mockReset()
    triggerDownloadMock.mockReset()

    // External URL: never pinned, opens in the system browser (openLink forceSystem) on click.
    const httpView = fileBlock.implementation.render.call(
      { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: fileBlock.config.propSchema } as never,
      makeBlock('https://example.com/spec.pdf', 'spec.pdf'),
      ownerEditor,
    )
    httpView.dom.querySelector<HTMLElement>('.bn-file-name-with-icon')!.click()
    expect(openLinkMock).toHaveBeenCalledWith('https://example.com/spec.pdf', { forceSystem: true })
    httpView.destroy?.()
    expect(pinMock).not.toHaveBeenCalled()
    expect(unpinMock).not.toHaveBeenCalled()

    // Guest editor (no resolveFileUrl): never pinned and click does not trigger download.
    const guestEditor = { ...ownerEditor, resolveFileUrl: undefined } as unknown as Parameters<typeof fileBlock.implementation.render>[1]
    const guestView = fileBlock.implementation.render.call(
      { blockContentDOMAttributes: {}, renderType: 'dom', propSchema: fileBlock.config.propSchema } as never,
      makeBlock('attachments/abc123.pdf'),
      guestEditor,
    )
    guestView.dom.querySelector<HTMLElement>('.bn-file-name-with-icon')!.click()
    expect(triggerDownloadMock).not.toHaveBeenCalled()
    guestView.destroy?.()
    expect(pinMock).not.toHaveBeenCalled()
    expect(unpinMock).not.toHaveBeenCalled()
  })
})

describe('slash menu image and file items', () => {
  test('owner mode includes image and file in SLASH_KEYS and filtered slash menu; guest mode omits both', () => {
    expect(SLASH_KEYS.image).toBe(true)
    expect(SLASH_KEYS.file).toBe(true)
    const defaults = [
      { key: 'paragraph' },
      { key: 'heading' },
      { key: 'image' },
      { key: 'video' },
      { key: 'audio' },
      { key: 'file' },
      { key: 'emoji' },
    ]
    expect(filterNoteSlashItems(defaults, true).map((i) => i.key)).toEqual(['paragraph', 'heading', 'image', 'file'])
    expect(filterNoteSlashItems(defaults, false).map((i) => i.key)).toEqual(['paragraph', 'heading'])
  })
})
