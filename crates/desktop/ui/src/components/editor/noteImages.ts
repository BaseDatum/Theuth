import { getBlockInfoAtNearest, getNodeId } from '@blocknote/core'
import { normalizeFileAttachId } from '@/lib/attach'
import { extOf, putAttachment, resolveFile, seedFile } from '@/lib/files'
import { notify } from '@/lib/notify'
import type { Api } from '@/rpc/bindings/client'

const IMAGE_EXT = /^(?:png|jpe?g|gif|webp|bmp|svg|avif|heic|heif)$/i
const MIME_EXT: Record<string, string> = { jpeg: 'jpg', 'svg+xml': 'svg' }

/** Safe alphanumeric extension for `put_attachment` from an image file's name or MIME subtype. */
export function imageExtFor(file: Blob & { name?: string }): string {
  const fromName = file.name ? extOf(file.name) : ''
  if (fromName && /^[a-z0-9]+$/.test(fromName)) return fromName
  const sub = file.type.split(/[/;]/)[1]?.toLowerCase() ?? ''
  return MIME_EXT[sub] ?? (sub.replace(/[^a-z0-9]/g, '') || 'png')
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
 * accepts only `image/*`, uploads via `putAttachment`, seeds the local blob cache for instant preview,
 * and returns the portable `attachments/<sha16>.<ext>` path. On failure, notifies the user and removes
 * the placeholder block so no empty image block lingers.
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
    // Only remove empty placeholders (paste/drop or fresh /image); a failed Replace on a populated image must keep it.
    if (existing && !existing.props?.url) ed?.removeBlocks([blockId])
  }

  return async (file: File | null | undefined, blockId?: string): Promise<string | Record<string, unknown>> => {
    // PanelFileInput passes `e.target.files![0]` which is `undefined` when the user cancels the picker.
    // Returning an empty patch avoids an error toast, keeps any existing image, and skips `file.name` in UploadTab.
    if (!file) return {}
    try {
      if (!isImageFile(file)) {
        throw new Error('Only image files can be inserted into notes')
      }
      const api = getApi()
      if (!api) {
        throw new Error('Not connected — could not upload image')
      }
      const uploadedPath = await put(api, file, imageExtFor(file))
      const normalized = normalizeFileAttachId(uploadedPath)
      seed(normalized, file)
      return normalized
    } catch (err) {
      notifyError(errorMessage(err))
      removePlaceholder(blockId)
      throw err
    }
  }
}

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
 * Insert one image block per image file and upload each via `editor.uploadFile`.
 * Non-image files are ignored; upload failures are already notified & cleaned up by `uploadFile`.
 */
export async function insertNoteImages(
  editor: InsertableEditor,
  files: readonly File[],
  target?: { blockId: string; placement: 'before' | 'after' },
): Promise<void> {
  if (!editor.uploadFile) return
  const images = files.filter(isImageFile)
  if (images.length === 0) return

  let refBlock = target ? editor.getBlock(target.blockId) : currentRefBlock(editor)
  if (!refBlock) refBlock = currentRefBlock(editor)
  if (!refBlock) return

  let placement: 'before' | 'after' = target?.placement ?? 'after'
  if (refBlock.type === 'frontmatter') placement = 'after'

  const tasks: Promise<void>[] = []
  let canReplace = isEmptyParagraph(refBlock)

  for (const file of images) {
    const newBlock = { type: 'image', props: { name: file.name } }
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

/**
 * BlockNote `pasteHandler` for owner-mode notes:
 * - Text, HTML, markdown, and internal `blocknote/html` pastes go straight to `defaultPasteHandler`.
 * - Clipboard files are filtered to images so non-image files are ignored instead of crashing on the
 *   missing `"file"` block type; images are inserted and uploaded via `uploadFile`.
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
    const images = files.filter(isImageFile)
    if (images.length === 0) return true
    void insertNoteImages(ed, images)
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
 * Capture-phase drop handler for owner-mode notes: intercepts OS file drops before BlockNote's
 * `dropFile` extension so non-image files never crash on the missing `"file"` block type, while
 * dropped images insert at the drop position and upload cleanly. Non-file drags (e.g. block
 * reordering) return `false` untouched.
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
  const images = files.filter(isImageFile)
  if (images.length === 0) return true
  const target = resolveDropTarget(editor, event.clientX, event.clientY)
  void insertNoteImages(editor, images, target)
  return true
}
