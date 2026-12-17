import { createBlockSpec, defaultBlockSpecs, filenameFromURL } from '@blocknote/core'
import { fileConfig, fileToExternalHTML, parseFileBlock } from '@theuth/documents/schema'
import { isAttachmentPath } from '@/components/editor/noteImages'
import { openLink } from '@/lib/open-link'
import { blobOfUrl, extOf, fileSize, fmtBytes, peekBlob, pin, saveBlob, saveOrOfferShare, sharesFiles, triggerDownload, unpin } from '@/lib/files'
import { notify as toast } from '@/lib/notify'
import { isDesktop } from '@/lib/platform'
import { useConnection } from '@/store/connection'

// Read at call time, not module init: `defaultBlockSpecs` comes from the BlockNote vendor chunk (release chunk order).
const rawFileRender = () => defaultBlockSpecs.file.implementation.render!

export type FileKind = 'pdf' | 'document' | 'spreadsheet' | 'code' | 'archive' | 'audio' | 'video' | 'image' | 'generic'

const DOCUMENT_EXT = new Set(['doc', 'docx', 'rtf', 'odt', 'txt', 'md', 'mdx', 'pages'])
const SPREADSHEET_EXT = new Set(['csv', 'tsv', 'xls', 'xlsx', 'ods', 'numbers'])
const CODE_EXT = new Set([
  'ts', 'tsx', 'js', 'jsx', 'mjs', 'cjs', 'py', 'rs', 'go', 'java', 'kt', 'c', 'cpp', 'h', 'hpp',
  'cs', 'rb', 'php', 'swift', 'sh', 'bash', 'zsh', 'json', 'yaml', 'yml', 'toml', 'xml', 'html',
  'css', 'scss', 'sql', 'graphql',
])
const ARCHIVE_EXT = new Set(['zip', 'tar', 'gz', 'tgz', 'bz2', 'xz', '7z', 'rar', 'dmg'])
const AUDIO_EXT = new Set(['mp3', 'wav', 'm4a', 'aac', 'ogg', 'opus', 'flac', 'webm'])
const VIDEO_EXT = new Set(['mp4', 'mov', 'mkv', 'avi', 'm4v'])
const IMAGE_EXT = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'avif', 'heic', 'heif'])

/** Classify a file name or URL into a visual icon category. */
export function fileKindOf(nameOrUrl: string): FileKind {
  const ext = extOf(nameOrUrl)
  if (!ext) return 'generic'
  if (ext === 'pdf') return 'pdf'
  if (DOCUMENT_EXT.has(ext)) return 'document'
  if (SPREADSHEET_EXT.has(ext)) return 'spreadsheet'
  if (CODE_EXT.has(ext)) return 'code'
  if (ARCHIVE_EXT.has(ext)) return 'archive'
  if (AUDIO_EXT.has(ext)) return 'audio'
  if (VIDEO_EXT.has(ext)) return 'video'
  if (IMAGE_EXT.has(ext)) return 'image'
  return 'generic'
}

const SVG_OPEN =
  '<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">'

