import { getBlockInfoAtNearest, getNodeId } from '@blocknote/core'
import { normalizeFileAttachId } from '@/lib/attach'
import { extOf, fmtBytes, putAttachment, resolveFile, seedFile } from '@/lib/files'
import { notify } from '@/lib/notify'
import type { Api } from '@/rpc/bindings/client'

const IMAGE_EXT = /^(?:png|jpe?g|gif|webp|bmp|svg|avif|heic|heif)$/i
const MAX_EXT_LEN = 16
const MIME_EXT: Record<string, string> = {
  jpeg: 'jpg',
  'svg+xml': 'svg',
  'octet-stream': '',
  plain: 'txt',
  mpeg: 'mp3',
  'x-zip-compressed': 'zip',
  'vnd.openxmlformats-officedocument.wordprocessingml.document': 'docx',
  'vnd.openxmlformats-officedocument.spreadsheetml.sheet': 'xlsx',
  'vnd.openxmlformats-officedocument.presentationml.presentation': 'pptx',
}

/** Server `put_attachment` caps (`crates/agent/src/rpc_attachments.rs`). */
export const MAX_IMAGE_BYTES = 5 * 1024 * 1024
export const MAX_PDF_BYTES = 32 * 1024 * 1024
export const MAX_AUDIO_BYTES = 16 * 1024 * 1024
export const MAX_FILE_BYTES = 32 * 1024 * 1024

const IMAGE_CAP_EXT = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg'])
const AUDIO_CAP_EXT = new Set(['m4a', 'mp4', 'webm', 'ogg', 'opus', 'mp3', 'wav'])

/** Sanitize an extension candidate for `put_attachment`: ASCII alphanumeric ≤16 chars, else `''`. */
export function sanitizeExt(raw: string): string {
  const clean = raw.trim().toLowerCase().replace(/[^a-z0-9]/g, '')
  return clean.length > 0 && clean.length <= MAX_EXT_LEN ? clean : ''
}

/** Safe alphanumeric extension for `put_attachment` from any file's name or MIME subtype (`''` when none/invalid). */
export function fileExtFor(file: Blob & { name?: string }): string {
  if (file.name) {
    const fromName = extOf(file.name)
    if (fromName) return sanitizeExt(fromName)
    if (!file.type.startsWith('image/')) return ''
  }
  const sub = file.type.split(/[/;]/)[1]?.toLowerCase() ?? ''
  if (!sub) return ''
  if (sub in MIME_EXT) return MIME_EXT[sub]!
  if (sub === 'mp4' && file.type.startsWith('audio/')) return 'm4a'
  if (file.type.startsWith('image/')) return sanitizeExt(sub) || 'png'
  if (sub.startsWith('vnd.') || sub.startsWith('x-')) return ''
  return sanitizeExt(sub)
}

/** Safe alphanumeric extension for `put_attachment` from an image file's name or MIME subtype. */
export function imageExtFor(file: Blob & { name?: string }): string {
  return fileExtFor(file) || 'png'
}

/** Client-side size cap matching `crates/agent/src/rpc_attachments.rs`. */
export function maxBytesForFile(file: Pick<File, 'type' | 'name'>, ext: string): { maxBytes: number; label: string } {
  const e = ext.toLowerCase()
  if (IMAGE_CAP_EXT.has(e) || isImageFile(file)) return { maxBytes: MAX_IMAGE_BYTES, label: '5 MiB' }
  if (AUDIO_CAP_EXT.has(e) || file.type.startsWith('audio/')) return { maxBytes: MAX_AUDIO_BYTES, label: '16 MiB' }
  if (e === 'pdf' || file.type === 'application/pdf') return { maxBytes: MAX_PDF_BYTES, label: '32 MiB' }
  return { maxBytes: MAX_FILE_BYTES, label: '32 MiB' }
}

/** Whether `url` is a portable relative attachment path (`attachments/<name>`) stored in a note. */
export function isAttachmentPath(url: string): boolean {
  if (!url.startsWith('attachments/')) return false
  const rest = url.slice('attachments/'.length)
  if (!rest || rest.includes('\\')) return false
  const parts = rest.split('/')
  return parts.every((p) => p !== '' && p !== '.' && p !== '..')
}

/** Whether a pasted/dropped file is an image the note schema can hold. */
export function isImageFile(file: Pick<File, 'type' | 'name'>): boolean {
  if (file.type.startsWith('image/')) return true
  if (file.type === '' && file.name) return IMAGE_EXT.test(extOf(file.name))
  return false
}

export type TransferLike = {
  items?: ArrayLike<Pick<DataTransferItem, 'kind' | 'getAsFile'>>
  files?: ArrayLike<File>
  types?: ArrayLike<string>
}

/** Extract files from a clipboard or drag `DataTransfer` (preferring `items`, falling back to `files`). */
export function extractTransferFiles(data: TransferLike | null | undefined): File[] {
  if (!data) return []
  const fromItems = Array.from(data.items ?? [])
    .filter((i) => i.kind === 'file')
    .map((i) => i.getAsFile())
    .filter((f): f is File => f !== null)
  return fromItems.length > 0 ? fromItems : Array.from(data.files ?? [])
}

