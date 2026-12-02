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
  getData?: (format: string) => string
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
  pasteText?: (text: string) => void
  createLink?: (url: string, text?: string) => void
  getSelectedText?: () => string
  prosemirrorState?: {
    selection: {
      empty: boolean
      $from: { parent: { type: { spec: { code?: boolean } } } }
      $to: { parent: { type: { spec: { code?: boolean } } } }
    }
  }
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

const NON_IMAGE_CONTENT_SELECTOR = 'table, pre, code, ul, ol, blockquote, hr, h1, h2, h3, h4, h5, h6, audio, video, iframe'
const METADATA_SELECTOR = 'head, style, script, meta, link, title, noscript'

/**
 * Whether clipboard `text/html` carries real document content (text or non-image structure) rather than
 * just an image wrapper (such as Chrome/Safari "Copy Image" producing `<meta><img src="...">` or
 * `<html><body><!--StartFragment--><a><img ...></a><!--EndFragment--></body></html>`).
 */
export function hasMeaningfulHtml(html: string): boolean {
  const trimmed = html.trim()
  if (!trimmed) return false
  if (typeof DOMParser !== 'undefined') {
    const doc = new DOMParser().parseFromString(trimmed, 'text/html')
    const body = doc.body
    if (!body) return false
    for (const el of Array.from(body.querySelectorAll(METADATA_SELECTOR))) el.remove()
    const text = (body.textContent ?? '').replace(/\u00a0/g, ' ').trim()
    if (text.length > 0) return true
    if (body.querySelector(NON_IMAGE_CONTENT_SELECTOR)) return true
    // Only <img> / <picture> / empty wrappers left: counts as image-only, not meaningful HTML.
    return false
  }
  const stripped = trimmed
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/<(head|style|script|title|noscript)\b[\s\S]*?<\/\1>/gi, '')
    .replace(/<(meta|link)\b[^>]*>/gi, '')
  if (new RegExp(`<(${NON_IMAGE_CONTENT_SELECTOR.replace(/,\s*/g, '|')})\\b`, 'i').test(stripped)) return true
  const textOnly = stripped.replace(/<[^>]+>/g, '').replace(/&nbsp;/gi, ' ').trim()
  return textOnly.length > 0
}

/**
 * If `raw` is a single bare URL (`http(s)://`, `theuth://`, or `mailto:`) with no surrounding words,
 * returns the trimmed URL verbatim (preserving underscores/asterisks that markdown parsing would mangle);
 * otherwise returns `null`.
 */
export function parseSingleBareUrl(raw: string): string | null {
  const trimmed = raw.trim()
  if (!trimmed || /\s/.test(trimmed)) return null
  if (!/^(?:https?:\/\/|theuth:\/\/|mailto:)/i.test(trimmed)) return null
  try {
    const parsed = new URL(trimmed)
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      if (!parsed.hostname) return null
      return trimmed
    }
    if (parsed.protocol === 'theuth:') {
      if (!parsed.hostname && !parsed.pathname.replace(/^\/+/, '')) return null
      return trimmed
    }
    if (parsed.protocol === 'mailto:') {
      const addr = trimmed.slice('mailto:'.length).split('?')[0] ?? ''
      return addr.includes('@') ? trimmed : null
    }
    return null
  } catch {
    return null
  }
}

function isInCodeBlock(editor: InsertableEditor): boolean {
  const sel = editor.prosemirrorState?.selection
  if (sel) return Boolean(sel.$from.parent.type.spec.code && sel.$to.parent.type.spec.code)
  try {
    return editor.getTextCursorPosition().block.type === 'codeBlock'
  } catch {
    return false
  }
}

function insertPlainText(editor: InsertableEditor, raw: string): boolean {
  const normalized = raw.replace(/\r\n?/g, '\n')
  if (editor.transact) {
    if (isInCodeBlock(editor) || !normalized.includes('\n')) {
      editor.transact((tr) => {
        ;(tr as unknown as { insertText(text: string): unknown }).insertText(normalized)
      })
      return true
    }
    const lines = normalized.split('\n')
    const first = lines[0] ?? ''
    const rest = lines.slice(1)
    if (first) {
      editor.transact((tr) => {
        ;(tr as unknown as { insertText(text: string): unknown }).insertText(first)
      })
    }
    const ref = currentRefBlock(editor)
    if (ref && rest.length > 0) {
      editor.insertBlocks(
        rest.map((line) => ({
          type: 'paragraph',
          content: line ? [{ type: 'text', text: line, styles: {} }] : [],
        })),
        ref,
        'after',
      )
    }
    return true
  }
  if (editor.pasteText) {
    editor.pasteText(normalized)
    return true
  }
  return false
}

function hasNonEmptySelection(editor: InsertableEditor): boolean {
  const sel = editor.prosemirrorState?.selection
  if (sel) return !sel.empty
  return (editor.getSelectedText?.() ?? '').length > 0
}

/**
 * BlockNote `pasteHandler` for notes:
 * - Plain paste (`Shift+Mod+V`): inserts `text/plain` verbatim without HTML or markdown parsing.
 * - Internal `blocknote/html` pastes go straight to `defaultPasteHandler`.
 * - Clipboard files are uploaded ONLY when there is no meaningful `text/html` (an `<img>`-only HTML wrapper
 *   counts as image-only) and no `text/plain` (so Word/Pages rich paste with a preview PNG keeps its text,
 *   while browser "Copy Image" uploads the image).
 * - A single bare URL in `text/plain` (without meaningful `text/html`) links a non-empty selection or
 *   inserts itself as a link without running through markdown (preserving underscores/asterisks).
 */
export function createNotePasteHandler(options?: {
  consumePlainPaste?: () => boolean
}) {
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
    const data = event.clipboardData
    const plainPaste = options?.consumePlainPaste?.() ?? false
    const rawPlain = data?.getData?.('text/plain') ?? ''
    const rawHtml = data?.getData?.('text/html') ?? ''

    if (plainPaste) {
      if (rawPlain && insertPlainText(ed, rawPlain)) return true
      return defaultPasteHandler({ prioritizeMarkdownOverHTML: false, plainTextAsMarkdown: false })
    }

    const types = Array.from(data?.types ?? [])
    if (types.includes('blocknote/html')) return defaultPasteHandler()

    const meaningfulHtml = hasMeaningfulHtml(rawHtml)
    const hasPlain = rawPlain.trim().length > 0
    const files = extractTransferFiles(data)

    if (files.length > 0 && !meaningfulHtml && !hasPlain) {
      if (!ed.uploadFile) return defaultPasteHandler()
      void insertNoteFiles(ed, files)
      return true
    }

    if (!meaningfulHtml && hasPlain && !isInCodeBlock(ed) && ed.createLink) {
      const bareUrl = parseSingleBareUrl(rawPlain)
      if (bareUrl) {
        if (hasNonEmptySelection(ed)) {
          ed.createLink(bareUrl)
        } else {
          ed.createLink(bareUrl, bareUrl)
        }
        return true
      }
    }

    return defaultPasteHandler()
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