/** Lucide-compatible 24x24 icons per file category (inherits `currentColor`). */
const KIND_ICON_SVG: Record<FileKind, string> = {
  pdf: `${SVG_OPEN}<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 9H8"/><path d="M16 13H8"/><path d="M16 17H8"/></svg>`,
  document: `${SVG_OPEN}<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 9H8"/><path d="M16 13H8"/><path d="M16 17H8"/></svg>`,
  spreadsheet: `${SVG_OPEN}<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M8 13h2"/><path d="M14 13h2"/><path d="M8 17h2"/><path d="M14 17h2"/></svg>`,
  code: `${SVG_OPEN}<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 13-2 2 2 2"/><path d="m14 17 2-2-2-2"/></svg>`,
  archive: `${SVG_OPEN}<path d="M10 12v-1"/><path d="M10 18v-2"/><path d="M10 7V6"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M15.5 22H18a2 2 0 0 0 2-2V7l-5-5H6a2 2 0 0 0-2 2v16a2 2 0 0 0 .274 1.01"/><circle cx="10" cy="20" r="2"/></svg>`,
  audio: `${SVG_OPEN}<path d="M17.5 22h.5a2 2 0 0 0 2-2V7l-5-5H6a2 2 0 0 0-2 2v3"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M2 19a2 2 0 1 1 4 0v1a2 2 0 1 1-4 0v-4a6 6 0 0 1 12 0v4a2 2 0 1 1-4 0v-1a2 2 0 1 1 4 0"/></svg>`,
  video: `${SVG_OPEN}<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 11 5 3-5 3v-6Z"/></svg>`,
  image: `${SVG_OPEN}<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><circle cx="10" cy="12" r="2"/><path d="m20 17-1.296-1.296a2.41 2.41 0 0 0-3.408 0L9 22"/></svg>`,
  generic: `${SVG_OPEN}<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/></svg>`,
}

const KIND_COLOR: Partial<Record<FileKind, string>> = {
  pdf: 'var(--status-danger-fg)',
  spreadsheet: 'var(--status-success-fg)',
  code: 'var(--status-info-fg)',
}

const DOWNLOAD_ICON_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" x2="12" y1="15" y2="3"/></svg>'

const EXTERNAL_ICON_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/></svg>'

async function downloadResolvedUrl(resolvedUrl: string, displayName: string): Promise<void> {
  if (isDesktop()) {
    const api = useConnection.getState().api
    if (api) {
      try {
        const res = await fetch(resolvedUrl)
        if (!res.ok) throw new Error(`HTTP ${res.status}`)
        const blob = await res.blob()
        const ext = extOf(displayName)
        const stem = ext && displayName.toLowerCase().endsWith(`.${ext}`) ? displayName.slice(0, -(ext.length + 1)) : displayName
        await saveBlob(api, blob, stem || 'file', ext)
        return
      } catch (err) {
        toast.error(err instanceof Error ? err.message : 'Could not save file')
        return
      }
    }
  }
  // iOS: `<a download>` is ignored in WKWebView; share the cached blob in this turn, else offer it.
  if (sharesFiles()) {
    try {
      await saveOrOfferShare(displayName, peekBlob(resolvedUrl), () => blobOfUrl(resolvedUrl))
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'Could not save file')
    }
    return
  }
  triggerDownload(resolvedUrl, displayName)
}

/**
 * The UI's `file` block spec: identical ProseMirror config and parser to `@theuth/documents/schema`,
 * wrapping BlockNote's default file block renderer to:
 * - render a polished file card with type-specific icon, filename, extension badge, and size when known,
 * - pin `attachments/...` blob URLs in the 50-entry LRU (`lib/files.ts`) while mounted and unpin on destroy, and
 * - open/download the file under its original `name` when clicked or activated via keyboard (Tauri-safe).
 */