function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err)
}

export type BlockLike = { id: string; type: string; props?: Record<string, unknown>; content?: unknown }

export type RemovableEditor = {
  getBlock(id: string): BlockLike | undefined
  removeBlocks(ids: string[]): unknown
}

export type InsertableEditor = RemovableEditor & {
  isEditable: boolean
  document: readonly BlockLike[]
  uploadFile?: (file: File, blockId?: string) => Promise<string | Record<string, unknown>>
  getTextCursorPosition(): { block: BlockLike }
  insertBlocks(blocks: readonly Record<string, unknown>[], ref: string | BlockLike, placement?: 'before' | 'after'): BlockLike[]
  updateBlock(block: string | BlockLike, update: Record<string, unknown>): BlockLike
  domElement?: HTMLElement | null
  prosemirrorView?: {
    posAtCoords(coords: { left: number; top: number }): { pos: number } | null
  }
  transact?<T>(fn: (tr: Parameters<typeof getBlockInfoAtNearest>[0]) => T): T
}

/**
 * Create the BlockNote `uploadFile` callback for owner-mode notes:
 * accepts any file, enforces client-side size caps matching `put_attachment`, uploads via `putAttachment`,
 * seeds the local blob cache for instant preview/download, and returns either the portable
 * `attachments/<sha16>.<ext>` path (for images on an image block) or a typed `{ type, props: { name, url } }`
 * block patch routing images → `image` and all other files → `file` while preserving the original filename.
 * On failure, notifies the user and removes an empty placeholder block while keeping populated blocks intact.
 */
export function createNoteImageUploader({
  getApi,
  getEditor,
  notifyError = (msg) => notify.error(msg),
  put = putAttachment,
  seed = seedFile,
}: {
  getApi: () => Api | null
  getEditor: () => RemovableEditor | null
  notifyError?: (msg: string) => void
  put?: typeof putAttachment
  seed?: typeof seedFile
}): (file: File, blockId?: string) => Promise<string | Record<string, unknown>> {
  const removePlaceholder = (blockId?: string) => {
    if (!blockId) return
    const ed = getEditor()
    const existing = ed?.getBlock(blockId)
    // Only remove empty placeholders (paste/drop or fresh /image|/file); a failed Replace on a populated block must keep it.
    if (existing && !existing.props?.url) ed?.removeBlocks([blockId])
  }

  return async (file: File | null | undefined, blockId?: string): Promise<string | Record<string, unknown>> => {
    // PanelFileInput passes `e.target.files![0]` which is `undefined` when the user cancels the picker.
    // Returning an empty patch avoids an error toast, keeps any existing block, and skips `file.name` in UploadTab.
    if (!file) return {}
    try {
      const image = isImageFile(file)
      const ext = image ? imageExtFor(file) : fileExtFor(file)
      const { maxBytes, label } = maxBytesForFile(file, ext)
      if (file.size > maxBytes) {
        throw new Error(`${file.name || 'File'} is too large (${fmtBytes(file.size)}; max ${label})`)
      }
      const api = getApi()
      if (!api) {
        throw new Error(`Not connected — could not upload ${image ? 'image' : 'file'}`)
      }
      const uploadedPath = await put(api, file, ext)
      const normalized = normalizeFileAttachId(uploadedPath)
      seed(normalized, file)
      if (!image) {
        return { type: 'file', props: { name: file.name, url: normalized } }
      }
      const existing = blockId ? getEditor()?.getBlock(blockId) : undefined
      if (existing?.type === 'file') {
        return { type: 'image', props: { name: file.name, url: normalized } }
      }
      return normalized
    } catch (err) {
      notifyError(errorMessage(err))
      removePlaceholder(blockId)
      throw err
    }
  }
}

export const createNoteFileUploader = createNoteImageUploader

/**
 * Create the BlockNote `resolveFileUrl` callback for owner-mode notes:
 * resolves `attachments/<name>` through `resolveFile` (synchronously initiating the LRU entry so
 * `ImageBlock` can pin it immediately while mounted); passes `http(s):`/`blob:` URLs through unchanged.
 * Failures resolve to `""` so BlockNote's `imageRender` never emits an unhandled rejection.
 */
export function createNoteImageResolver({
  getApi,
  getActive,
  resolve = resolveFile,
}: {
  getApi: () => Api | null
  getActive: () => string
  resolve?: typeof resolveFile
}): (url: string) => Promise<string> {
  return (url: string): Promise<string> => {
    if (!url) return Promise.resolve('')
    if (!isAttachmentPath(url)) return Promise.resolve(url)
    const api = getApi()
    if (!api) return Promise.resolve('')
    let result: string | Promise<string>
    try {
      result = resolve(api, url, getActive())
    } catch {
      return Promise.resolve('')
    }
    return typeof result === 'string' ? Promise.resolve(result) : result.catch(() => '')
  }
}

function isEmptyParagraph(block: BlockLike): boolean {
  return block.type === 'paragraph' && Array.isArray(block.content) && block.content.length === 0
}