export const fileBlock = createBlockSpec(fileConfig, {
  meta: {
    fileBlockAccept: ['*/*'],
  },
  parse: parseFileBlock,
  render(block, editor) {
    const url = block.props.url
    const res = rawFileRender().call(this, block, editor)
    if (!url) return res

    const displayName = block.props.name || filenameFromURL(url) || url
    const ext = extOf(displayName) || extOf(url)
    const kind = fileKindOf(ext ? `file.${ext}` : displayName)
    const isExternal = /^https?:/i.test(url)

    const row = res.dom.querySelector<HTMLElement>('.bn-file-name-with-icon')
    const iconEl = row?.querySelector<HTMLElement>('.bn-file-icon')
    const nameEl = row?.querySelector<HTMLElement>('.bn-file-name')

    if (iconEl) {
      iconEl.innerHTML = KIND_ICON_SVG[kind]
      iconEl.dataset.fileKind = kind
      const tint = KIND_COLOR[kind]
      if (tint) iconEl.style.color = tint
    }

    if (nameEl && !nameEl.textContent) nameEl.textContent = displayName

    // Re-structure name + metadata into `.bn-file-body` while keeping `.bn-file-name` and `.bn-file-size` intact.
    let metaEl: HTMLDivElement | null = null
    let dotEl: HTMLSpanElement | null = null
    if (row && nameEl) {
      const bodyEl = document.createElement('div')
      bodyEl.className = 'bn-file-body'
      metaEl = document.createElement('div')
      metaEl.className = 'bn-file-meta'
      if (ext) {
        const extEl = document.createElement('span')
        extEl.className = 'bn-file-ext'
        extEl.textContent = ext.toUpperCase()
        metaEl.appendChild(extEl)
      }
      row.insertBefore(bodyEl, nameEl)
      bodyEl.appendChild(nameEl)
      bodyEl.appendChild(metaEl)
    }

    let sizeEl: HTMLSpanElement | null = null
    const renderSize = () => {
      if (!row) return
      const bytes = fileSize(url)
      if (bytes === undefined) return
      const container = metaEl ?? row
      if (!sizeEl) {
        if (metaEl && ext && !dotEl) {
          dotEl = document.createElement('span')
          dotEl.setAttribute('aria-hidden', 'true')
          dotEl.textContent = '·'
          metaEl.appendChild(dotEl)
        }
        sizeEl = document.createElement('span')
        sizeEl.className = 'bn-file-size'
        container.appendChild(sizeEl)
      }
      sizeEl.textContent = fmtBytes(bytes)
    }

    const attachment = isAttachmentPath(url)
    const canResolve = attachment && editor.resolveFileUrl !== undefined
    let mounted = true
    if (canResolve) {
      // Initiate LRU entry synchronously (like ImageBlock) so `pin(url)` holds it while mounted.
      const resolvedP = editor.resolveFileUrl!(url)
      pin(url)
      renderSize()
      void resolvedP.then(() => {
        if (mounted) renderSize()
      })
    }

    const canOpen = canResolve || isExternal || url.startsWith('blob:')
    const openFile = () => {
      if (!canOpen) return
      if (attachment) {
        if (!editor.resolveFileUrl) return
        void editor.resolveFileUrl(url).then((resolved) => {
          if (resolved) void downloadResolvedUrl(resolved, displayName)
        })
      } else if (isExternal) {
        void openLink(url, { forceSystem: true })
      } else if (url.startsWith('blob:')) {
        void downloadResolvedUrl(url, displayName)
      }
    }

    const onClick = (e: MouseEvent) => {
      if (!canOpen) return
      e.preventDefault()
      openFile()
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (!canOpen) return
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault()
        openFile()
      }
    }

    if (row && canOpen) {
      row.style.cursor = 'pointer'
      row.dataset.openable = 'true'
      row.title = isExternal ? `Open ${displayName}` : `Download ${displayName}`
      row.setAttribute('role', 'button')
      row.tabIndex = 0
      row.setAttribute('aria-label', isExternal ? `Open ${displayName}` : `Download ${displayName}`)

      const actionEl = document.createElement('span')
      actionEl.className = 'bn-file-action'
      actionEl.setAttribute('aria-hidden', 'true')
      actionEl.innerHTML = isExternal ? EXTERNAL_ICON_SVG : DOWNLOAD_ICON_SVG
      row.appendChild(actionEl)

      row.addEventListener('click', onClick)
      row.addEventListener('keydown', onKeyDown)
    }

    const prevDestroy = res.destroy
    return {
      ...res,
      destroy: () => {
        mounted = false
        if (row && canOpen) {
          row.removeEventListener('click', onClick)
          row.removeEventListener('keydown', onKeyDown)
        }
        if (canResolve) unpin(url)
        prevDestroy?.()
      },
    }
  },
  toExternalHTML: fileToExternalHTML,
  runsBefore: ['paragraph'],
})()