function currentRefBlock(editor: InsertableEditor): BlockLike | undefined {
  try {
    return editor.getTextCursorPosition().block
  } catch {
    return editor.document[editor.document.length - 1]
  }
}

/**
 * Insert one block per file (`image` for images, `file` for everything else) and upload each via
 * `editor.uploadFile`. Upload failures are already notified & cleaned up by `uploadFile`.
 */
export async function insertNoteFiles(
  editor: InsertableEditor,
  files: readonly File[],
  target?: { blockId: string; placement: 'before' | 'after' },
): Promise<void> {
  if (!editor.uploadFile || files.length === 0) return

  let refBlock = target ? editor.getBlock(target.blockId) : currentRefBlock(editor)
  if (!refBlock) refBlock = currentRefBlock(editor)
  if (!refBlock) return

  let placement: 'before' | 'after' = target?.placement ?? 'after'
  if (refBlock.type === 'frontmatter') placement = 'after'

  const tasks: Promise<void>[] = []
  let canReplace = isEmptyParagraph(refBlock)

  for (const file of files) {
    const blockType = isImageFile(file) ? 'image' : 'file'
    const newBlock = { type: blockType, props: { name: file.name } }
    let insertedId: string | undefined
    if (canReplace) {
      insertedId = editor.updateBlock(refBlock, newBlock).id
      canReplace = false
    } else {
      insertedId = editor.insertBlocks([newBlock], refBlock, placement)[0]?.id
      placement = 'after'
    }
    if (!insertedId) continue
    refBlock = editor.getBlock(insertedId) ?? refBlock

    const blockId = insertedId
    tasks.push(
      editor
        .uploadFile(file, blockId)
        .then((updateData) => {
          if (!editor.getBlock(blockId)) return
          const patch = typeof updateData === 'string' ? { props: { url: updateData } } : { ...updateData }
          editor.updateBlock(blockId, patch)
        })
        .catch(() => {
          // `uploadFile` already notified the user and removed the placeholder block.
        }),
    )
  }

  await Promise.all(tasks)
}

export const insertNoteImages = insertNoteFiles

/**
 * BlockNote `pasteHandler` for owner-mode notes:
 * - Text, HTML, markdown, and internal `blocknote/html` pastes go straight to `defaultPasteHandler`.
 * - Clipboard files are inserted as `image` (images) or `file` (all other files) and uploaded via `uploadFile`.
 */
export function createNotePasteHandler() {
  return ({
    event,
    editor,
    defaultPasteHandler,
  }: {
    event: { clipboardData: TransferLike | null }
    // BlockNote passes `BlockNoteEditor<any, any, any>`; tests pass a lightweight `InsertableEditor` stub.
    editor: InsertableEditor | Record<string, any>
    defaultPasteHandler: (opts?: { prioritizeMarkdownOverHTML?: boolean; plainTextAsMarkdown?: boolean }) => boolean | undefined
  }): boolean | undefined => {
    const ed = editor as InsertableEditor
    if (!ed.uploadFile) return defaultPasteHandler()
    const data = event.clipboardData
    const types = Array.from(data?.types ?? [])
    if (types.includes('blocknote/html')) return defaultPasteHandler()
    const files = extractTransferFiles(data)
    if (files.length === 0) return defaultPasteHandler()
    void insertNoteFiles(ed, files)
    return true
  }
}

function resolveDropTarget(
  editor: InsertableEditor,
  clientX: number,
  clientY: number,
): { blockId: string; placement: 'before' | 'after' } | undefined {
  if (!editor.prosemirrorView || !editor.transact) return undefined
  const pos = editor.prosemirrorView.posAtCoords({ left: clientX, top: clientY })
  if (!pos) return undefined
  return editor.transact((tr) => {
    const info = getBlockInfoAtNearest(tr, pos.pos)
    const id = getNodeId(info.bnBlock.node, tr.doc)
    const existing = editor.getBlock(id)
    if (!existing) return undefined
    const el = editor.domElement?.querySelector(`[data-id="${id}"]`)
    const rect = el?.getBoundingClientRect()
    const placement: 'before' | 'after' = rect && (rect.top + rect.bottom) / 2 > clientY ? 'before' : 'after'
    return { blockId: existing.id, placement }
  })
}

/**
 * Capture-phase drop handler for owner-mode notes: intercepts OS file drops so images insert as `image`
 * blocks and all other files (including audio/video) insert as `file` blocks at the drop position.
 * Non-file drags (e.g. block reordering) return `false` untouched.
 */
export function handleNoteFileDrop(
  event: {
    dataTransfer: TransferLike | null
    clientX: number
    clientY: number
    preventDefault(): void
    stopPropagation(): void
  },
  editor: InsertableEditor,
): boolean {
  if (!editor.isEditable || !editor.uploadFile) return false
  const files = extractTransferFiles(event.dataTransfer)
  if (files.length === 0) return false
  event.preventDefault()
  event.stopPropagation()
  const target = resolveDropTarget(editor, event.clientX, event.clientY)
  void insertNoteFiles(editor, files, target)
  return true
}
